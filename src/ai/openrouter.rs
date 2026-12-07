//! OpenRouter integration: key info, credits and the model catalog.
//!
//! Official endpoints (documented at openrouter.ai/docs/api-reference):
//! * `GET /api/v1/key` — label, usage, credit limit, free-tier flag, rate limit.
//! * `GET /api/v1/credits` — total credits purchased and total used (USD).
//! * `GET /api/v1/models` — public catalog with context length, per-token pricing and
//!   capability flags (`architecture.input_modalities`, `supported_parameters`,
//!   `top_provider.max_completion_tokens`).
use crate::ai::{Balance, LimitKind, ModelInfo, Quota, Source, Window, net};
use serde_json::Value;

pub const BASE: &str = "https://openrouter.ai/api/v1";

fn bearer(key: &str) -> [(&'static str, String); 1] {
    [("Authorization", format!("Bearer {}", key.trim()))]
}

/// `GET /api/v1/key`: usage, limit and rate limit of one key.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyInfo {
    pub label: String,
    pub usage: Option<f64>,
    pub limit: Option<f64>,
    pub free_tier: bool,
    pub rate_limit: Option<(u64, String)>, // (requests, interval)
}

pub fn key_info(http: &net::Http, key: &str) -> Result<KeyInfo, net::Error> {
    let v = http.get_json(&format!("{BASE}/key"), &bearer(key))?;
    Ok(parse_key(v.pointer("/data").unwrap_or(&Value::Null)))
}

pub fn parse_key(d: &Value) -> KeyInfo {
    let f = |k: &str| d.get(k).and_then(Value::as_f64);
    let rl = d.get("rate_limit").filter(|r| r.is_object());
    KeyInfo {
        label: d
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .into(),
        usage: f("usage"),
        limit: d.get("limit").and_then(Value::as_f64),
        free_tier: d
            .get("is_free_tier")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        rate_limit: rl.and_then(|r| {
            let req = r.get("requests").and_then(Value::as_u64)?;
            let interval = r
                .get("interval")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            Some((req, interval))
        }),
    }
}

/// Quotas + balances derived from key info and credits.
pub fn quotas(info: &KeyInfo, credits: Option<(f64, f64)>) -> (Vec<Quota>, Vec<Balance>) {
    let mut quotas = vec![];
    let mut balances = vec![];
    if let Some((total, used)) = credits {
        balances.push(Balance {
            currency: "USD".into(),
            total: Some(total),
            used: Some(used),
            granted: None,
            source: Source::Official,
        });
        if total > 0.0 {
            quotas.push(Quota {
                name: "credits".into(),
                kind: LimitKind::Credits,
                window: Window::Billing,
                used_pct: Some(((used / total) * 100.0).clamp(0.0, 100.0)),
                limit: Some(total),
                remaining: Some((total - used).max(0.0)),
                resets_at: None,
                source: Source::Official,
                model: String::new(),
            });
        }
    }
    if let (Some(limit), Some(usage)) = (info.limit, info.usage) {
        quotas.push(Quota {
            name: format!(
                "key limit{}",
                if info.label.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", info.label)
                }
            ),
            kind: LimitKind::Credits,
            window: Window::Billing,
            used_pct: Some(((usage / limit) * 100.0).clamp(0.0, 100.0)),
            limit: Some(limit),
            remaining: Some((limit - usage).max(0.0)),
            resets_at: None,
            source: Source::Official,
            model: String::new(),
        });
    }
    (quotas, balances)
}

/// `GET /api/v1/credits` -> (total_credits, total_usage).
pub fn credits(http: &net::Http, key: &str) -> Result<(f64, f64), net::Error> {
    let v = http.get_json(&format!("{BASE}/credits"), &bearer(key))?;
    let d = v.pointer("/data").unwrap_or(&Value::Null);
    let f = |k: &str| {
        d.get(k).and_then(Value::as_f64).or_else(|| {
            d.get(k)
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok())
        })
    };
    match (f("total_credits"), f("total_usage")) {
        (Some(t), Some(u)) => Ok((t, u)),
        _ => Err(net::Error::Invalid(
            "credits response missing total_credits/total_usage".into(),
        )),
    }
}

/// `GET /api/v1/models` (public, no key needed) -> the full catalog.
pub fn models(http: &net::Http) -> Result<Vec<ModelInfo>, net::Error> {
    let v = http.get_json(&format!("{BASE}/models"), &[])?;
    Ok(parse_models(&v))
}

/// Parse the models catalog response (unit-testable).
pub fn parse_models(v: &Value) -> Vec<ModelInfo> {
    let mut out = vec![];
    for m in v.get("data").and_then(Value::as_array).unwrap_or(&vec![]) {
        let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let f = |k: &str| m.get(k).and_then(Value::as_u64);
        // pricing strings are USD per token; scale to per million
        let price = |k: &str| {
            m.pointer(&format!("/pricing/{k}"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
                .map(|p| p * 1_000_000.0)
        };
        let params = m
            .pointer("/architecture/supported_parameters")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let has = |p: &str| params.iter().any(|x| x.eq_ignore_ascii_case(p));
        let vision = m
            .pointer("/architecture/input_modalities")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .any(|s| s.eq_ignore_ascii_case("image"))
            })
            .unwrap_or(false);
        out.push(ModelInfo {
            id: id.to_string(),
            name: m
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .to_string(),
            provider: "openrouter".into(),
            context: f("context_length"),
            max_output: m
                .pointer("/top_provider/max_completion_tokens")
                .and_then(Value::as_u64)
                .or_else(|| f("max_output_tokens")),
            price_in: price("prompt"),
            price_out: price("completion"),
            price_cached: price("input_cache_read").or_else(|| price("cache_read")),
            reasoning: has("reasoning") || id.contains("thinking"),
            vision,
            tools: has("tools") || has("tool_choice"),
            structured_output: has("structured_outputs") || has("response_format"),
            streaming: true,
            pricing_source: if price("prompt").is_some() || price("completion").is_some() {
                "openrouter catalog".into()
            } else {
                String::new()
            },
        });
    }
    out
}
