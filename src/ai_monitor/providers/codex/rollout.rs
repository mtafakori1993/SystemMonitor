//! Parser for Codex rollout session files (`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`).
//!
//! Each line is a self-describing JSON record (`session_meta`, `turn_context`,
//! `event_msg`, `response_item`, `token_usage_record`, …). Only operational
//! metadata is extracted: ids, timestamps, tool names, token counters, rate-limit
//! and sandbox/approval configuration. Prompt text, message bodies, command input
//! and tool output are never read or stored (privacy model).
//!
//! The parser is pure text → structure so it can be tested with sanitized fixtures;
//! unknown record types are counted, never guessed.
use crate::ai_monitor::models::*;
use serde_json::Value;
use std::collections::HashMap;

/// One parsed rollout file == one Codex session/thread.
#[derive(Clone, Debug, Default)]
pub struct ParsedRollout {
    pub session: Option<AgentSession>,
    pub events: Vec<AgentEvent>,
    pub tools: Vec<ToolInvocation>,
    pub traces: Vec<ExecutionTrace>,
    pub rate_limit: Option<RateLimitSnapshot>,
    pub security: SecurityInfo,
    pub context_window: Option<u64>,
    pub failures: Vec<FailureRecord>,
    pub malformed: u64,
    pub unknown_types: u64,
    pub last_ts: Option<u64>,
}

/// RFC3339 UTC ("2026-12-07T08:35:45.613Z") → unix seconds. A non-UTC offset would
/// need real offset math and degrades to `None` rather than a wrong timestamp.
pub fn parse_rfc3339_utc(s: &str) -> Option<u64> {
    let (d, t) = s.split_once('T')?;
    if !(s.ends_with('Z') || s.ends_with('z')) {
        let tail = &s[s.len().saturating_sub(6)..];
        if tail.starts_with('+') || tail.starts_with('-') {
            return None;
        }
    }
    let mut dp = d.split('-');
    let (y, m, day) = (
        dp.next()?.parse::<i64>().ok()?,
        dp.next()?.parse::<i64>().ok()?,
        dp.next()?.parse::<i64>().ok()?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || !(1970..=9999).contains(&y) {
        return None;
    }
    let mut tp = t.split(':');
    let (h, mi) = (
        tp.next()?.parse::<u64>().ok()?,
        tp.next()?.parse::<u64>().ok()?,
    );
    let secpart = tp.next().unwrap_or("0");
    let sec: u64 = secpart
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()?;
    Some(days_from_civil(y, m, day) as u64 * 86400 + h * 3600 + mi * 60 + sec)
}

/// Days since 1970-01-01 from a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn u64_of(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_u64))
}
fn str_of(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(|s| s.to_string())
}

/// Per-turn accumulation used to build traces.
#[derive(Default)]
struct Turn {
    started: Option<u64>,
    ended: Option<u64>,
    tool_spans: Vec<(String, Option<u64>, Option<u64>, bool)>, // name, start, end, failed
}

/// Parse the full text of one rollout file.
pub fn parse(text: &str, fallback_id: &str, now: u64) -> ParsedRollout {
    let mut out = ParsedRollout {
        session: Some(AgentSession {
            provider: ProviderId::Codex,
            id: fallback_id.to_string(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut turns: HashMap<String, Turn> = HashMap::new();
    let mut pending_calls: HashMap<String, (String, Option<u64>)> = HashMap::new(); // call_id -> (tool, ts)
    let mut tool_counts: HashMap<String, u64> = HashMap::new();
    let mut tool_failed: HashMap<String, u64> = HashMap::new();
    for (ln, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            out.malformed += 1;
            continue;
        };
        let ordinal = u64_of(&v, &["ordinal"]).unwrap_or(ln as u64);
        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(parse_rfc3339_utc);
        if ts.is_some() {
            out.last_ts = ts;
        }
        let payload = v.get("payload").cloned().unwrap_or(Value::Null);
        match v.get("type").and_then(Value::as_str).unwrap_or_default() {
            "session_meta" => {
                let s = out.session.get_or_insert_with(|| AgentSession {
                    provider: ProviderId::Codex,
                    id: fallback_id.to_string(),
                    ..Default::default()
                });
                if let Some(id) = str_of(&payload, &["session_id", "id"]) {
                    s.id = id;
                }
                s.cwd = str_of(&payload, &["cwd"]).or_else(|| s.cwd.clone());
                s.cli_version =
                    str_of(&payload, &["cli_version"]).or_else(|| s.cli_version.clone());
                s.source = str_of(&payload, &["source", "originator"]).or_else(|| s.source.clone());
                s.started_secs = ts.or(s.started_secs);
                s.updated_secs = ts.or(s.updated_secs);
                let sid = s.id.clone();
                out.events.push(AgentEvent {
                    provider: ProviderId::Codex,
                    id: ev_id(&sid, ordinal, ln),
                    session_id: Some(sid.clone()),
                    turn_id: None,
                    ts_secs: ts,
                    kind: EventKind::SessionStarted,
                    severity: Severity::Info,
                    tool: None,
                    summary: "session started".into(),
                });
            }
            "turn_context" => {
                let s = out.session.get_or_insert_with(|| AgentSession {
                    provider: ProviderId::Codex,
                    id: fallback_id.to_string(),
                    ..Default::default()
                });
                if let Some(m) = str_of(&payload, &["model"]) {
                    s.model = Some(m);
                }
                apply_security(&mut out.security, &payload);
                if let Some(turn_id) = str_of(&payload, &["turn_id"]) {
                    turns.entry(turn_id).or_default();
                }
            }
            "event_msg" => handle_event_msg(&mut out, &payload, &mut turns, ordinal, ln, ts, now),
            "response_item" => handle_response_item(
                &mut out,
                &payload,
                &mut turns,
                &mut pending_calls,
                &mut tool_counts,
                &mut tool_failed,
                ordinal,
                ln,
                ts,
            ),
            "token_usage_record" => {
                if let Some(s) = out.session.as_mut() {
                    s.updated_secs = ts.or(s.updated_secs);
                }
            }
            "world_state" => {}
            _ => out.unknown_types += 1,
        }
    }
    finalize(&mut out, turns, tool_counts, tool_failed, now);
    out
}

fn ev_id(sid: &str, ordinal: u64, ln: usize) -> String {
    format!("codex:{sid}:{ordinal}:{ln}")
}

/// Sandbox / approval / network visibility from a `turn_context` payload.
fn apply_security(sec: &mut SecurityInfo, payload: &Value) {
    let approval = str_of(payload, &["approval_policy"]);
    let sandbox = payload
        .get("sandbox_policy")
        .and_then(|p| str_of(p, &["type"]));
    if approval.is_none() && sandbox.is_none() {
        return;
    }
    sec.provider = Some(ProviderId::Codex);
    sec.approval_policy = approval;
    sec.sandbox = sandbox;
    if let Some(fs) = payload
        .get("permission_profile")
        .and_then(|p| p.get("file_system"))
    {
        let kind = str_of(fs, &["type"]).unwrap_or_default();
        let entries = fs
            .get("entries")
            .and_then(Value::as_array)
            .map(|a| a.len())
            .unwrap_or(0);
        sec.fs_access = Some(format!(
            "{kind} ({entries} entr{})",
            if entries == 1 { "y" } else { "ies" }
        ));
    }
    sec.network_access = payload
        .get("permission_profile")
        .and_then(|p| p.get("network"))
        .and_then(Value::as_str)
        .map(|s| s.to_string());
}

#[allow(clippy::too_many_arguments)]
fn handle_event_msg(
    out: &mut ParsedRollout,
    payload: &Value,
    turns: &mut HashMap<String, Turn>,
    ordinal: u64,
    ln: usize,
    ts: Option<u64>,
    now: u64,
) {
    let kind = str_of(payload, &["type"]).unwrap_or_default();
    let sid = out
        .session
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_default();
    let turn = str_of(payload, &["turn_id"]);
    match kind.as_str() {
        "task_started" => {
            if let Some(t) = turn.as_ref().map(|t| turns.entry(t.clone()).or_default()) {
                t.started = u64_of(payload, &["started_at"]).or(ts);
            }
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::TaskStarted,
                severity: Severity::Info,
                tool: None,
                summary: "task started".into(),
            });
        }
        "task_complete" => {
            if let Some(t) = turn.as_ref().map(|t| turns.entry(t.clone()).or_default()) {
                t.ended = ts;
            }
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::TaskCompleted,
                severity: Severity::Info,
                tool: None,
                summary: "task completed".into(),
            });
        }
        "token_count" => {
            let info = payload.get("info");
            if let Some(t) = info.and_then(|i| i.get("total_token_usage"))
                && let Some(s) = out.session.as_mut()
            {
                s.usage = TokenUsage {
                    input: t.get("input_tokens").and_then(Value::as_u64),
                    output: t.get("output_tokens").and_then(Value::as_u64),
                    cached_input: t.get("cached_input_tokens").and_then(Value::as_u64),
                    cache_write: t.get("cache_write_input_tokens").and_then(Value::as_u64),
                    reasoning: t.get("reasoning_output_tokens").and_then(Value::as_u64),
                    total: t.get("total_tokens").and_then(Value::as_u64),
                };
            }
            if let Some(w) = info
                .and_then(|i| i.get("model_context_window"))
                .and_then(Value::as_u64)
            {
                out.context_window = Some(w);
            }
            if let Some(rl) = payload.get("rate_limits").and_then(|r| r.get("primary")) {
                out.rate_limit = Some(RateLimitSnapshot {
                    provider: ProviderId::Codex,
                    limit_id: payload
                        .get("rate_limits")
                        .and_then(|r| str_of(r, &["limit_id"])),
                    window_minutes: rl.get("window_minutes").and_then(Value::as_u64),
                    used_percent: rl.get("used_percent").and_then(Value::as_f64),
                    resets_at_secs: rl.get("resets_at").and_then(Value::as_u64),
                    captured_secs: ts.unwrap_or(now),
                });
            }
        }
        "stream_error" | "error" => {
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::Error,
                severity: Severity::Error,
                tool: None,
                summary: "provider stream error".into(),
            });
            if let Some(s) = out.session.as_mut() {
                s.errors += 1;
            }
        }
        "turn_aborted" | "task_cancelled" => {
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::Interruption,
                severity: Severity::Warning,
                tool: None,
                summary: "turn interrupted/cancelled".into(),
            });
        }
        // known but not evidence-bearing: item_completed bodies and settings echoes
        "item_completed" | "thread_settings_applied" => {}
        _ => out.unknown_types += 1,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_response_item(
    out: &mut ParsedRollout,
    payload: &Value,
    turns: &mut HashMap<String, Turn>,
    pending: &mut HashMap<String, (String, Option<u64>)>,
    tool_counts: &mut HashMap<String, u64>,
    tool_failed: &mut HashMap<String, u64>,
    ordinal: u64,
    ln: usize,
    ts: Option<u64>,
) {
    let kind = str_of(payload, &["type"]).unwrap_or_default();
    let sid = out
        .session
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_default();
    let turn = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|m| str_of(m, &["turn_id"]))
        .or_else(|| {
            payload
                .get("turn_id")
                .and_then(Value::as_str)
                .map(|s| s.to_string())
        });
    match kind.as_str() {
        "custom_tool_call" | "local_shell_call" | "function_call" => {
            let name = str_of(payload, &["name"]).unwrap_or_else(|| kind.clone());
            let call_id =
                str_of(payload, &["call_id", "id"]).unwrap_or_else(|| format!("{sid}-{ordinal}"));
            let status = str_of(payload, &["status"]);
            let failed = matches!(status.as_deref(), Some("failed") | Some("error"));
            *tool_counts.entry(name.clone()).or_default() += 1;
            if failed {
                *tool_failed.entry(name.clone()).or_default() += 1;
            }
            pending.insert(call_id, (name.clone(), ts));
            if let Some(t) = turn.as_ref().map(|t| turns.entry(t.clone()).or_default()) {
                t.tool_spans.push((name.clone(), ts, None, failed));
            }
            out.tools.push(ToolInvocation {
                provider: ProviderId::Codex,
                id: format!("codex:{sid}:{ordinal}"),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                name: name.clone(),
                ts_secs: ts,
                duration_ms: None,
                status: status.clone(),
                failed,
            });
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::ToolInvocation,
                severity: if failed {
                    Severity::Warning
                } else {
                    Severity::Info
                },
                tool: Some(name),
                summary: "tool invoked".into(),
            });
        }
        "custom_tool_call_output" | "function_call_output" => {
            if let Some(cid) = str_of(payload, &["call_id", "id"])
                && let Some((name, started)) = pending.get(&cid)
            {
                let dur = started.and_then(|s| ts.map(|t| t.saturating_sub(s) * 1000));
                if let Some(t) = out.tools.iter_mut().rev().find(|t| {
                    t.session_id.as_deref() == Some(sid.as_str())
                        && &t.name == name
                        && t.duration_ms.is_none()
                }) {
                    t.duration_ms = dur;
                }
                if let (Some(st), Some(en)) = (started, ts) {
                    // outputs may not carry a turn id; close the newest matching open span
                    let span = match turn.as_ref().map(|t| turns.entry(t.clone()).or_default()) {
                        Some(t) => t
                            .tool_spans
                            .iter_mut()
                            .rev()
                            .find(|(n, _, e, _)| n == name && e.is_none()),
                        None => turns
                            .values_mut()
                            .flat_map(|t| t.tool_spans.iter_mut())
                            .find(|(n, _, e, _)| n == name && e.is_none()),
                    };
                    if let Some(span) = span {
                        span.2 = Some(en.max(*st));
                    }
                }
            }
            out.events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: ev_id(&sid, ordinal, ln),
                session_id: Some(sid.clone()),
                turn_id: turn.clone(),
                ts_secs: ts,
                kind: EventKind::ToolResult,
                severity: Severity::Info,
                tool: None,
                summary: "tool result".into(),
            });
        }
        "message" => {
            // message bodies are intentionally not read (privacy model); recency only
            if let Some(s) = out.session.as_mut() {
                s.updated_secs = ts.or(s.updated_secs);
            }
        }
        _ => out.unknown_types += 1,
    }
}

/// Turn-level traces, session end-state, failure and retry-loop heuristics.
fn finalize(
    out: &mut ParsedRollout,
    turns: HashMap<String, Turn>,
    tool_counts: HashMap<String, u64>,
    tool_failed: HashMap<String, u64>,
    now: u64,
) {
    let sid = out
        .session
        .as_ref()
        .map(|s| s.id.clone())
        .unwrap_or_default();
    for (turn_id, t) in turns {
        if t.started.is_none() && t.tool_spans.is_empty() {
            continue;
        }
        let mut spans: Vec<TraceSpan> = t
            .tool_spans
            .iter()
            .map(|(n, s, e, f)| TraceSpan {
                kind: "tool".into(),
                name: n.clone(),
                started_secs: *s,
                ended_secs: *e,
                failed: *f,
            })
            .collect();
        if t.started.is_some() {
            spans.insert(
                0,
                TraceSpan {
                    kind: "task".into(),
                    name: "turn".into(),
                    started_secs: t.started,
                    ended_secs: t.ended,
                    failed: t.ended.is_none()
                        && t.started
                            .map(|s| now.saturating_sub(s) > 3600)
                            .unwrap_or(false),
                },
            );
        }
        out.traces.push(ExecutionTrace {
            provider: ProviderId::Codex,
            id: format!("codex:turn:{turn_id}"),
            session_id: Some(sid.clone()),
            started_secs: t.started,
            ended_secs: t.ended,
            spans,
        });
    }
    out.traces.sort_by_key(|t| t.started_secs.unwrap_or(0));
    let total: u64 = tool_counts.values().sum();
    if total > 0
        && let Some(s) = out.session.as_mut()
    {
        s.tool_calls = Some(total);
    }
    for (name, count) in &tool_failed {
        if *count == 0 {
            continue;
        }
        out.failures.push(FailureRecord {
            provider: ProviderId::Codex,
            id: format!("codex:{sid}:toolfail:{name}"),
            session_id: Some(sid.clone()),
            ts_secs: out.last_ts,
            category: FailureCategory::ToolFailure,
            class: FailureClass::AgentExecution,
            suspected: false,
            detail: format!("tool '{name}' reported failed status ({count}×)"),
            count: *count,
        });
    }
    // suspected retry loop: same tool ≥5× with ≥3 failures in one session (heuristic, labelled)
    for (name, count) in &tool_counts {
        let failed = tool_failed.get(name).copied().unwrap_or(0);
        if *count >= 5 && failed >= 3 {
            out.failures.push(FailureRecord {
                provider: ProviderId::Codex,
                id: format!("codex:{sid}:retryloop:{name}"),
                session_id: Some(sid.clone()),
                ts_secs: out.last_ts,
                category: FailureCategory::SuspectedRetryLoop,
                class: FailureClass::SuspectedBehavioral,
                suspected: true,
                detail: format!(
                    "suspected retry loop: tool '{name}' invoked {count}× ({failed} failed)"
                ),
                count: *count,
            });
        }
    }
    if let Some(s) = out.session.as_mut() {
        let completed = out
            .events
            .iter()
            .any(|e| e.kind == EventKind::TaskCompleted);
        let interrupted = out.events.iter().any(|e| e.kind == EventKind::Interruption);
        let started = out.events.iter().any(|e| e.kind == EventKind::TaskStarted);
        if interrupted {
            s.state = SessionState::Interrupted;
            s.state_confirmed = true;
            out.failures.push(FailureRecord {
                provider: ProviderId::Codex,
                id: format!("codex:{sid}:interrupted"),
                session_id: Some(sid.clone()),
                ts_secs: s.updated_secs,
                category: FailureCategory::InterruptedSession,
                class: FailureClass::AgentExecution,
                suspected: false,
                detail: "session contains an interruption record".into(),
                count: 1,
            });
        } else if completed {
            s.state = SessionState::Completed;
            s.state_confirmed = true;
            if let Some(ended) = out
                .events
                .iter()
                .filter(|e| e.kind == EventKind::TaskCompleted)
                .filter_map(|e| e.ts_secs)
                .max()
            {
                s.ended_secs = Some(ended);
            }
        } else if started {
            s.state = SessionState::Interrupted;
            s.state_confirmed = true;
        } else if s.ended_secs.is_none() {
            // recency-based inference, clearly labelled as inferred in the UI/CLI
            s.state = match s.updated_secs {
                Some(u) if now.saturating_sub(u) < 300 => SessionState::InferredActive,
                Some(_) => SessionState::InferredIdle,
                None => SessionState::Unknown,
            };
            s.state_confirmed = false;
        }
        if let Some(rl) = &out.rate_limit
            && rl.used_percent.unwrap_or(0.0) >= 100.0
        {
            out.failures.push(FailureRecord {
                provider: ProviderId::Codex,
                id: format!("codex:{sid}:ratelimit"),
                session_id: Some(sid.clone()),
                ts_secs: s.updated_secs,
                category: FailureCategory::RateLimit,
                class: FailureClass::AgentExecution,
                suspected: false,
                detail: "usage allowance exhausted (provider-reported 100%)".into(),
                count: 1,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Sanitized fixture: mirrors the observed rollout schema, no real content.
    const FIXTURE: &str = concat!(
        r#"{"timestamp":"2026-12-07T08:35:40.000Z","ordinal":0,"type":"session_meta","payload":{"session_id":"sess-1","id":"sess-1","cwd":"/home/u/proj","originator":"codex_exec","cli_version":"0.179.0","source":"exec","model_provider":"openai"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:41.000Z","ordinal":1,"type":"turn_context","payload":{"turn_id":"turn-1","cwd":"/home/u/proj","approval_policy":"never","permission_profile":{"file_system":{"type":"restricted","entries":[{"path":{"type":"special","value":{"kind":"root"}},"access":"read"}]},"network":"restricted"},"model":"gpt-x","sandbox_policy":{"type":"read-only"}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:42.000Z","ordinal":2,"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1","started_at":1796632539}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:45.000Z","ordinal":3,"type":"response_item","payload":{"type":"custom_tool_call","id":"ctc_1","status":"completed","call_id":"call_1","name":"exec","internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:48.000Z","ordinal":4,"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"call_1","status":"completed"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:50.000Z","ordinal":5,"type":"token_usage_record","payload":{"session_id":"sess-1","turn_id":"turn-1","usage":{"input_tokens":100,"cached_input_tokens":50,"cache_write_input_tokens":0,"output_tokens":10,"reasoning_output_tokens":0,"total_tokens":110}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:51.000Z","ordinal":6,"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":1200,"cached_input_tokens":1100,"cache_write_input_tokens":0,"output_tokens":340,"reasoning_output_tokens":4,"total_tokens":1540},"last_usage_includes_reasoning":true,"model_context_window":258400},"rate_limits":{"limit_id":"codex","primary":{"used_percent":73.0,"window_minutes":43200,"resets_at":1798800849},"secondary":null}}}"#,
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:52.000Z","ordinal":7,"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1","last_agent_message":"REDACTED"}}"#,
        "\n",
        "{ this line is broken",
        "\n",
        r#"{"timestamp":"2026-12-07T08:35:53.000Z","ordinal":8,"type":"mystery_record","payload":{}}"#,
        "\n",
        // a sensitive prompt line that must NOT surface anywhere in the parsed output
        r#"{"timestamp":"2026-12-07T08:35:54.000Z","ordinal":9,"type":"event_msg","payload":{"type":"item_completed","thread_id":"sess-1","item":{"type":"UserMessage","id":"i1","content":[{"type":"text","text":"SECRET-PROMPT-CONTENT"}]}}}"#,
        "\n",
    );

    #[test]
    fn parses_session_events_usage_and_tools() {
        let p = parse(FIXTURE, "fallback", 1_800_000_000);
        let s = p.session.as_ref().unwrap();
        assert_eq!(s.id, "sess-1");
        assert_eq!(s.cwd.as_deref(), Some("/home/u/proj"));
        assert_eq!(s.cli_version.as_deref(), Some("0.179.0"));
        assert_eq!(s.source.as_deref(), Some("exec"));
        assert_eq!(s.model.as_deref(), Some("gpt-x"));
        assert_eq!(s.state, SessionState::Completed);
        assert!(s.state_confirmed);
        assert_eq!(
            s.usage.total,
            Some(1540),
            "cumulative usage from token_count"
        );
        assert_eq!(s.usage.input, Some(1200));
        assert_eq!(s.usage.reasoning, Some(4));
        assert_eq!(s.tool_calls, Some(1));
        assert_eq!(p.context_window, Some(258400));
        assert_eq!(p.tools.len(), 1);
        assert_eq!(p.tools[0].name, "exec");
        assert_eq!(
            p.tools[0].duration_ms,
            Some(3000),
            "call→output pair yields duration"
        );
        assert_eq!(p.malformed, 1, "the broken line is counted, not fatal");
        assert_eq!(p.unknown_types, 1, "unknown record types are counted");
        assert_eq!(p.rate_limit.as_ref().unwrap().used_percent, Some(73.0));
        assert_eq!(p.rate_limit.as_ref().unwrap().window_minutes, Some(43200));
        assert_eq!(
            p.rate_limit.as_ref().unwrap().resets_at_secs,
            Some(1798800849)
        );
        let started = p.session.unwrap().started_secs.unwrap();
        assert_eq!(Some(started), parse_rfc3339_utc("2026-12-07T08:35:40.000Z"));
    }

    #[test]
    fn no_sensitive_content_leaks_into_evidence() {
        let p = parse(FIXTURE, "fallback", 0);
        let all = format!("{p:?}");
        assert!(
            !all.contains("SECRET-PROMPT-CONTENT"),
            "prompt content must never enter evidence"
        );
        assert!(
            !all.contains("REDACTED"),
            "task_complete payloads are not stored"
        );
    }

    #[test]
    fn security_info_extracted() {
        let p = parse(FIXTURE, "fb", 0);
        assert_eq!(p.security.provider, Some(ProviderId::Codex));
        assert_eq!(p.security.approval_policy.as_deref(), Some("never"));
        assert_eq!(p.security.sandbox.as_deref(), Some("read-only"));
        assert_eq!(p.security.network_access.as_deref(), Some("restricted"));
        assert!(
            p.security
                .fs_access
                .as_deref()
                .unwrap()
                .starts_with("restricted")
        );
    }

    #[test]
    fn traces_grouped_per_turn() {
        let p = parse(FIXTURE, "fb", 0);
        assert_eq!(p.traces.len(), 1);
        let t = &p.traces[0];
        assert_eq!(t.id, "codex:turn:turn-1");
        assert_eq!(t.spans.len(), 2, "task span + tool span");
        assert_eq!(t.spans[0].kind, "task");
        assert_eq!(t.spans[1].name, "exec");
        assert!(t.spans[1].ended_secs.is_some());
        assert!(!t.spans[1].failed);
    }

    #[test]
    fn failed_tools_and_retry_heuristic() {
        let mut lines = vec![];
        for i in 0..6u64 {
            lines.push(format!(r#"{{"timestamp":"2026-12-07T09:00:0{i}.000Z","ordinal":{i},"type":"response_item","payload":{{"type":"custom_tool_call","id":"c{i}","status":"failed","call_id":"k{i}","name":"deploy_tool","internal_chat_message_metadata_passthrough":{{"turn_id":"t"}}}}}}"#));
        }
        let p = parse(&lines.join("\n"), "sess-x", 0);
        assert!(
            p.failures
                .iter()
                .any(|f| f.category == FailureCategory::ToolFailure && !f.suspected)
        );
        let rl = p
            .failures
            .iter()
            .find(|f| f.category == FailureCategory::SuspectedRetryLoop)
            .unwrap();
        assert!(rl.suspected, "heuristic detections are labelled suspected");
        assert_eq!(rl.class, FailureClass::SuspectedBehavioral);
        assert_eq!(
            p.session.as_ref().unwrap().errors,
            0,
            "failed tool status is not a stream error"
        );
    }

    #[test]
    fn interrupted_without_completion() {
        let text = concat!(
            r#"{"timestamp":"2026-12-07T08:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s2"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-07T08:00:05.000Z","ordinal":1,"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"t1"}}"#,
            "\n",
        );
        let p = parse(text, "s2", 0);
        assert_eq!(p.session.as_ref().unwrap().state, SessionState::Interrupted);
        assert!(
            p.failures
                .iter()
                .any(|f| f.category == FailureCategory::InterruptedSession)
        );
    }

    #[test]
    fn inferred_state_is_not_confirmed() {
        let text = r#"{"timestamp":"2026-12-07T08:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s3"}}"#;
        let now = parse_rfc3339_utc("2026-12-07T08:01:00.000Z").unwrap();
        let p = parse(text, "s3", now);
        let s = p.session.as_ref().unwrap();
        assert_eq!(
            s.state,
            SessionState::InferredActive,
            "recent activity inferred"
        );
        assert!(
            !s.state_confirmed,
            "inference is never presented as confirmed"
        );
    }

    #[test]
    fn rate_limit_exhaustion_is_a_failure() {
        let text = concat!(
            r#"{"timestamp":"2026-12-07T08:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s4"}}"#,
            "\n",
            r#"{"timestamp":"2026-12-07T08:00:01.000Z","ordinal":1,"type":"event_msg","payload":{"type":"token_count","info":{},"rate_limits":{"limit_id":"codex","primary":{"used_percent":100.0,"window_minutes":43200,"resets_at":1900000000}}}}"#,
            "\n",
        );
        let p = parse(text, "s4", 0);
        assert!(
            p.failures
                .iter()
                .any(|f| f.category == FailureCategory::RateLimit && !f.suspected)
        );
    }

    #[test]
    fn rfc3339_parsing() {
        assert_eq!(parse_rfc3339_utc("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_rfc3339_utc("2026-12-07T08:35:45.613Z"),
            Some(1796632545)
        );
        assert_eq!(parse_rfc3339_utc("2024-02-29T23:59:59Z"), Some(1709251199));
        assert_eq!(
            parse_rfc3339_utc("2026-13-07T08:00:00Z"),
            None,
            "invalid month rejected"
        );
        assert_eq!(parse_rfc3339_utc("garbage"), None);
        assert_eq!(
            parse_rfc3339_utc("2026-12-07T08:00:00+02:00"),
            None,
            "non-UTC offsets are not guessed"
        );
    }

    #[test]
    fn empty_and_garbage_files_degrade_cleanly() {
        let p = parse("", "empty", 0);
        assert_eq!(p.session.as_ref().unwrap().id, "empty");
        assert_eq!(p.session.as_ref().unwrap().state, SessionState::Unknown);
        let p = parse("not json at all\n]\n{", "bad", 0);
        assert_eq!(p.malformed, 3);
        assert_eq!(p.events.len(), 0);
    }
}
