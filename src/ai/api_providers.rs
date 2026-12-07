//! Generic HTTP API providers (OpenAI-compatible catalogs and the documented
//! usage/balance endpoints that exist for some of them).
//!
//! Each provider here is a small spec (base URL, auth style, credential environment
//! variables, documented extras). Only officially documented endpoints are called;
//! anything a provider does not document stays Unavailable in the UI.
use crate::ai::{Balance, ModelInfo, Provider, Provider::*, Source, Usage, net};
use serde_json::Value;

/// How a provider authenticates read-only GET endpoints.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Auth {
    Bearer,
    XApiKey,
    /// anthropic-version header required alongside x-api-key.
    XApiKeyVersion,
    QueryParam,
    None,
}

pub struct Spec {
    pub provider: Provider,
    pub base: &'static str,
    pub models_path: &'static str,
    pub auth: Auth,
    /// Environment variables that may hold the key (checked in order).
    pub key_env: &'static [&'static str],
    /// The models endpoint works without a key.
    pub public_models: bool,
}

pub fn spec(p: Provider) -> Option<Spec> {
    let s = |provider, base, models_path, auth, key_env, public_models| {
        Some(Spec {
            provider,
            base,
            models_path,
            auth,
            key_env,
            public_models,
        })
    };
    match p {
        OpenaiApi => s(
            OpenaiApi,
            "https://api.openai.com/v1",
            "/models",
            Auth::Bearer,
            &["OPENAI_API_KEY"],
            false,
        ),
        AnthropicApi => s(
            AnthropicApi,
            "https://api.anthropic.com/v1",
            "/models",
            Auth::XApiKeyVersion,
            &["ANTHROPIC_API_KEY"],
            false,
        ),
        GeminiApi => s(
            GeminiApi,
            "https://generativelanguage.googleapis.com/v1beta",
            "/models",
            Auth::QueryParam,
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            false,
        ),
        ZaiApi => s(
            ZaiApi,
            "https://api.z.ai/api/paas/v4",
            "/models",
            Auth::Bearer,
            &["ZAI_API_KEY", "Z_AI_API_KEY", "Z_AI_CODING_PLAN_API_KEY"],
            false,
        ),
        DeepSeek => s(
            DeepSeek,
            "https://api.deepseek.com",
            "/models",
            Auth::Bearer,
            &["DEEPSEEK_API_KEY"],
            false,
        ),
        Xai => s(
            Xai,
            "https://api.x.ai/v1",
            "/models",
            Auth::Bearer,
            &["XAI_API_KEY", "GROK_API_KEY"],
            false,
        ),
        Mistral => s(
            Mistral,
            "https://api.mistral.ai/v1",
            "/models",
            Auth::Bearer,
            &["MISTRAL_API_KEY"],
            false,
        ),
        Groq => s(
            Groq,
            "https://api.groq.com/openai/v1",
            "/models",
            Auth::Bearer,
            &["GROQ_API_KEY"],
            false,
        ),
        Together => s(
            Together,
            "https://api.together.xyz/v1",
            "/models",
            Auth::Bearer,
            &["TOGETHER_API_KEY"],
            true,
        ),
        Fireworks => s(
            Fireworks,
            "https://api.fireworks.ai/inference/v1",
            "/models",
            Auth::Bearer,
            &["FIREWORKS_API_KEY"],
            false,
        ),
        Cerebras => s(
            Cerebras,
            "https://api.cerebras.ai/v1",
            "/models",
            Auth::Bearer,
            &["CEREBRAS_API_KEY"],
            false,
        ),
        HuggingFace => s(
            HuggingFace,
            "https://router.huggingface.co/v1",
            "/models",
            Auth::Bearer,
            &["HF_TOKEN", "HUGGING_FACE_TOKEN", "HUGGINGFACE_API_KEY"],
            false,
        ),
        NvidiaNim => s(
            NvidiaNim,
            "https://integrate.api.nvidia.com/v1",
            "/models",
            Auth::Bearer,
            &["NVIDIA_API_KEY", "NIM_API_KEY"],
            false,
        ),
        Moonshot => s(
            Moonshot,
            "https://api.moonshot.ai/v1",
            "/models",
            Auth::Bearer,
            &["MOONSHOT_API_KEY", "KIMI_API_KEY"],
            false,
        ),
        MiniMaxApi => s(
            MiniMaxApi,
            "https://api.minimax.io/v1",
            "/models",
            Auth::Bearer,
            &["MINIMAX_API_KEY"],
            false,
        ),
        _ => None,
    }
}

/// Headers for an auth style + optional key.
fn headers(auth: Auth, key: Option<&str>) -> Vec<(&'static str, String)> {
    let k = key.map(|k| k.trim().to_string());
    match (auth, k) {
        (Auth::Bearer, Some(k)) => vec![("Authorization", format!("Bearer {k}"))],
        (Auth::XApiKey, Some(k)) => vec![("x-api-key", k)],
        (Auth::XApiKeyVersion, Some(k)) => {
            vec![("x-api-key", k), ("anthropic-version", "2023-06-01".into())]
        }
        (Auth::QueryParam, Some(_)) | (Auth::None, _) => vec![],
        (_, None) => vec![],
    }
}

fn models_url(base: &str, path: &str, auth: Auth, key: Option<&str>) -> String {
    let mut url = format!("{}{}", base.trim_end_matches('/'), path);
    if auth == Auth::QueryParam {
        if let Some(k) = key {
            url.push_str(&format!("?key={}", urlenc(k.trim())));
        }
    }
    url
}

/// Minimal percent-encoding for query values.
pub fn urlenc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Discover models from a provider's models endpoint.
pub fn discover_models(
    http: &net::Http,
    sp: &Spec,
    key: Option<&str>,
) -> Result<Vec<ModelInfo>, net::Error> {
    if key.is_none() && !sp.public_models && sp.auth != Auth::None {
        return Err(net::Error::Auth("no API key configured".into()));
    }
    let v = http.get_json(
        &models_url(sp.base, sp.models_path, sp.auth, key),
        &headers(sp.auth, key),
    )?;
    Ok(match sp.provider {
        GeminiApi => parse_gemini_models(&v, sp.provider),
        _ => parse_openai_models(&v, sp.provider),
    })
}

/// Discover models from an arbitrary OpenAI-compatible base URL (custom endpoints,
/// local servers). `base` must include the API root (e.g. `https://host/v1`).
pub fn discover_models_at(
    http: &net::Http,
    base: &str,
    auth: Auth,
    key: Option<&str>,
) -> Result<Vec<ModelInfo>, net::Error> {
    let v = http.get_json(&models_url(base, "/models", auth, key), &headers(auth, key))?;
    Ok(parse_openai_models(&v, Custom))
}

/// OpenAI-style `{data: [{id, …}]}` catalog. Tolerant: field names vary per provider.
pub fn parse_openai_models(v: &Value, p: Provider) -> Vec<ModelInfo> {
    let mut out = vec![];
    for m in v.get("data").and_then(Value::as_array).unwrap_or(&vec![]) {
        let id = m.get("id").and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let ctx = m
            .get("context_window")
            .or_else(|| m.get("context_length"))
            .or_else(|| m.get("max_context_length"))
            .and_then(Value::as_u64);
        let max_out = m
            .get("max_output_tokens")
            .or_else(|| m.get("max_completion_tokens"))
            .and_then(Value::as_u64);
        out.push(ModelInfo {
            id: id.into(),
            name: m
                .get("name")
                .or_else(|| m.get("display_name"))
                .and_then(Value::as_str)
                .unwrap_or(id)
                .into(),
            provider: p.id().into(),
            context: ctx,
            max_output: max_out,
            ..Default::default()
        });
    }
    out
}

/// Gemini `{models: [{name: "models/x", displayName, inputTokenLimit, outputTokenLimit, supportedGenerationMethods}]}`.
pub fn parse_gemini_models(v: &Value, p: Provider) -> Vec<ModelInfo> {
    let mut out = vec![];
    for m in v.get("models").and_then(Value::as_array).unwrap_or(&vec![]) {
        let name = m.get("name").and_then(Value::as_str).unwrap_or_default();
        let id = name.strip_prefix("models/").unwrap_or(name);
        if id.is_empty() {
            continue;
        }
        let methods = m
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        out.push(ModelInfo {
            id: id.into(),
            name: m
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or(id)
                .into(),
            provider: p.id().into(),
            context: m.get("inputTokenLimit").and_then(Value::as_u64),
            max_output: m.get("outputTokenLimit").and_then(Value::as_u64),
            streaming: methods.iter().any(|x| x.contains("stream")),
            vision: id.contains("vision") || id.contains("image") || id.contains("multimodal"),
            ..Default::default()
        });
    }
    out
}

// ---------- documented usage/balance endpoints ----------

pub const OPENAI_USAGE_URL: &str = "https://api.openai.com/v1/usage";
pub const DEEPSEEK_BALANCE_URL: &str = "https://api.deepseek.com/user/balance";
pub const HF_WHOAMI_URL: &str = "https://huggingface.co/api/whoami-v2";

/// One per-model usage row from the OpenAI Usage API (documented, needs a key with the
/// usage scope).
#[derive(Debug, Clone, PartialEq)]
pub struct UsageRow {
    pub day: u64,
    pub model: String,
    pub usage: Usage,
    /// Reported cost when the API includes one; keyed by currency.
    pub cost: std::collections::BTreeMap<String, f64>,
}

/// Fetch daily usage rows (grouped by model) between two unix seconds.
pub fn openai_usage(
    http: &net::Http,
    key: &str,
    from: u64,
    until: u64,
) -> Result<Vec<UsageRow>, net::Error> {
    let url = format!(
        "{OPENAI_USAGE_URL}?start_time={}&end_time={}&bucket_width=1d&group_by=model",
        from,
        until + 1
    );
    let v = http.get_json(&url, &[("Authorization", format!("Bearer {}", key.trim()))])?;
    Ok(parse_openai_usage(&v))
}

pub fn parse_openai_usage(v: &Value) -> Vec<UsageRow> {
    let mut out = vec![];
    for bucket in v.get("data").and_then(Value::as_array).unwrap_or(&vec![]) {
        let day = bucket
            .get("start_time")
            .and_then(Value::as_u64)
            .map(crate::ai::timeutil::day_index);
        let Some(day) = day else { continue };
        for r in bucket
            .get("results")
            .and_then(Value::as_array)
            .unwrap_or(&vec![])
        {
            let g = |k: &str| r.get(k).and_then(Value::as_u64).unwrap_or(0);
            let model = r
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let output = g("output_tokens");
            let usage = Usage {
                input: g("input_tokens").saturating_sub(g("input_cached_tokens")),
                cached_read: g("input_cached_tokens"),
                cache_write: 0,
                output,
                reasoning: g("reasoning_output_tokens").min(output),
                requests: g("num_model_requests"),
            };
            let mut cost = std::collections::BTreeMap::new();
            // cost appears as an object with currency amounts when the API provides it
            if let Some(c) = r.get("cost") {
                match c {
                    Value::Number(n) => {
                        cost.insert("USD".into(), n.as_f64().unwrap_or(0.0));
                    }
                    Value::Object(o) => {
                        for (cur, amount) in o {
                            if let Some(a) = amount.as_f64() {
                                cost.insert(cur.clone(), a);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if model.is_empty() && usage.total() == 0 && usage.requests == 0 && cost.is_empty() {
                continue;
            }
            out.push(UsageRow {
                day,
                model,
                usage,
                cost,
            });
        }
    }
    out
}

/// DeepSeek documented balance endpoint (`GET /user/balance`).
pub fn deepseek_balance(http: &net::Http, key: &str) -> Result<Vec<Balance>, net::Error> {
    let v = http.get_json(
        DEEPSEEK_BALANCE_URL,
        &[("Authorization", format!("Bearer {}", key.trim()))],
    )?;
    Ok(parse_deepseek_balance(&v))
}

pub fn parse_deepseek_balance(v: &Value) -> Vec<Balance> {
    let f = |x: &Value, k: &str| {
        x.get(k)
            .and_then(Value::as_str)
            .and_then(|s| s.replace(',', "").parse::<f64>().ok())
    };
    v.get("balance_infos")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|b| Balance {
                    currency: b
                        .get("currency")
                        .and_then(Value::as_str)
                        .unwrap_or("USD")
                        .into(),
                    total: f(b, "total_balance"),
                    used: None,
                    granted: f(b, "granted_balance"),
                    source: Source::Official,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Hugging Face account status (`whoami-v2`): (name, account type, auth ok).
pub fn hf_whoami(http: &net::Http, token: &str) -> Result<(String, String), net::Error> {
    let v = http.get_json(
        HF_WHOAMI_URL,
        &[("Authorization", format!("Bearer {}", token.trim()))],
    )?;
    let name = v
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ty = v
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    Ok((name, ty))
}

/// Connection test: a cheap authenticated models request.
pub fn test_connection(
    http: &net::Http,
    sp: &Spec,
    key: Option<&str>,
) -> Result<usize, net::Error> {
    let models = discover_models(http, sp, key)?;
    Ok(models.len())
}
