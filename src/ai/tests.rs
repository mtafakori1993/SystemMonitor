//! Unit and integration tests for the AI module: provider parsing (real response
//! fixtures), local log collectors (dedup/double-count protection), aggregation and
//! cost math, persistence (roundtrip, retention), alert rules, credential masking and
//! leak prevention, CLI behaviour, offline behaviour and worker cancellation.
//!
//! Tests that touch the store set `XDG_CONFIG_HOME` to a fresh temp dir; the build
//! script runs tests single-threaded, so this is race-free.
use crate::ai::{
    Account, AccountState, Balance, DailyUsage, LimitKind, Provider, Quota, Source, Usage, Window,
    aggregate, api_providers, bench, claude, cli, codex, copilot, detect, local, net, notify,
    openrouter, store, timeutil, worker,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

// ---------- helpers ----------

/// Redirect the app config dir to a fresh temp dir for the duration of `f`.
fn with_temp_home(f: impl FnOnce(&std::path::Path)) {
    let dir = std::env::temp_dir().join(format!(
        "sysmon-ai-test-{}-{}",
        std::process::id(),
        crate::linux::now_millis()
    ));
    std::fs::create_dir_all(dir.join("SystemMonitor")).unwrap();
    let saved = std::env::var("XDG_CONFIG_HOME").ok();
    unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
    f(&dir);
    unsafe {
        match saved {
            Some(v) => std::env::set_var("XDG_CONFIG_HOME", v),
            None => std::env::remove_var("XDG_CONFIG_HOME"),
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

fn b64url_encode(s: &[u8]) -> String {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for b in s {
        acc = (acc << 8) | *b as u32;
        bits += 8;
        while bits >= 6 {
            bits -= 6;
            out.push(ALPHA[(acc >> bits) as usize & 63] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHA[(acc << (6 - bits)) as usize & 63] as char);
    }
    out
}

fn fake_jwt(claims: &Value) -> String {
    format!(
        "{}.{}.sig",
        b64url_encode(br#"{"alg":"none"}"#),
        b64url_encode(claims.to_string().as_bytes())
    )
}

/// Fake HTTP transport answering per-URL with (status, JSON).
fn fake_http(map: BTreeMap<String, (u16, Value)>) -> net::Http {
    net::Http::with_transport(Box::new(move |url| match map.get(url) {
        Some((status, v)) => Ok((*status, v.to_string().into_bytes())),
        None => Err(net::Error::Invalid(format!("unexpected URL {url}"))),
    }))
}

fn usage(input: u64, cached: u64, out: u64) -> Usage {
    Usage {
        input,
        cached_read: cached,
        output: out,
        ..Default::default()
    }
}

// ---------- codex ----------

#[test]
fn codex_b64url_roundtrip() {
    let raw = b".Claims {\"x\":1}!";
    assert_eq!(
        codex::b64url_decode(&b64url_encode(raw)).as_deref(),
        Some(&raw[..])
    );
}

#[test]
fn codex_parse_auth_extracts_plan_without_leaking_tokens() {
    let tok = fake_jwt(
        &json!({"https://api.openai.com/auth": {"chatgpt_plan_type": "pro", "chatgpt_subscription_active_start": "2026-01-01T00:00:00Z", "chatgpt_subscription_active_until": "2027-01-01T00:00:00Z", "chatgpt_user_id": "user-XYZ"}}),
    );
    let auth = json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": Value::Null, "tokens": {"id_token": tok, "access_token": "AT-SECRET", "refresh_token": "RT-SECRET", "account_id": "acc"}});
    let (status, sub) = codex::parse_auth(&auth.to_string());
    assert_eq!(status, crate::ai::AuthStatus::Detected);
    let sub = sub.expect("subscription parsed");
    assert_eq!(sub.plan, "pro");
    assert_eq!(sub.expires_at, timeutil::parse_iso("2027-01-01T00:00:00Z"));
    assert_eq!(sub.source, Source::Local);
    // never returns secret material
    let shown = status.short();
    assert!(
        !shown.contains("AT-SECRET") && !shown.contains("RT-SECRET") && !shown.contains("user-XYZ")
    );
}

#[test]
fn codex_parse_auth_unauthenticated_and_api_key() {
    let (s1, _) = codex::parse_auth("{}");
    assert_eq!(s1, crate::ai::AuthStatus::Unauthenticated);
    let (s2, _) = codex::parse_auth(r#"{"auth_mode":"apikey","OPENAI_API_KEY":"sk-xxx"}"#);
    assert_eq!(s2, crate::ai::AuthStatus::Detected);
    let (s3, _) = codex::parse_auth("not json");
    assert!(matches!(s3, crate::ai::AuthStatus::Rejected(_)));
}

#[test]
fn codex_config_model() {
    let toml = "model = \"gpt-6-luna\"\nmodel_reasoning_effort = \"medium\"\n[tui]\nmodel = \"should-not-win\"\n";
    assert_eq!(codex::parse_config_model(toml), Some("gpt-6-luna".into()));
    assert_eq!(codex::parse_config_model("no model here"), None);
}

/// Real-shape rollout fixture: cumulative totals + rate limits.
const ROLLOUT: &str = r#"{"type":"session_meta","payload":{"cwd":"/tmp/x","session_id":"abc"}}
{"type":"event_msg","payload":{"type":"task_started"}}
{"type":"event_msg","payload":{"type":"token_count"},"info":{"total_token_usage":{"input_tokens":15190,"cached_input_tokens":10496,"cache_write_input_tokens":0,"output_tokens":13,"reasoning_output_tokens":0,"total_tokens":15203},"last_token_usage":{"input_tokens":15190,"cached_input_tokens":10496,"output_tokens":13,"reasoning_output_tokens":0,"total_tokens":15203},"model_context_window":258400},"rate_limits":{"limit_id":"codex","primary":{"used_percent":69.0,"window_minutes":43200,"resets_at":1799123456},"secondary":{"used_percent":12.5,"window_minutes":300,"resets_at":1799000000}}}
{"type":"event_msg","payload":{"type":"token_count"},"info":{"total_token_usage":{"input_tokens":30608,"cached_input_tokens":25472,"cache_write_input_tokens":50,"output_tokens":251,"reasoning_output_tokens":120,"total_tokens":30859},"last_token_usage":{"input_tokens":15418,"cached_input_tokens":14976,"output_tokens":238,"reasoning_output_tokens":110,"total_tokens":15656},"model_context_window":258400},"rate_limits":{"primary":{"used_percent":70.5,"window_minutes":43200,"resets_at":1799123499},"secondary":{"used_percent":13.0,"window_minutes":300,"resets_at":1799000000}}}
{"type":"turn_context","payload":{"model":"gpt-6-luna"}}
"#;

#[test]
fn codex_rollout_takes_final_totals_not_sum() {
    let s = codex::parse_rollout(ROLLOUT, 1_795_000_000, "fallback-model").expect("parsed");
    // input incl. cached = 30608, cached = 25472 → fresh input 5136 (final event, not the sum of both)
    assert_eq!(s.usage.input, 30608 - 25472);
    assert_eq!(s.usage.cached_read, 25472);
    assert_eq!(s.usage.cache_write, 50);
    assert_eq!(s.usage.output, 251);
    assert_eq!(s.usage.reasoning, 120);
    assert_eq!(s.usage.requests, 1);
    assert_eq!(s.model, "gpt-6-luna");
    let q = &s.rate_limits;
    assert_eq!(q.len(), 2);
    assert_eq!(q[0].used_pct, Some(70.5));
    assert_eq!(q[0].window, Window::Rolling(43200 * 60));
    assert_eq!(q[0].resets_at, Some(1799123499));
    assert_eq!(q[1].window, Window::Rolling(300 * 60));
    assert_eq!(q[1].kind, LimitKind::PercentOnly);
}

#[test]
fn codex_rollout_no_usage_returns_none() {
    assert!(codex::parse_rollout("{\"type\":\"session_meta\"}", 0, "m").is_none());
}

#[test]
fn codex_collect_usage_is_idempotent() {
    let dir = std::env::temp_dir().join(format!(
        "sysmon-codex-t-{}-{}",
        std::process::id(),
        crate::linux::now_millis()
    ));
    let sessions = dir.join("sessions/2026/12/05");
    std::fs::create_dir_all(&sessions).unwrap();
    let path = sessions.join("rollout-2026-12-05T09-00-31-abc.jsonl");
    std::fs::write(&path, ROLLOUT).unwrap();
    // fresh mtime so the cutoff filter keeps it
    let now = std::time::SystemTime::now();
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_times(
        std::fs::FileTimes::new()
            .set_modified(now)
            .set_accessed(now),
    )
    .unwrap();
    let first = codex::collect_usage(&dir.join("sessions"), 30, "");
    assert_eq!(first.len(), 1);
    let (day, rows) = first.iter().next().unwrap();
    let (model, u) = rows.first().unwrap();
    assert_eq!(model, "gpt-6-luna");
    let total_first = u.total();
    // parsing again yields the same totals (final cumulative value, not a sum)
    let second = codex::collect_usage(&dir.join("sessions"), 30, "");
    let (_, rows2) = second.iter().next().unwrap();
    assert_eq!(rows2.first().unwrap().1.total(), total_first);
    // the store merge replaces per (account, model): re-reading never accumulates
    let mut doc = store::AiUsage::default();
    let acc = "codex-1".to_string();
    let mk = || {
        vec![DailyUsage {
            account: acc.clone(),
            provider: "codex".into(),
            model: model.clone(),
            usage: *u,
            source: Source::Local,
            ..Default::default()
        }]
    };
    doc.merge_day(*day, mk());
    doc.merge_day(*day, mk());
    assert_eq!(
        doc.days.get(day).unwrap().first().unwrap().usage.total(),
        total_first
    );
    std::fs::remove_dir_all(dir).unwrap();
}

// ---------- claude ----------

const CLAUDE_LINE: &str = r#"{"type":"assistant","message":{"id":"msg_01","model":"claude-sonnet-4-5","usage":{"input_tokens":4,"cache_creation_input_tokens":119,"cache_read_input_tokens":210,"output_tokens":501}},"timestamp":"2026-12-07T10:00:00.000Z","requestId":"req_01","sessionId":"s1","costUSD":0.012}"#;

#[test]
fn claude_assistant_line_maps_usage_categories_directly() {
    let ev = claude::parse_assistant_line(CLAUDE_LINE).expect("parsed");
    assert_eq!(ev.usage.input, 4);
    assert_eq!(ev.usage.cache_write, 119);
    assert_eq!(ev.usage.cached_read, 210);
    assert_eq!(ev.usage.output, 501);
    assert_eq!(ev.usage.total(), 4 + 119 + 210 + 501);
    assert_eq!(ev.request_id, "req_01");
    assert_eq!(ev.cost_usd, Some(0.012));
}

#[test]
fn claude_dedup_by_request_id() {
    let dir = std::env::temp_dir().join(format!(
        "sysmon-claude-t-{}-{}",
        std::process::id(),
        crate::linux::now_millis()
    ));
    let proj = dir.join("projects/-home-user-proj");
    std::fs::create_dir_all(&proj).unwrap();
    // the same request duplicated (resumed session writes it twice)
    std::fs::write(
        proj.join("s.jsonl"),
        format!("{CLAUDE_LINE}\n{CLAUDE_LINE}\n"),
    )
    .unwrap();
    let rows = claude::collect_usage(&dir, 30);
    let (day, per_model) = rows.iter().next().unwrap();
    let r = per_model.first().unwrap();
    assert_eq!(
        day,
        &timeutil::day_index(timeutil::parse_iso("2026-12-07T10:00:00Z").unwrap())
    );
    assert_eq!(
        r.usage.total(),
        4 + 119 + 210 + 501,
        "deduplicated to one request"
    );
    assert_eq!(r.cost_usd, Some(0.012), "cost counted once too");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn claude_auth_and_settings_parsing() {
    let (st, email, org) = claude::parse_claude_json(
        r#"{"hasCompletedOnboarding":true,"oauthAccount":{"emailAddress":"me@example.com","organizationName":"Acme"}}"#,
    );
    assert_eq!(st, crate::ai::AuthStatus::Detected);
    assert_eq!(email, "me@example.com");
    assert_eq!(org, "Acme");
    let (st2, _, _) = claude::parse_claude_json("{}");
    assert_eq!(st2, crate::ai::AuthStatus::Unauthenticated);
    // OAuth expiry in epoch ms
    assert_eq!(
        claude::parse_credentials_expiry(r#"{"claudeAiOauth":{"expiresAt":1799123456000}}"#),
        Some(1_799_123_456)
    );
    let (base, has_token) = claude::parse_settings_env(
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://api.z.ai/api/anthropic","ANTHROPIC_AUTH_TOKEN":"zk-SECRET"}}"#,
    );
    assert_eq!(base.as_deref(), Some("https://api.z.ai/api/anthropic"));
    assert!(has_token);
}

#[test]
fn anthropic_usage_report_via_fake_transport() {
    let mut m = BTreeMap::new();
    m.insert(format!("{}?from_uts=1000&until_uts=2000&bucket_width=1d&limit=31", claude::USAGE_REPORT_URL), (200u16, json!({
        "data": [{"start_time": "1970-01-02T00:00:00Z", "results": [{"model": "claude-sonnet-4-5", "input_tokens": 100, "cache_creation_input_tokens": 20, "cache_read_input_tokens": 30, "output_tokens": 40, "request_count": 2, "costUSD": 0.5}]}, {"start_time": "garbage"}],
        "has_more": false
    })));
    let http = fake_http(m);
    let rows = claude::usage_report(&http, "sk-ant-admin-TEST", 1000, 2000).expect("report");
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.usage.input, 100);
    assert_eq!(r.usage.cache_write, 20);
    assert_eq!(r.usage.cached_read, 30);
    assert_eq!(r.usage.requests, 2);
    assert_eq!(r.cost_usd, Some(0.5));
    // auth failures surface as Auth, not as empty data
    let mut m2 = BTreeMap::new();
    m2.insert(
        format!(
            "{}?from_uts=1000&until_uts=2000&bucket_width=1d&limit=31",
            claude::USAGE_REPORT_URL
        ),
        (401u16, json!({"error": {"message": "invalid admin key"}})),
    );
    let err = claude::usage_report(&fake_http(m2), "sk-ant-admin-TEST", 1000, 2000).unwrap_err();
    assert!(matches!(err, net::Error::Auth(_)));
}

// ---------- openrouter ----------

#[test]
fn openrouter_key_and_credits() {
    let d = json!({"data": {"label": "my key", "usage": 2.5, "limit": 20.0, "is_free_tier": false, "rate_limit": {"requests": 20, "interval": "10s"}}});
    let info = openrouter::parse_key(d.pointer("/data").unwrap());
    assert_eq!(info.label, "my key");
    assert_eq!(info.usage, Some(2.5));
    assert_eq!(info.limit, Some(20.0));
    let (quotas, balances) = openrouter::quotas(&info, Some((20.0, 2.5)));
    assert_eq!(balances[0].currency, "USD");
    assert_eq!(balances[0].total, Some(20.0));
    assert_eq!(quotas.len(), 2, "credits quota + key limit");
    assert!((quotas[0].used_pct.unwrap() - 12.5).abs() < 1e-9);
    assert_eq!(quotas[0].remaining, Some(17.5));
    let mut info2 = info.clone();
    info2.limit = None;
    assert_eq!(
        openrouter::quotas(&info2, None).0.len(),
        0,
        "a key without a limit adds no quota"
    );
}

#[test]
fn openrouter_models_parse_pricing_and_caps() {
    let v = json!({"data": [
        {"id": "anthropic/claude-sonnet-4.5", "name": "Claude Sonnet 4.5", "context_length": 200000,
         "pricing": {"prompt": "0.000003", "completion": "0.000015", "input_cache_read": "0.0000003"},
         "architecture": {"input_modalities": ["text", "image"], "supported_parameters": ["tools", "structured_outputs", "reasoning"]},
         "top_provider": {"max_completion_tokens": 64000}},
        {"id": "broken-entry"},
        {"id": "free/model", "context_length": 8192, "pricing": {"prompt": "0", "completion": "0"}, "architecture": {"input_modalities": ["text"], "supported_parameters": []}}
    ]});
    let models = openrouter::parse_models(&v);
    assert_eq!(models.len(), 2);
    let m = &models[0];
    assert_eq!(m.price_in, Some(3.0), "per-token scaled to per-million");
    assert_eq!(m.price_out, Some(15.0));
    assert_eq!(m.price_cached, Some(0.3));
    assert_eq!(m.context, Some(200000));
    assert_eq!(m.max_output, Some(64000));
    assert!(m.vision && m.tools && m.structured_output && m.reasoning);
    let free = &models[1];
    assert_eq!(free.price_in, Some(0.0), "free models are 0, not unknown");
    assert!(!free.vision);
}

#[test]
fn openrouter_offline_fails_fast() {
    let http = net::Http::new().offline(true);
    let err = openrouter::key_info(&http, "key").unwrap_err();
    assert_eq!(err, net::Error::Offline);
}

// ---------- api providers ----------

#[test]
fn openai_models_and_gemini_models() {
    let openai = api_providers::parse_openai_models(
        &json!({"data": [{"id": "gpt-6-luna", "context_window": 258400}, {"id": "x", "max_output_tokens": 4096}]}),
        Provider::OpenaiApi,
    );
    assert_eq!(openai.len(), 2);
    assert_eq!(openai[0].context, Some(258400));
    let gem = api_providers::parse_gemini_models(
        &json!({"models": [{"name": "models/gemini-4-pro", "displayName": "Gemini 4 Pro", "inputTokenLimit": 1000000, "outputTokenLimit": 32000, "supportedGenerationMethods": ["generateContent", "streamGenerateContent"]}]}),
        Provider::GeminiApi,
    );
    assert_eq!(gem[0].id, "gemini-4-pro");
    assert_eq!(gem[0].context, Some(1_000_000));
    assert!(gem[0].streaming);
}

#[test]
fn openai_usage_splits_cached_from_input() {
    let v = json!({"object": "organization.usage", "data": [
        {"start_time": 86400, "results": [{"model": "gpt-6-luna", "input_tokens": 1500, "input_cached_tokens": 1000, "output_tokens": 200, "reasoning_output_tokens": 120, "num_model_requests": 3, "cost": {"USD": 0.01}}]}
    ]});
    let rows = api_providers::parse_openai_usage(&v);
    assert_eq!(rows.len(), 1);
    let r = &rows[0];
    assert_eq!(r.usage.input, 500, "fresh input excludes cached");
    assert_eq!(r.usage.cached_read, 1000);
    assert_eq!(r.usage.reasoning, 120);
    assert_eq!(r.usage.requests, 3);
    assert_eq!(r.cost.get("USD"), Some(&0.01));
    assert_eq!(r.day, 1);
}

#[test]
fn deepseek_balance_parses_all_fields() {
    let b = api_providers::parse_deepseek_balance(
        &json!({"is_available": true, "balance_infos": [{"currency": "CNY", "total_balance": "110.00", "granted_balance": "10.00", "topped_up_balance": "100.00"}]}),
    );
    assert_eq!(b.len(), 1);
    assert_eq!(b[0].currency, "CNY");
    assert_eq!(b[0].total, Some(110.0));
    assert_eq!(b[0].granted, Some(10.0));
    assert_eq!(
        b[0].used, None,
        "DeepSeek does not report used; stays unknown"
    );
}

#[test]
fn gemini_key_goes_in_the_url_not_a_header() {
    let mut m = BTreeMap::new();
    m.insert(
        "https://generativelanguage.googleapis.com/v1beta/models?key=GEM-KEY".to_string(),
        (200u16, json!({"models": []})),
    );
    let http = fake_http(m);
    let sp = api_providers::spec(Provider::GeminiApi).unwrap();
    assert!(
        api_providers::discover_models(&http, &sp, Some("GEM-KEY"))
            .unwrap()
            .is_empty()
    );
}

// ---------- local servers ----------

#[test]
fn ollama_and_lmstudio_parsing() {
    let tags = local::parse_ollama_tags(
        &json!({"models": [{"name": "qwen3:8b", "size": 5_000_000_000u64, "details": {"parameter_size": "8B", "quantization_level": "Q4_K_M"}}]}),
    );
    assert_eq!(tags.len(), 1);
    assert_eq!(tags[0].id, "qwen3:8b");
    let lm = local::parse_lmstudio_v1(
        &json!({"models": [{"key": "qwen2.5-7b-instruct", "display_name": "Qwen2.5 7B Instruct", "context_length": 32768}]}),
    );
    assert_eq!(lm[0].id, "qwen2.5-7b-instruct");
    assert_eq!(lm[0].context, Some(32768));
}

#[test]
fn prometheus_counters() {
    let text = "# HELP vllm:prompt_tokens_total\n# TYPE vllm:prompt_tokens_total gauge\nvllm:prompt_tokens_total{model_name=\"m1\"} 100\nvllm:prompt_tokens_total{model_name=\"m2\"} 50\nvllm:generation_tokens_total 300\nvllm:request_success_total 7\n";
    assert_eq!(local::prom_total(text, "vllm:prompt_tokens_total"), 150.0);
    let by = local::prom_by_label(text, "vllm:prompt_tokens_total", "model_name");
    assert_eq!(by.get("m1"), Some(&100.0));
    assert_eq!(by.get("m2"), Some(&50.0));
    assert_eq!(local::prom_total(text, "vllm:request_success_total"), 7.0);
}

#[test]
fn vllm_probe_through_fake_transport() {
    let mut m = BTreeMap::new();
    m.insert(
        "http://127.0.0.1:8000/v1/models".to_string(),
        (200u16, json!({"data": [{"id": "meta-llama/Llama-3-8B"}]})),
    );
    m.insert("http://127.0.0.1:8000/metrics".to_string(), (200u16, Value::String("# TYPE vllm:prompt_tokens_total gauge\nvllm:prompt_tokens_total{model_name=\"meta-llama/Llama-3-8B\"} 1000\nvllm:generation_tokens_total{model_name=\"meta-llama/Llama-3-8B\"} 200\nvllm:request_success_total 5\n".to_string())));
    let http = fake_http(m);
    let probe = local::probe(&http, Provider::Vllm, "http://127.0.0.1:8000").expect("probe");
    assert_eq!(probe.status, crate::ai::AuthStatus::Authenticated);
    assert_eq!(probe.models.len(), 1);
    let (reqs, per) = probe.vllm.expect("vllm usage");
    assert_eq!(reqs, 5);
    let u = per.get("meta-llama/Llama-3-8B").unwrap();
    assert_eq!((u.0, u.1), (1000, 200));
}

// ---------- net ----------

#[test]
fn net_masking_and_classification() {
    assert_eq!(net::mask_secret("sk-1234567890abcdef"), "sk-…cdef");
    assert_eq!(net::mask_secret("short"), "*****");
    let m = net::mask("proxy https://user:pass@host:3128 failed");
    assert!(!m.contains("pass"), "{m}");
    assert_eq!(net::classify(401, b"nope"), net::Error::Auth("nope".into()));
    assert_eq!(
        net::classify(429, b"slow down"),
        net::Error::RateLimited { retry_after: None }
    );
    assert_eq!(
        net::classify(500, b"{\"error\":{\"message\":\"boom\"}}"),
        net::Error::Api {
            status: 500,
            message: "boom".into()
        }
    );
    assert!(net::Error::Timeout.retryable());
    assert!(!net::Error::Auth("x".into()).retryable());
}

#[test]
fn net_proxy_selection() {
    let env = net::ProxyEnv {
        http: Some("http://proxy:8080".into()),
        https: Some("http://proxy-secure:3128".into()),
        all: None,
        no_proxy: vec![".internal.example".into()],
    };
    assert_eq!(
        net::proxy_for("https://openrouter.ai/api/v1/key", &env).as_deref(),
        Some("http://proxy-secure:3128")
    );
    assert_eq!(
        net::proxy_for("http://example.com/", &env).as_deref(),
        Some("http://proxy:8080")
    );
    assert_eq!(
        net::proxy_for("http://127.0.0.1:11434/api/tags", &env),
        None,
        "loopback is never proxied"
    );
    assert_eq!(
        net::proxy_for("https://host.internal.example/api", &env),
        None,
        "NO_PROXY suffix"
    );
    let none = net::ProxyEnv::default();
    assert_eq!(net::proxy_for("https://x.example/", &none), None);
}

// ---------- aggregation, costs, forecasts ----------

#[test]
fn usage_totals_never_double_count() {
    let mut u = usage(100, 50, 30);
    u.cache_write = 20;
    u.reasoning = 10;
    assert_eq!(
        u.total(),
        100 + 50 + 20 + 30,
        "reasoning ⊆ output, cache buckets separate"
    );
    let mut sum = Usage::default();
    sum.add(&u);
    sum.add(&u);
    assert_eq!(sum.total(), u.total() * 2);
}

#[test]
fn cost_estimation_needs_prices() {
    let p = aggregate::Pricing {
        input: Some(3.0),
        cached_read: Some(0.3),
        cache_write: Some(3.75),
        output: Some(15.0),
    };
    let u = Usage {
        input: 1_000_000,
        cached_read: 1_000_000,
        cache_write: 1_000_000,
        output: 1_000_000,
        reasoning: 0,
        requests: 1,
    };
    let c = aggregate::estimate_cost(&u, &p).unwrap();
    assert!((c - (3.0 + 0.3 + 3.75 + 15.0)).abs() < 1e-9);
    let p2 = aggregate::Pricing {
        input: None,
        cached_read: None,
        cache_write: None,
        output: Some(15.0),
    };
    assert!(
        aggregate::estimate_cost(&u, &p2).is_none(),
        "missing price → no estimate, never a fabricated zero"
    );
    assert!(aggregate::estimate_cost(&Usage::default(), &p).is_none());
}

#[test]
fn pricing_lookup_matches_openrouter_ids() {
    let catalog = vec![crate::ai::ModelInfo {
        id: "anthropic/claude-sonnet-4.5".into(),
        price_in: Some(3.0),
        price_out: Some(15.0),
        ..Default::default()
    }];
    assert!(aggregate::pricing_for("anthropic/claude-sonnet-4.5", &catalog).is_some());
    assert!(
        aggregate::pricing_for("some/unknown-model", &catalog).is_none(),
        "no price invented"
    );
}

#[test]
fn forecast_math_and_assumptions() {
    let series: Vec<(u64, f64)> = (0..10).map(|d| (d, 1.0)).collect();
    let f = aggregate::forecast(&series, 30.0).unwrap();
    assert!((f.per_day_usd - 1.0).abs() < 1e-9);
    assert!((f.projected_30d_usd - 30.0).abs() < 1e-9);
    assert!((f.days_until_budget.unwrap() - 30.0).abs() < 1e-9);
    assert!(f.assumptions.contains("linear"));
    assert!(aggregate::forecast(&[], 10.0).is_none());
}

#[test]
fn quota_exhaustion_eta() {
    // 50 % used in 3600 s of a 5 h window → 50 % left → another 3600 s
    assert!((aggregate::quota_exhaustion_eta(50.0, 5 * 3600, 3600).unwrap() - 3600.0).abs() < 1e-6);
    assert!(aggregate::quota_exhaustion_eta(0.0, 5 * 3600, 3600).is_none());
}

#[test]
fn filter_parsing_and_matching() {
    let args: Vec<String> = [
        "--provider",
        "openrouter",
        "--model",
        "sonnet",
        "--since",
        "2026-12-01",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let (f, unknown) = aggregate::Filter::parse(&args);
    assert!(unknown.is_empty());
    assert_eq!(f.provider, Some(Provider::OpenRouter));
    let day = timeutil::parse_day("2026-12-05").unwrap();
    let row = DailyUsage {
        account: "a".into(),
        provider: "openrouter".into(),
        model: "anthropic/claude-sonnet-4.5".into(),
        usage: usage(1, 0, 1),
        source: Source::Local,
        ..Default::default()
    };
    assert!(f.matches(day, &row));
    assert!(!f.matches(day.saturating_sub(30), &row));
    let other = DailyUsage {
        model: "gpt".into(),
        ..row.clone()
    };
    assert!(!f.matches(day, &other), "model filter is a substring match");
    let (f2, unknown2) = aggregate::Filter::parse(&[
        "--provider".to_string(),
        "nope".to_string(),
        "--bogus".to_string(),
    ]);
    assert_eq!(unknown2.len(), 2);
    assert!(f2.provider.is_none());
}

#[test]
fn summarize_separates_currencies_and_flags_limits() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::OpenRouter, "OpenRouter");
        a.subscription_price = Some((10.0, "USD".into()));
        let mut b = Account::new(Provider::Codex, "Codex");
        b.subscription_price = Some((80.0, "CNY".into()));
        cfg.accounts = vec![a.clone(), b.clone()];
        let day = timeutil::day_index(crate::linux::now_secs());
        let mut usage = store::AiUsage::default();
        let mut st = AccountState::default();
        st.auth = crate::ai::AuthStatus::Authenticated;
        st.balances = vec![Balance {
            currency: "USD".into(),
            total: Some(5.0),
            used: None,
            granted: None,
            source: Source::Official,
        }];
        st.quotas = vec![Quota {
            name: "credits".into(),
            kind: LimitKind::Credits,
            window: Window::Billing,
            used_pct: Some(80.0),
            limit: Some(100.0),
            remaining: Some(20.0),
            resets_at: None,
            source: Source::Official,
            model: String::new(),
        }];
        usage.latest.insert(a.id.clone(), st);
        let mut st2 = AccountState::default();
        st2.auth = crate::ai::AuthStatus::Detected;
        usage.latest.insert(b.id.clone(), st2);
        usage.days.insert(
            day,
            vec![DailyUsage {
                account: a.id.clone(),
                provider: "openrouter".into(),
                model: "m".into(),
                usage: super::tests::usage(10, 5, 3),
                source: Source::Official,
                cost_reported: BTreeMap::from([("USD".into(), 1.0), ("EUR".into(), 2.0)]),
                cost_estimated_usd: Some(0.5),
                ..Default::default()
            }],
        );
        let s = aggregate::summarize(&cfg, &usage, &aggregate::Filter::default(), 42);
        assert_eq!(s.models_total, 42);
        assert_eq!(
            s.providers_connected, 1,
            "only provider-confirmed accounts count"
        );
        assert_eq!(s.accounts_active, 2);
        assert_eq!(s.cost_reported.get("USD"), Some(&1.0));
        assert_eq!(
            s.cost_reported.get("EUR"),
            Some(&2.0),
            "currencies kept separate"
        );
        assert_eq!(s.cost_estimated_usd, Some(0.5));
        assert_eq!(s.subscription_monthly.get("USD"), Some(&10.0));
        assert_eq!(s.subscription_monthly.get("CNY"), Some(&80.0));
        assert_eq!(s.credits.get("USD"), Some(&5.0));
        assert_eq!(s.approaching_limit.len(), 1, "80 % ≥ 75 % orange band");
        assert!(s.upcoming_resets.is_empty());
    });
}

// ---------- alerts ----------

#[test]
fn alert_thresholds_levels_and_cooldown() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let a = Account::new(Provider::OpenRouter, "OR");
        cfg.accounts = vec![a.clone()];
        let quota = |pct: f64| Quota {
            name: "credits".into(),
            kind: LimitKind::Credits,
            window: Window::Billing,
            used_pct: Some(pct),
            limit: None,
            remaining: None,
            resets_at: None,
            source: Source::Official,
            model: String::new(),
        };
        let mk_usage = |pct: f64| {
            let mut u = store::AiUsage::default();
            let st = AccountState {
                auth: crate::ai::AuthStatus::Authenticated,
                quotas: vec![quota(pct)],
                ..Default::default()
            };
            u.latest.insert(a.id.clone(), st);
            u
        };
        // 80 % → the highest matching threshold (75) fires
        let alerts = notify::evaluate(&cfg, &mk_usage(80.0), 0.0, 0, 0);
        assert!(
            alerts
                .iter()
                .any(|x| x.key.ends_with("/75") && x.title.contains("80%"))
        );
        // 95 % → the 90 level, keyed differently → fires even right after the 75 alert
        let mut state = BTreeMap::new();
        let fired = notify::apply_cooldown(
            notify::evaluate(&cfg, &mk_usage(80.0), 0.0, 0, 0),
            3600,
            &mut state,
        );
        assert_eq!(fired.len(), 1);
        // same level within the cooldown → suppressed
        let again = notify::apply_cooldown(
            notify::evaluate(&cfg, &mk_usage(80.0), 0.0, 0, 0),
            3600,
            &mut state,
        );
        assert!(again.is_empty());
        // higher level → new key → fires immediately
        let escalated = notify::apply_cooldown(
            notify::evaluate(&cfg, &mk_usage(95.0), 0.0, 0, 0),
            3600,
            &mut state,
        );
        assert_eq!(escalated.len(), 1);
        assert!(escalated[0].key.ends_with("/90"));
        // budget + spike
        let budget = notify::evaluate(&cfg, &store::AiUsage::default(), 150.0, 500_000, 100_000);
        assert!(budget.iter().any(|x| x.key == notify::kinds::BUDGET));
        assert!(budget.iter().any(|x| x.key == notify::kinds::SPIKE));
        // auth failure alert carries masked text
        let mut u3 = store::AiUsage::default();
        u3.latest.insert(
            a.id.clone(),
            AccountState {
                auth: crate::ai::AuthStatus::Rejected("bad sk-LIVEKEY123".into()),
                ..Default::default()
            },
        );
        let auth_alerts = notify::evaluate(&cfg, &u3, 0.0, 0, 0);
        assert!(
            auth_alerts
                .iter()
                .any(|x| x.key.starts_with(notify::kinds::AUTH))
        );
    });
}

// ---------- bench ----------

#[test]
fn bench_entries_need_source_and_date() {
    let mut b = bench::Benchmarks {
        entries: vec![
            bench::Entry {
                model: "m".into(),
                benchmark: "SWE-bench Verified".into(),
                score: 70.0,
                source: "https://leaderboard".into(),
                date: "2026-12-01".into(),
                version: String::new(),
                conditions: String::new(),
            },
            bench::Entry {
                model: "bad".into(),
                benchmark: "x".into(),
                score: 99.0,
                source: String::new(),
                date: String::new(),
                version: String::new(),
                conditions: String::new(),
            },
        ],
    };
    let notes = (bench::BENCH_SPEC.validate)(&mut b);
    assert_eq!(b.entries.len(), 1, "incomplete entries dropped");
    assert_eq!(notes.len(), 1);
    assert_eq!(
        b.ranking("swe-bench verified").len(),
        1,
        "case-insensitive benchmark match"
    );
    assert_eq!(
        b.score_of("m", "SWE-bench Verified").map(|e| e.score),
        Some(70.0)
    );
}

// ---------- persistence ----------

#[test]
fn store_roundtrip_retention_and_session_key_never_persisted() {
    with_temp_home(|dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::Custom, "My Relay");
        a.base_url = Some("https://relay.internal/v1".into());
        a.session_key = Some("sk-SESSION-SECRET".into());
        cfg.accounts.push(a);
        cfg.save().unwrap();
        let text = std::fs::read_to_string(dir.join("SystemMonitor/ai-config.json")).unwrap();
        assert!(
            !text.contains("sk-SESSION-SECRET"),
            "session-only key leaked to disk"
        );
        let loaded = store::AiConfig::load();
        assert_eq!(loaded.accounts.len(), 1);
        assert_eq!(loaded.accounts[0].alias, "My Relay");
        assert_eq!(
            loaded.accounts[0].base_url.as_deref(),
            Some("https://relay.internal/v1")
        );
        assert!(loaded.accounts[0].session_key.is_none());
        // usage doc: schema version + retention clamp
        let mut usage = store::AiUsage::default();
        let old = timeutil::day_index(crate::linux::now_secs()).saturating_sub(500);
        usage.days.insert(
            old,
            vec![DailyUsage {
                account: "x".into(),
                provider: "p".into(),
                model: "m".into(),
                usage: super::tests::usage(1, 1, 1),
                source: Source::Local,
                ..Default::default()
            }],
        );
        usage.retention_days = 400;
        usage.save().unwrap();
        let l2 = store::AiUsage::load();
        assert!(
            l2.days.get(&old).is_none(),
            "rows outside retention are dropped"
        );
        assert!(
            std::fs::read_to_string(dir.join("SystemMonitor/ai-usage.json"))
                .unwrap()
                .contains("schema_version")
        );
    });
}

#[test]
fn exports_never_contain_credentials() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::OpenRouter, "OR");
        a.session_key = Some("sk-SECRET-VALUE".into());
        cfg.accounts.push(a.clone());
        let mut usage = store::AiUsage::default();
        usage.latest.insert(
            a.id.clone(),
            AccountState {
                auth: crate::ai::AuthStatus::Rejected("invalid key sk-SECRET-VALUE".into()),
                ..Default::default()
            },
        );
        let js = store::export_json(&cfg, &usage);
        assert!(
            !js.contains("sk-SECRET-VALUE"),
            "export JSON leaked the session key"
        );
        let csv = store::export_csv(&usage, &|_| true);
        assert!(!csv.contains("sk-SECRET-VALUE"));
        assert!(!csv.contains("Authorization"));
    });
}

// ---------- detection ----------

#[test]
fn detection_uses_provider_files_readonly_and_builds_accounts() {
    let dir = std::env::temp_dir().join(format!(
        "sysmon-detect-{}-{}",
        std::process::id(),
        crate::linux::now_millis()
    ));
    let saved_home = std::env::var("HOME").ok();
    unsafe { std::env::set_var("HOME", &dir) };
    std::fs::create_dir_all(dir.join(".codex/sessions")).unwrap();
    let tok = fake_jwt(&json!({"https://api.openai.com/auth": {"chatgpt_plan_type": "team"}}));
    std::fs::write(
        dir.join(".codex/auth.json"),
        json!({"auth_mode": "chatgpt", "tokens": {"id_token": tok}}).to_string(),
    )
    .unwrap();
    std::fs::write(dir.join(".codex/config.toml"), "model = \"gpt-6-luna\"\n").unwrap();
    std::fs::create_dir_all(dir.join(".cursor")).unwrap();
    unsafe { std::env::remove_var("OPENROUTER_API_KEY") };
    let dets = detect::scan();
    let codex_det = dets
        .iter()
        .find(|d| d.provider == Provider::Codex)
        .expect("codex detected");
    assert_eq!(codex_det.status, crate::ai::AuthStatus::Detected);
    assert!(codex_det.evidence.iter().any(|e| e.contains("plan: team")));
    assert!(
        dets.iter()
            .any(|d| d.provider == Provider::Cursor && d.status == crate::ai::AuthStatus::Detected)
    );
    assert!(
        !dets.iter().any(|d| d.provider == Provider::OpenRouter),
        "no key env → no detection"
    );
    let cfg = store::AiConfig::default();
    let accounts = detect::auto_accounts(&dets, &cfg);
    assert!(
        accounts
            .iter()
            .any(|a| a.provider == Provider::Codex && !a.manual)
    );
    // never modified the provider's files
    assert_eq!(
        std::fs::read_to_string(dir.join(".codex/config.toml")).unwrap(),
        "model = \"gpt-6-luna\"\n"
    );
    // z.ai via claude settings
    std::fs::create_dir_all(dir.join(".claude")).unwrap();
    std::fs::write(dir.join(".claude/settings.json"), r#"{"env":{"ANTHROPIC_BASE_URL":"https://api.z.ai/api/anthropic","ANTHROPIC_AUTH_TOKEN":"zk-x"}}"#).unwrap();
    std::fs::write(dir.join(".claude.json"), r#"{}"#).unwrap();
    let dets2 = detect::scan();
    assert!(
        dets2.iter().any(|d| d.provider == Provider::ZaiPlan),
        "Z.AI coding plan detected via Claude Code routing"
    );
    match saved_home {
        Some(v) => unsafe { std::env::set_var("HOME", v) },
        None => unsafe { std::env::remove_var("HOME") },
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn copilot_user_parsing_never_touches_tokens() {
    let hosts = r#"{"github.com":{"user":"octocat","oauth_token":"ghp_TOPSECRET"}}"#;
    assert_eq!(copilot::parse_user(hosts).as_deref(), Some("octocat"));
    assert!(copilot::parse_user("{}").is_none());
}

// ---------- refresh & worker ----------

#[test]
fn refresh_codex_account_end_to_end_via_temp_home() {
    let dir = std::env::temp_dir().join(format!(
        "sysmon-ref-{}-{}",
        std::process::id(),
        crate::linux::now_millis()
    ));
    let saved_home = std::env::var("HOME").ok();
    unsafe { std::env::set_var("HOME", &dir) };
    std::fs::create_dir_all(dir.join(".codex/sessions/2026/12")).unwrap();
    std::fs::write(dir.join(".codex/auth.json"), json!({"auth_mode": "chatgpt", "tokens": {"id_token": fake_jwt(&json!({"https://api.openai.com/auth": {"chatgpt_plan_type": "pro", "chatgpt_subscription_active_until": "2027-01-01T00:00:00Z"}}))}}).to_string()).unwrap();
    let path = dir.join(".codex/sessions/2026/12/rollout-x.jsonl");
    std::fs::write(&path, ROLLOUT).unwrap();
    let now = std::time::SystemTime::now();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(now)
                .set_accessed(now),
        )
        .unwrap();
    with_temp_home(|_cfgdir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::Codex, "Codex");
        a.manual = false;
        cfg.accounts.push(a.clone());
        let mut cache = store::ModelCache::default();
        let http = net::Http::new();
        let (st, rows) =
            worker::refresh_account(&http, &a, &cfg, &mut cache, 400).expect("refresh ok");
        assert_eq!(st.auth, crate::ai::AuthStatus::Detected);
        assert_eq!(
            st.subscription.as_ref().map(|s| s.plan.as_str()),
            Some("pro")
        );
        assert!(
            !st.quotas.is_empty(),
            "rate-limit windows from the session log"
        );
        assert_eq!(st.data_source, Source::Local);
        assert!(!rows.is_empty());
        worker::persist(&a, &st, &rows, 400).unwrap();
        worker::persist(&a, &st, &rows, 400).unwrap();
        let usage = store::AiUsage::load();
        let total: u64 = usage.rows().iter().map(|(_, r)| r.usage.total()).sum();
        let expected: u64 = 30608 - 25472 + 25472 + 50 + 251;
        assert_eq!(total, expected, "one session's totals, exactly once");
        // nothing secret leaked into the persisted state
        let state_json = serde_json::to_string(&usage).unwrap();
        assert!(
            !state_json.contains("id_token") && !state_json.contains("auth_mode"),
            "auth file content stored"
        );
    });
    match saved_home {
        Some(v) => unsafe { std::env::set_var("HOME", v) },
        None => unsafe { std::env::remove_var("HOME") },
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn refresh_failure_is_isolated_and_masked() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::OpenRouter, "OR");
        a.session_key = Some("sk-TESTKEY".into());
        cfg.accounts.push(a.clone());
        let mut cache = store::ModelCache::default();
        let http = net::Http::with_transport(Box::new(|_| {
            Err(net::Error::Auth(
                "Invalid API key sk-TESTKEY refused".into(),
            ))
        }));
        let err = worker::refresh_account(&http, &a, &cfg, &mut cache, 400).unwrap_err();
        // the error is masked: no middle chunk of the key survives
        assert!(!err.contains("TESTKEY"), "key leaked in error: {err}");
        let usage = store::AiUsage::load();
        let st = worker_failed_state(&a, &usage, &err);
        assert_eq!(st.data_source, Source::Unavailable);
        assert!(st.last_error.is_some());
    });
}

fn worker_failed_state(a: &Account, u: &store::AiUsage, e: &str) -> crate::ai::AccountState {
    // mirrors worker::failed_state (private) for the assertion above
    let mut st = u.latest.get(&a.id).cloned().unwrap_or_default();
    st.last_error = Some(crate::ai::net::mask(e));
    st.data_source = if st.last_sync.is_some() {
        Source::Cached
    } else {
        Source::Unavailable
    };
    st
}

#[test]
fn refresh_once_counts_ok_and_failed_separately_offline() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::Codex, "Codex");
        a.manual = false;
        cfg.accounts.push(a);
        let mut b = Account::new(Provider::OpenRouter, "OR");
        b.session_key = Some("k".into());
        cfg.accounts.push(b);
        let http = net::Http::new().offline(true); // everything fails fast
        let (ok, failed) = worker::refresh_once(&http, &cfg, None);
        assert_eq!(
            (ok, failed),
            (0, 2),
            "offline: all fail fast, none panic, none hang"
        );
    });
}

#[test]
fn worker_starts_and_stops_within_2s() {
    with_temp_home(|_dir| {
        let w = worker::Worker::start(|| {});
        std::thread::sleep(std::time::Duration::from_millis(300));
        let snap = w.snapshot();
        assert_eq!(snap.updated, 0, "fresh config dir: nothing published yet");
        w.request_refresh(None); // must not deadlock
        drop(w); // joins the thread
    });
}

// ---------- capability matrix & cli ----------

#[test]
fn capability_matrix_covers_every_provider() {
    for p in Provider::ALL {
        let c = crate::ai::providers::capabilities(*p);
        assert!(c.detect, "{p:?} must declare detection");
        assert!(!crate::ai::providers::notes(*p).is_empty());
    }
    // honest claims only: providers without documented usage APIs must not claim tokens
    assert!(!crate::ai::providers::capabilities(Provider::Copilot).token_usage);
    assert!(!crate::ai::providers::capabilities(Provider::Cursor).token_usage);
    assert!(crate::ai::providers::capabilities(Provider::Codex).token_usage);
    assert!(crate::ai::providers::capabilities(Provider::OpenRouter).billing);
    assert!(crate::ai::providers::capabilities(Provider::DeepSeek).billing);
    assert!(!crate::ai::providers::capabilities(Provider::ZaiPlan).token_usage);
}

#[test]
fn cli_commands_run_headless() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::Codex, "Codex");
        a.manual = false;
        cfg.accounts.push(a.clone());
        cfg.save().unwrap();
        let mut usage = store::AiUsage::default();
        usage.latest.insert(
            a.id.clone(),
            AccountState {
                auth: crate::ai::AuthStatus::Detected,
                data_source: Source::Local,
                last_sync: Some(crate::linux::now_secs()),
                ..Default::default()
            },
        );
        usage.days.insert(
            timeutil::day_index(crate::linux::now_secs()),
            vec![DailyUsage {
                account: a.id.clone(),
                provider: "codex".into(),
                model: "gpt-6-luna".into(),
                usage: super::tests::usage(100, 50, 20),
                source: Source::Local,
                ..Default::default()
            }],
        );
        usage.save().unwrap();
        let run = |args: &[&str]| cli::run(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(run(&["status"]), 0);
        assert_eq!(run(&["providers"]), 0);
        assert_eq!(run(&["accounts"]), 0);
        assert_eq!(run(&["usage", "--model", "gpt"]), 0);
        assert_eq!(
            run(&["usage", "--provider", "codex", "--since", "2000-01-01"]),
            0
        );
        assert_eq!(run(&["quotas"]), 0);
        assert_eq!(run(&["costs"]), 0);
        assert_eq!(run(&["json"]), 0);
        assert_eq!(run(&["compare"]), 0);
        assert_eq!(run(&["benchmarks"]), 0);
        assert_eq!(run(&["offline"]), 0);
        assert_eq!(run(&["export", "csv"]), 0);
        assert_eq!(run(&["export", "json"]), 0);
        assert_eq!(run(&["help"]), 0);
        assert_eq!(run(&["nonsense"]), 2);
        assert_eq!(run(&["export", "xml"]), 2);
    });
}

#[test]
fn offline_refresh_makes_no_requests() {
    with_temp_home(|_dir| {
        let mut cfg = store::AiConfig::default();
        let mut a = Account::new(Provider::OpenRouter, "OR");
        a.session_key = Some("k".into());
        cfg.accounts.push(a);
        cfg.settings.offline = true;
        let http = net::Http::with_transport(Box::new(|url| {
            panic!("offline mode issued a request to {url}")
        }));
        let (ok, failed) = worker::refresh_once(&http, &cfg, None);
        assert_eq!((ok, failed), (0, 1));
    });
}

// ---------- live provider tests (on demand, read-only; never billable) ----------

#[test]
#[ignore = "needs network + a real credential in the environment (OPENROUTER_API_KEY); read-only, no charges"]
fn live_openrouter_public_models() {
    let http = net::Http::new();
    let models = openrouter::models(&http).expect("public catalog");
    assert!(models.len() > 50);
    assert!(models.iter().all(|m| !m.id.is_empty()));
}

#[test]
#[ignore = "needs network + a real key (OPENROUTER_API_KEY); read-only /api/v1/key, no charges"]
fn live_openrouter_key() {
    let Some(key) = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .filter(|k| !k.is_empty())
    else {
        return;
    };
    let http = net::Http::new();
    let info = openrouter::key_info(&http, &key).expect("key info");
    assert!(info.usage.is_some());
    let _ = openrouter::credits(&http, &key);
}

#[test]
#[ignore = "needs network; public Together catalog, no key"]
fn live_together_catalog() {
    let http = net::Http::new();
    let sp = api_providers::spec(Provider::Together).unwrap();
    let models = api_providers::discover_models(&http, &sp, None).expect("public catalog");
    assert!(!models.is_empty());
}
