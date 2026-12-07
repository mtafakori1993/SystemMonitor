//! Anthropic Claude Code integration + the Anthropic Admin usage report.
//!
//! Sources (all read-only, the CLI's own files, or the documented Admin API):
//! * `~/.claude.json` — login state and account email (displayed to the user only).
//! * `~/.claude/.credentials.json` — OAuth presence/expiry only; token material is never
//!   read beyond checking that the object exists.
//! * `~/.claude/settings.json` — `env` block: `ANTHROPIC_BASE_URL` (detects Z.AI GLM
//!   Coding Plan setups that point Claude Code at api.z.ai) and whether an auth token
//!   env var is set (presence only, never its value).
//! * `~/.claude/projects/**/*.jsonl` — the CLI's own session logs. Each assistant line
//!   carries that API call's `usage` (input/cache-creation/cache-read/output tokens),
//!   a timestamp, model and request id. Entries are de-duplicated by request id so a
//!   re-read or a resumed session can never double-count. Older versions logged a
//!   `costUSD` field, which is kept as a *reported* cost when present.
//!
//! The official Admin usage report (`GET /v1/organizations/usage_report/messages`,
//! documented in the Anthropic Admin API) is available as a separate manual account for
//! users with an Admin API key (sk-ant-admin…); it returns per-bucket per-model token
//! counts and `costUSD`.
use crate::ai::{AuthStatus, Usage, net, timeutil};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub fn claude_dir() -> PathBuf {
    crate::linux::home().join(".claude")
}

/// (auth status, email, organization) parsed from `~/.claude.json` content.
pub fn parse_claude_json(content: &str) -> (AuthStatus, String, String) {
    let Ok(v) = serde_json::from_str::<Value>(content) else {
        return (
            AuthStatus::Rejected("unreadable config".into()),
            String::new(),
            String::new(),
        );
    };
    if let Some(o) = v.get("oauthAccount").filter(|o| o.is_object()) {
        let email = o
            .get("emailAddress")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let org = o
            .get("organizationName")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        (AuthStatus::Detected, email, org)
    } else {
        (AuthStatus::Unauthenticated, String::new(), String::new())
    }
}

/// OAuth credential expiry (epoch ms or seconds) from `.credentials.json` content.
/// Only the expiry field is read; the token material is never extracted.
pub fn parse_credentials_expiry(content: &str) -> Option<u64> {
    let v: Value = serde_json::from_str(content).ok()?;
    let e = v.pointer("/claudeAiOauth/expiresAt")?;
    let n = e
        .as_u64()
        .or_else(|| e.as_str().and_then(|s| s.parse().ok()))?;
    Some(if n > 1_000_000_000_000 { n / 1000 } else { n })
}

/// Parse the `env` block of `settings.json`: (ANTHROPIC_BASE_URL, auth-token present).
pub fn parse_settings_env(content: &str) -> (Option<String>, bool) {
    let Ok(v) = serde_json::from_str::<Value>(content) else {
        return (None, false);
    };
    let env = v.get("env");
    let base = env
        .and_then(|e| e.get("ANTHROPIC_BASE_URL"))
        .and_then(Value::as_str)
        .map(String::from)
        .filter(|s| !s.is_empty());
    let has_token = env
        .map(|e| {
            e.as_object()
                .map(|o| {
                    o.keys().any(|k| {
                        k.eq_ignore_ascii_case("ANTHROPIC_AUTH_TOKEN")
                            || k.eq_ignore_ascii_case("ANTHROPIC_API_KEY")
                    })
                })
                .unwrap_or(false)
        })
        .unwrap_or(false);
    (base, has_token)
}

/// One parsed assistant event from a Claude Code session log.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageEvent {
    pub ts: u64,
    pub model: String,
    pub usage: Usage,
    pub request_id: String,
    /// Older Claude Code versions logged a reported cost (USD).
    pub cost_usd: Option<f64>,
}

/// Map an Anthropic `usage` object to canonical form. Anthropic reports the categories
/// separately (input excludes cache tokens), so the mapping is direct.
pub fn parse_usage(u: &Value) -> Usage {
    let g = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let output = g("output_tokens");
    Usage {
        input: g("input_tokens"),
        cached_read: g("cache_read_input_tokens"),
        cache_write: g("cache_creation_input_tokens"),
        output,
        reasoning: g("reasoning_output_tokens").min(output),
        requests: 1,
    }
}

/// Parse one jsonl line of a Claude Code session log into a usage event.
pub fn parse_assistant_line(line: &str) -> Option<UsageEvent> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("type").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let usage = v.pointer("/message/usage")?;
    let model = v
        .pointer("/message/model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let ts = v
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(timeutil::parse_iso)?;
    let rid = v
        .get("requestId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let cost = v.get("costUSD").and_then(Value::as_f64);
    Some(UsageEvent {
        ts,
        model,
        usage: parse_usage(usage),
        request_id: rid,
        cost_usd: cost,
    })
}

pub struct DayRow {
    pub model: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

/// Collect usage from all session logs under `~/.claude/projects` within `since_days`,
/// de-duplicated by request id, aggregated per (day, model).
pub fn collect_usage(dir: &Path, since_days: u64) -> BTreeMap<u64, Vec<DayRow>> {
    let cutoff = crate::linux::now_secs().saturating_sub(since_days * 86_400);
    let mut seen: BTreeSet<String> = BTreeSet::new();
    // (day, model) -> (usage, reported cost)
    let mut acc: BTreeMap<(u64, String), (Usage, Option<f64>)> = BTreeMap::new();
    let mut stack = vec![dir.join("projects")];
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
            if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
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
            for line in content.lines() {
                let Some(ev) = parse_assistant_line(line) else {
                    continue;
                };
                if ev.ts < cutoff {
                    continue;
                }
                let key = if ev.request_id.is_empty() {
                    format!("{}:{}", ev.ts, ev.usage.total())
                } else {
                    ev.request_id.clone()
                };
                if !seen.insert(key) {
                    continue; // same request seen again (resumed/duplicated file)
                }
                let e = acc
                    .entry((timeutil::day_index(ev.ts), ev.model.clone()))
                    .or_default();
                e.0.add(&ev.usage);
                if let Some(c) = ev.cost_usd {
                    e.1 = Some(e.1.unwrap_or(0.0) + c);
                }
            }
        }
    }
    let mut out: BTreeMap<u64, Vec<DayRow>> = BTreeMap::new();
    for ((day, model), (usage, cost)) in acc {
        out.entry(day).or_default().push(DayRow {
            model,
            usage,
            cost_usd: cost,
        });
    }
    out
}

// ---------- Anthropic Admin usage report (official API) ----------

pub const USAGE_REPORT_URL: &str =
    "https://api.anthropic.com/v1/organizations/usage_report/messages";

/// One day of official usage for one model, from the Admin API.
#[derive(Debug, Clone, PartialEq)]
pub struct ReportRow {
    pub day: u64,
    pub model: String,
    pub usage: Usage,
    pub cost_usd: Option<f64>,
}

/// Fetch the documented Admin usage report between `from` and `until` (unix seconds,
/// inclusive). Requires an Admin API key (sk-ant-admin…). Follows up to 6 pages.
pub fn usage_report(
    http: &net::Http,
    admin_key: &str,
    from: u64,
    until: u64,
) -> Result<Vec<ReportRow>, net::Error> {
    let headers: Vec<(&str, String)> = vec![
        ("x-api-key", admin_key.to_string()),
        ("anthropic-version", "2023-06-01".to_string()),
    ];
    let mut rows = vec![];
    let mut page_token: Option<String> = None;
    loop {
        let mut url = format!(
            "{USAGE_REPORT_URL}?from_uts={from}&until_uts={until}&bucket_width=1d&limit=31"
        );
        if let Some(p) = &page_token {
            // opaque pagination cursor, not a credential
            url.push_str(&format!("&page={}", p.replace(' ', "%20")));
        }
        let v = http.get_json(&url, &headers)?;
        if let Some(data) = v.get("data").and_then(Value::as_array) {
            for bucket in data {
                let day = bucket
                    .get("start_time")
                    .and_then(Value::as_str)
                    .and_then(timeutil::parse_iso)
                    .map(timeutil::day_index);
                let Some(day) = day else { continue };
                for r in bucket
                    .get("results")
                    .and_then(Value::as_array)
                    .unwrap_or(&vec![])
                {
                    let model = r.get("model").and_then(Value::as_str).unwrap_or_default();
                    if model.is_empty() {
                        continue;
                    }
                    let g = |k: &str| r.get(k).and_then(Value::as_u64).unwrap_or(0);
                    let output = g("output_tokens");
                    let usage = Usage {
                        input: g("input_tokens"),
                        cached_read: g("cache_read_input_tokens"),
                        cache_write: g("cache_creation_input_tokens"),
                        output,
                        reasoning: 0,
                        requests: g("request_count"),
                    };
                    let cost = r.get("costUSD").and_then(Value::as_f64);
                    rows.push(ReportRow {
                        day,
                        model: model.to_string(),
                        usage,
                        cost_usd: cost,
                    });
                }
            }
        }
        let has_more = v.get("has_more").and_then(Value::as_bool).unwrap_or(false);
        page_token = v.get("next_page").and_then(Value::as_str).map(String::from);
        if !has_more || page_token.is_none() || rows.len() > 2000 {
            break;
        }
    }
    Ok(rows)
}
