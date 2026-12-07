//! OpenAI Codex CLI integration.
//!
//! Sources (all read-only, the CLI's own files):
//! * `~/.codex/auth.json` — authentication mode; when the CLI is logged in with ChatGPT,
//!   its `id_token` JWT claims carry the plan type and subscription dates. Claims are
//!   decoded locally and **only** the plan/dates are extracted; the token itself is never
//!   returned, printed, logged or stored.
//! * `~/.codex/config.toml` — the configured model (parsed minimally, never written).
//! * `~/.codex/sessions/**/rollout-*.jsonl` — the CLI's own session logs. Each
//!   `token_count` event carries the cumulative `total_token_usage` for the session
//!   (input incl. cached, output incl. reasoning) plus `rate_limits` with
//!   `used_percent`, `window_minutes` and `resets_at` for the primary (e.g. monthly)
//!   and secondary (e.g. weekly) windows — real provider-reported quota data relayed
//!   through the local log.
//!
//! A session's usage is attributed to the day it was last active; the final
//! `total_token_usage` of a file is used (not the sum of events), so re-parsing can
//! never double-count.
use crate::ai::{AuthStatus, LimitKind, Quota, Source, Subscription, Usage, Window, timeutil};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn codex_dir() -> PathBuf {
    crate::linux::home().join(".codex")
}

/// Decode the payload segment of a JWT (no signature verification — this is the user's
/// own local token, and only non-secret plan claims are read).
pub fn jwt_claims(token: &str) -> Option<Value> {
    let seg = token.split('.').nth(1)?;
    let bytes = b64url_decode(seg)?;
    serde_json::from_slice(&bytes).ok()
}

pub fn b64url_decode(s: &str) -> Option<Vec<u8>> {
    const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut out = vec![];
    for c in s.bytes() {
        if c == b'=' {
            break;
        }
        let v = ALPHA.iter().position(|a| *a == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Claims of interest from a Codex `id_token`: the "https://api.openai.com/auth" object.
pub fn chatgpt_auth_claims(claims: &Value) -> Option<&Value> {
    claims.get("https://api.openai.com/auth")
}

/// Authentication status + subscription parsed from auth.json content (string input
/// keeps this unit-testable). Never returns any token material.
pub fn parse_auth(auth_json: &str) -> (AuthStatus, Option<Subscription>) {
    let Ok(v) = serde_json::from_str::<Value>(auth_json) else {
        return (AuthStatus::Rejected("unreadable auth file".into()), None);
    };
    let has_tokens = v
        .get("tokens")
        .map(|t| {
            t.get("id_token")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let has_api_key = v
        .get("OPENAI_API_KEY")
        .map(|k| k.as_str().map(|s| !s.is_empty()).unwrap_or(false))
        .unwrap_or(false);
    if !has_tokens && !has_api_key {
        return (AuthStatus::Unauthenticated, None);
    }
    let mut sub = None;
    if let Some(claims) = v
        .get("tokens")
        .and_then(|t| t.get("id_token"))
        .and_then(Value::as_str)
        .and_then(jwt_claims)
    {
        if let Some(a) = chatgpt_auth_claims(&claims) {
            let plan = a
                .get("chatgpt_plan_type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let start = a
                .get("chatgpt_subscription_active_start")
                .and_then(Value::as_str)
                .and_then(timeutil::parse_iso);
            let until = a
                .get("chatgpt_subscription_active_until")
                .and_then(Value::as_str)
                .and_then(timeutil::parse_iso);
            if !plan.is_empty() || until.is_some() {
                sub = Some(Subscription {
                    plan,
                    expires_at: until,
                    active_since: start,
                    source: Source::Local,
                });
            }
        }
    }
    (AuthStatus::Detected, sub)
}

/// The configured model from config.toml content (`model = "x"` top-level key only).
pub fn parse_config_model(toml: &str) -> Option<String> {
    for line in toml.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("model ") {
            if let Some(v) = rest.trim_start().strip_prefix('=') {
                let v = v.trim().trim_matches(['"', '\'']);
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// One parsed session log: final cumulative usage, rate-limit windows and model.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct SessionUsage {
    pub usage: Usage,
    pub rate_limits: Vec<Quota>,
    pub model: String,
    pub last_activity: u64,
}

/// Parse one rollout file's content. `mtime` is used as the session's last-activity time
/// (token_count events carry no timestamps). Takes the **final** cumulative totals, so
/// duplicated or partial lines can never inflate the numbers.
pub fn parse_rollout(content: &str, mtime: u64, fallback_model: &str) -> Option<SessionUsage> {
    let mut totals: Option<Value> = None;
    let mut rate_limits: Option<Value> = None;
    let mut model = String::new();
    for line in content.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match v.get("type").and_then(Value::as_str) {
            Some("token_count") => {
                if let Some(t) = v
                    .get("info")
                    .filter(|t| t.get("total_token_usage").is_some())
                {
                    totals = Some(t.clone());
                }
                if let Some(r) = v.get("rate_limits").filter(|r| r.is_object()) {
                    rate_limits = Some(r.clone());
                }
            }
            Some("turn_context") => {
                if let Some(m) = v.pointer("/payload/model").and_then(Value::as_str) {
                    if !m.is_empty() {
                        model = m.to_string();
                    }
                }
            }
            _ => {}
        }
    }
    let info = totals?;
    let u = parse_total_usage(&info)?;
    if model.is_empty() {
        model = fallback_model.to_string();
    }
    let mut s = SessionUsage {
        usage: u,
        rate_limits: vec![],
        model,
        last_activity: mtime,
    };
    if let Some(r) = &rate_limits {
        s.rate_limits = parse_rate_limits(r);
    }
    Some(s)
}

/// Map Codex `total_token_usage` to the canonical Usage. Codex reports input including
/// cached reads, so the canonical fresh input is `input_tokens - cached_input_tokens`.
pub fn parse_total_usage(info: &Value) -> Option<Usage> {
    let g = |k: &str| {
        info.pointer(&format!("/total_token_usage/{k}"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    let input = g("input_tokens");
    let cached = g("cached_input_tokens").min(input);
    Some(Usage {
        input: input - cached,
        cached_read: cached,
        cache_write: g("cache_write_input_tokens"),
        output: g("output_tokens"),
        reasoning: g("reasoning_output_tokens").min(g("output_tokens")),
        requests: 1,
    })
}

/// Map `rate_limits` (primary/secondary/tertiary windows) to canonical quotas.
pub fn parse_rate_limits(v: &Value) -> Vec<Quota> {
    let mut out = vec![];
    for (key, name) in [
        ("primary", "primary window"),
        ("secondary", "secondary window"),
        ("tertiary", "tertiary window"),
    ] {
        let Some(w) = v.get(key).filter(|w| w.is_object()) else {
            continue;
        };
        let pct = w.get("used_percent").and_then(Value::as_f64);
        let mins = w.get("window_minutes").and_then(Value::as_u64);
        let resets = w
            .get("resets_at")
            .and_then(Value::as_f64)
            .map(|f| f as u64)
            .or_else(|| w.get("resets_at").and_then(Value::as_u64));
        if pct.is_none() && mins.is_none() {
            continue;
        }
        out.push(Quota {
            name: format!(
                "{} ({})",
                name,
                Window::Rolling(mins.unwrap_or(0) * 60).label()
            ),
            kind: LimitKind::PercentOnly,
            window: Window::Rolling(mins.unwrap_or(0) * 60),
            used_pct: pct,
            limit: None,
            remaining: None,
            resets_at: resets,
            source: Source::Local,
            model: String::new(),
        });
    }
    out
}

/// Collect usage from all rollout files under `dir` (`~/.codex/sessions`) whose last
/// activity is within `since_days`. Returns per-day, per-model aggregates.
pub fn collect_usage(
    dir: &Path,
    since_days: u64,
    fallback_model: &str,
) -> BTreeMap<u64, Vec<(String, Usage)>> {
    let cutoff = crate::linux::now_secs().saturating_sub(since_days * 86_400);
    let mut by_day_model: BTreeMap<u64, BTreeMap<String, Usage>> = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if !is_rollout(&p) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if mtime < cutoff {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&p) else {
                continue;
            };
            if let Some(s) = parse_rollout(&content, mtime, fallback_model) {
                let day = timeutil::day_index(s.last_activity);
                let u = by_day_model
                    .entry(day)
                    .or_default()
                    .entry(s.model.clone())
                    .or_default();
                u.add(&s.usage);
            }
        }
    }
    by_day_model
        .into_iter()
        .map(|(d, m)| (d, m.into_iter().collect()))
        .collect()
}

fn is_rollout(p: &Path) -> bool {
    p.extension().and_then(|x| x.to_str()) == Some("jsonl")
        && p.file_name()
            .map(|n| n.to_string_lossy().starts_with("rollout-"))
            .unwrap_or(false)
}

/// Latest rate-limit windows seen in any recent session (Codex relays them from the API),
/// plus the configured model. Returns empty when no recent session has limits.
pub fn latest_rate_limits(dir: &Path, fallback_model: &str) -> (Vec<Quota>, Option<String>) {
    let cutoff = crate::linux::now_secs().saturating_sub(14 * 86_400);
    let mut best: Option<(u64, Vec<Quota>)> = None;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if !is_rollout(&p) {
                continue;
            }
            let Ok(meta) = e.metadata() else { continue };
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            if mtime < cutoff {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&p) else {
                continue;
            };
            if let Some(s) = parse_rollout(&content, mtime, fallback_model) {
                if !s.rate_limits.is_empty()
                    && best
                        .as_ref()
                        .map(|(t, _)| s.last_activity > *t)
                        .unwrap_or(true)
                {
                    best = Some((s.last_activity, s.rate_limits));
                }
            }
        }
    }
    (
        best.map(|(_, q)| q).unwrap_or_default(),
        parse_config_model(&std::fs::read_to_string(dir.join("config.toml")).unwrap_or_default()),
    )
}
