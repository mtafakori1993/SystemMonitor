//! Local model servers: Ollama, LM Studio, llama.cpp server, vLLM and any local
//! OpenAI-compatible server. Loopback HTTP only (never proxied, TLS never required).
//!
//! vLLM exposes Prometheus counters on `/metrics` (`vllm:prompt_tokens_total`,
//! `vllm:generation_tokens_total`, `vllm:request_success_total`) — real, locally
//! observed usage since server start. Ollama exposes inventory via `/api/tags` and
//! running models via `/api/ps`; it does not track historical usage.
use crate::ai::{AuthStatus, ModelInfo, Provider, Provider::*, api_providers, net};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn default_url(p: Provider) -> &'static str {
    match p {
        Ollama => "http://127.0.0.1:11434",
        LmStudio => "http://127.0.0.1:1234",
        LlamaCpp => "http://127.0.0.1:8080",
        _ => "http://127.0.0.1:8000",
    }
}

/// Everything one local-server probe produces.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Probe {
    pub status: AuthStatus,
    pub models: Vec<ModelInfo>,
    pub running: usize,
    /// vLLM only: (successful requests, per-model token usage since server start).
    pub vllm: Option<(u64, BTreeMap<String, Usage0>)>,
}

/// Token counts with distinct input/output buckets (kept separate from the canonical
/// Usage to make the "since server start, no reset" semantics explicit).
pub type Usage0 = (u64, u64);

pub fn probe(http: &net::Http, p: Provider, base: &str) -> Result<Probe, net::Error> {
    let base = base.trim_end_matches('/');
    let mut pr = Probe::default();
    match p {
        Ollama => {
            let v = http.get_json(&format!("{base}/api/tags"), &[])?;
            pr.models = parse_ollama_tags(&v);
            pr.running = http
                .get_json(&format!("{base}/api/ps"), &[])
                .ok()
                .map(|ps| {
                    ps.get("models")
                        .and_then(Value::as_array)
                        .map(|a| a.len())
                        .unwrap_or(0)
                })
                .unwrap_or(0);
            pr.status = AuthStatus::Authenticated;
        }
        LmStudio => {
            pr.models = match http.get_json(&format!("{base}/v1/models"), &[]) {
                Ok(v) => api_providers::parse_openai_models(&v, p),
                Err(_) => parse_lmstudio_v1(&http.get_json(&format!("{base}/api/v1/models"), &[])?),
            };
            pr.status = AuthStatus::Authenticated;
        }
        LlamaCpp => {
            let v = http.get_json(&format!("{base}/v1/models"), &[])?;
            pr.models = api_providers::parse_openai_models(&v, p);
            pr.status = AuthStatus::Authenticated;
        }
        _ => {
            let v = http.get_json(&format!("{base}/v1/models"), &[])?;
            pr.models = api_providers::parse_openai_models(&v, p);
            pr.status = AuthStatus::Authenticated;
            if p == Vllm {
                let text = vllm_metrics_text(http, base)?;
                let prompt = prom_by_label(&text, "vllm:prompt_tokens_total", "model_name");
                let genv = prom_by_label(&text, "vllm:generation_tokens_total", "model_name");
                let reqs = prom_total(&text, "vllm:request_success_total");
                let mut per: BTreeMap<String, Usage0> = BTreeMap::new();
                for m in prompt.keys().chain(genv.keys()) {
                    per.entry(m.clone()).or_default();
                }
                for (m, v) in &prompt {
                    per.get_mut(m).map(|e| e.0 = *v as u64);
                }
                for (m, v) in &genv {
                    per.get_mut(m).map(|e| e.1 = *v as u64);
                }
                pr.vllm = Some((reqs as u64, per));
            }
        }
    }
    Ok(pr)
}

/// Ollama `/api/tags` (`{models: [{name, size, details: {parameter_size, quantization_level}}]}`).
pub fn parse_ollama_tags(v: &Value) -> Vec<ModelInfo> {
    v.get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    let name = m
                        .get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)?;
                    Some(ModelInfo {
                        id: name.to_string(),
                        name: name.to_string(),
                        provider: "ollama".into(),
                        context: m.get("context_length").and_then(Value::as_u64),
                        reasoning: name.contains("think") || name.contains("r1"),
                        streaming: true,
                        ..Default::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// LM Studio v1 `{models: [{key: "qwen2.5-7b-instruct", …}]}`.
pub fn parse_lmstudio_v1(v: &Value) -> Vec<ModelInfo> {
    v.get("models")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|m| {
                    let id = m
                        .get("key")
                        .or_else(|| m.get("id"))
                        .and_then(Value::as_str)?;
                    Some(ModelInfo {
                        id: id.into(),
                        name: m
                            .get("display_name")
                            .and_then(Value::as_str)
                            .unwrap_or(id)
                            .into(),
                        context: m.get("context_length").and_then(Value::as_u64),
                        streaming: true,
                        ..Default::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn vllm_metrics_text(http: &net::Http, base: &str) -> Result<String, net::Error> {
    let (status, body) = http.get_raw(&format!("{base}/metrics"), &[])?;
    if status != 200 {
        return Err(net::Error::Api {
            status,
            message: "metrics unavailable".into(),
        });
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Sum of a Prometheus metric family (all series).
pub fn prom_total(text: &str, metric: &str) -> f64 {
    prom_by_label(text, metric, "").values().sum()
}

/// Series of a metric family keyed by a label value ("" = aggregate ignoring labels).
pub fn prom_by_label(text: &str, metric: &str, label: &str) -> BTreeMap<String, f64> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix(metric) else {
            continue;
        };
        let Some(rest) = rest.strip_prefix('{') else {
            continue;
        };
        let Some(end) = rest.find('}') else { continue };
        let (labels, value) = (&rest[..end], rest[end + 1..].trim());
        let Ok(v) = value.parse::<f64>() else {
            continue;
        };
        let key = if label.is_empty() {
            String::new()
        } else {
            let mut found = String::new();
            for part in labels.split(',') {
                if let Some((k, val)) = part.split_once('=') {
                    if k.trim() == label {
                        found = val.trim().trim_matches('"').to_string();
                    }
                }
            }
            found
        };
        *out.entry(key).or_insert(0.0) += v;
    }
    out
}
