//! OpenCode provider adapter (opencode.ai).
//!
//! Verified Phase 1 data sources (OpenCode 1.19.x):
//! * SQLite store queried through OpenCode's supported CLI (`opencode db … --format json`):
//!   `session` (id, slug, title, directory, project, agent, model, token/cost totals, times),
//!   `message` (JSON data: role, agent, model, per-message tokens/cost, error name),
//!   `part` (JSON data: `type:"tool"` records with tool name and status).
//! * `opencode --version` for version detection; `~/.opencode/bin/opencode` for
//!   "installed but not in PATH".
//! * `opencode.jsonc` / `opencode.json` configuration (model, permission, MCP servers).
//! * `/proc` — live `opencode` processes.
//!
//! Only metadata is extracted: message/part bodies, tool inputs and outputs are never
//! read; `auth.json` (credentials) is only checked for existence, never opened.
//! Account-level rate limits are not exposed locally → reported as unsupported.
pub mod db;

use crate::ai_monitor::models::*;
use crate::ai_monitor::processes::{ProcTracker, RawProc};
use crate::ai_monitor::provider::{CollectEnv, Collected};
use crate::ai_monitor::util;
use std::collections::HashMap;
use std::path::PathBuf;

pub const NAME: &str = "OpenCode";
pub const DESCRIPTION: &str = "Open-source multi-provider coding agent (Terminal/TUI and server)";
pub const DOCS: &str = "https://opencode.ai/docs/";

/// Incremental per-provider state owned by the collector thread.
pub struct OpenCodeProvider {
    status: Option<ProviderStatus>,
    refresh: bool,
    tracker: ProcTracker,
    prev_pids: Vec<i32>,
    /// Session ids already turned into events (dedup across passes).
    seen_msgs: std::collections::HashSet<String>,
    /// id → exported `updated` (ms): re-export only changed sessions (v2 path).
    exported: std::collections::HashMap<String, u64>,
    /// id → last failed export (ms): cooldown before retrying.
    export_failed: std::collections::HashMap<String, u64>,
}

impl OpenCodeProvider {
    pub fn new() -> Self {
        Self {
            status: None,
            refresh: true,
            tracker: ProcTracker::default(),
            prev_pids: vec![],
            seen_msgs: Default::default(),
            exported: Default::default(),
            export_failed: Default::default(),
        }
    }
}

/// Binary discovery: PATH first, then the official install location.
pub fn find_exe() -> (Option<PathBuf>, Availability) {
    if let Some(c) = crate::ai_monitor::executable::first(
        "opencode",
        crate::ai_monitor::executable::configured(ProviderId::OpenCode).as_deref(),
    ) {
        return (
            Some(c.path),
            if c.in_path {
                Availability::Available
            } else {
                Availability::InstalledNotInPath
            },
        );
    }
    (None, Availability::NotInstalled)
}

/// Read OpenCode's config (JSONC or JSON) without ever touching auth.json.
pub fn read_config() -> (SecurityInfo, Vec<String>) {
    let mut diag = vec![];
    let candidates = [
        crate::linux::home().join(".config/opencode/opencode.json"),
        crate::linux::home().join(".config/opencode/opencode.jsonc"),
        crate::linux::home().join(".opencode/opencode.json"),
        crate::linux::home().join(".opencode/opencode.jsonc"),
    ];
    let mut sec = SecurityInfo {
        provider: Some(ProviderId::OpenCode),
        ..Default::default()
    };
    for c in &candidates {
        if let Ok(text) = std::fs::read_to_string(c) {
            sec.config_path = Some(c.display().to_string());
            let clean = util::strip_jsonc(&text);
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&clean) {
                if let Some(m) = v.get("model").and_then(|x| x.as_str()) {
                    sec.default_model = Some(m.to_string());
                }
                if let Some(p) = v.get("permission").and_then(|x| x.as_object()) {
                    let keys: Vec<&String> = p.keys().collect();
                    sec.raw.insert(
                        "permission".into(),
                        keys.iter()
                            .map(|s| s.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    );
                }
                if let Some(m) = v.get("mcp").and_then(|x| x.as_object()) {
                    sec.raw.insert(
                        "mcp_servers".into(),
                        m.keys().map(|s| s.as_str()).collect::<Vec<_>>().join(", "),
                    );
                }
            } else {
                diag.push(format!(
                    "{} did not parse as JSONC; skipping its settings",
                    c.display()
                ));
            }
            break;
        }
    }
    if sec.config_path.is_none() {
        diag.push("no opencode.json/opencode.jsonc found (provider defaults in use)".into());
    }
    (sec, diag)
}

fn capabilities_for(avail: &Availability) -> ProviderCapabilities {
    let ok = avail.usable();
    ProviderCapabilities {
        installation: Support::Available,
        version: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        auth_status: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        processes: Support::Available,
        sessions: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        events: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        token_usage: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        rate_limits: Support::Unsupported, // no local, provider-confirmed rate-limit source
        context_window: Support::Unsupported, // not exposed by the verified sources
        tool_calls: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        traces: Support::Unsupported, // no verified span-level source in Phase 1
        costs: if ok {
            Support::Available
        } else {
            Support::Unavailable
        }, // provider-measured session cost
        security_config: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        historical: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
    }
}

fn base_status(
    avail: Availability,
    exe: Option<PathBuf>,
    version: Option<String>,
) -> ProviderStatus {
    let auth_file = util::opencode_data_home().join("auth.json");
    let auth = if auth_file.exists() {
        Some("configured (auth file present)".to_string())
    } else {
        Some("not configured (no auth file)".to_string())
    };
    let (sec, diag) = read_config();
    let caps = capabilities_for(&avail);
    let mut st = ProviderStatus {
        id: ProviderId::OpenCode,
        name: NAME,
        description: DESCRIPTION,
        availability: avail,
        version,
        exe: exe.map(|p| p.display().to_string()),
        auth: auth.clone(),
        auth_support: Support::Available,
        capabilities: caps,
        security: sec,
        diagnostics: diag
            .into_iter()
            .map(|m| Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: crate::linux::now_secs(),
                ok: false,
                source: "config".into(),
                message: m,
            })
            .collect(),
        last_collection_secs: None,
        last_error: None,
        docs_url: DOCS,
    };
    if st.availability.usable() && st.auth.as_deref() == Some("not configured (no auth file)") {
        st.availability = Availability::NotAuthenticated;
        st.capabilities = capabilities_for(&st.availability);
    }
    st
}

/// Parse one `session` row (via `opencode db --format json`) into a normalized session.
pub fn parse_session_row(v: &serde_json::Value, now: u64) -> Option<AgentSession> {
    let id = db::str_of(v.get("id"))?;
    let model_json = db::str_of(v.get("model")).unwrap_or_default();
    let (model, upstream) = serde_json::from_str::<serde_json::Value>(&model_json)
        .ok()
        .map(|m| {
            (
                db::str_of(Some(&m["id"])),
                db::str_of(Some(&m["providerID"])),
            )
        })
        .unwrap_or((None, None));
    let created = db::u64_of(v.get("time_created")).map(|ms| ms / 1000);
    let updated = db::u64_of(v.get("time_updated")).map(|ms| ms / 1000);
    let archived = db::u64_of(v.get("time_archived")).map(|ms| ms / 1000);
    let title = db::str_of(v.get("title")).filter(|t| !t.is_empty());
    let slug = db::str_of(v.get("slug")).filter(|t| !t.is_empty());
    let state = if archived.is_some() {
        SessionState::Archived
    } else {
        // no provider-side "running" flag: recency inference, labelled as inferred
        match updated {
            Some(u) if now.saturating_sub(u) < 300 => SessionState::InferredActive,
            Some(_) => SessionState::InferredIdle,
            None => SessionState::Unknown,
        }
    };
    let state_confirmed = state == SessionState::Archived;
    let usage = TokenUsage {
        input: db::u64_of(v.get("tokens_input")),
        output: db::u64_of(v.get("tokens_output")),
        cached_input: db::u64_of(v.get("tokens_cache_read")),
        cache_write: db::u64_of(v.get("tokens_cache_write")),
        reasoning: db::u64_of(v.get("tokens_reasoning")),
        total: None,
    };
    let total = [usage.input, usage.output, usage.reasoning]
        .iter()
        .flatten()
        .sum::<u64>();
    let usage = TokenUsage {
        total: Some(total),
        ..usage
    };
    Some(AgentSession {
        provider: ProviderId::OpenCode,
        id,
        title: title.or(slug),
        cwd: db::str_of(v.get("directory")),
        project_id: db::str_of(v.get("project_id")),
        model,
        upstream_provider: upstream,
        agent: db::str_of(v.get("agent")),
        cli_version: db::str_of(v.get("version")),
        source: None,
        state,
        state_confirmed,
        started_secs: created,
        ended_secs: None,
        updated_secs: updated,
        usage,
        context_window: None,
        tool_calls: None,
        errors: 0,
        cost: db::f64_of(v.get("cost")),
        outcome: None,
    })
}

/// Normalize one row of `opencode session list --format json` (OpenCode v2.x).
pub fn parse_session_list_row(v: &serde_json::Value, now: u64) -> Option<AgentSession> {
    let id = db::str_of(v.get("id"))?;
    let created = db::u64_of(v.get("created")).map(|ms| ms / 1000);
    let updated = db::u64_of(v.get("updated")).map(|ms| ms / 1000);
    let state = match updated {
        Some(u) if now.saturating_sub(u) < 300 => SessionState::InferredActive,
        Some(_) => SessionState::InferredIdle,
        None => SessionState::Unknown,
    };
    Some(AgentSession {
        provider: ProviderId::OpenCode,
        id,
        title: db::str_of(v.get("title")).filter(|t| !t.is_empty()),
        cwd: db::str_of(v.get("directory")),
        project_id: db::str_of(v.get("projectId")),
        model: None,
        upstream_provider: None,
        agent: None,
        cli_version: None,
        source: None,
        state,
        state_confirmed: false,
        started_secs: created,
        ended_secs: None,
        updated_secs: updated,
        usage: TokenUsage::default(),
        context_window: None,
        tool_calls: None,
        errors: 0,
        cost: None,
        outcome: None,
    })
}

/// Map a provider-reported outcome string to a confirmed session state.
pub fn outcome_to_state(outcome: &str) -> Option<SessionState> {
    match outcome.to_ascii_lowercase().as_str() {
        "succeeded" | "success" | "complete" | "completed" => Some(SessionState::Completed),
        "failed" | "error" | "aborted" | "cancelled" | "canceled" => {
            Some(SessionState::Interrupted)
        }
        _ => None,
    }
}

/// Apply the metadata section of `opencode session export <id>` (v2.x) to a session.
pub fn apply_export_info(s: &mut AgentSession, info: &serde_json::Value) {
    if let Some(m) = db::str_of(Some(&info["model"]["id"])) {
        s.model = Some(m);
    }
    if let Some(p) = db::str_of(Some(&info["model"]["providerID"])) {
        s.upstream_provider = Some(p);
    }
    s.agent = db::str_of(Some(&info["agent"])).or_else(|| s.agent.clone());
    s.cost = db::f64_of(Some(&info["cost"])).or(s.cost);
    let t = &info["tokens"];
    s.usage = TokenUsage {
        input: db::u64_of(Some(&t["input"])).or(s.usage.input),
        output: db::u64_of(Some(&t["output"])).or(s.usage.output),
        cached_input: db::u64_of(Some(&t["cache"]["read"])).or(s.usage.cached_input),
        cache_write: db::u64_of(Some(&t["cache"]["write"])).or(s.usage.cache_write),
        reasoning: db::u64_of(Some(&t["reasoning"])).or(s.usage.reasoning),
        total: None,
    };
    let total = [s.usage.input, s.usage.output, s.usage.reasoning]
        .iter()
        .flatten()
        .sum::<u64>();
    s.usage.total = Some(total);
    s.started_secs = db::u64_of(Some(&info["time"]["created"]))
        .map(|ms| ms / 1000)
        .or(s.started_secs);
    s.updated_secs = db::u64_of(Some(&info["time"]["updated"]))
        .map(|ms| ms / 1000)
        .or(s.updated_secs);
    s.title = db::str_of(Some(&info["title"]))
        .filter(|t| !t.is_empty())
        .or_else(|| s.title.clone());
    s.cwd = db::str_of(Some(&info["location"]["directory"])).or_else(|| s.cwd.clone());
    if let Some(outcome) = db::str_of(Some(&info["outcome"])) {
        if let Some(st) = outcome_to_state(&outcome) {
            s.state = st;
            s.state_confirmed = true;
        }
        s.outcome = Some(outcome);
    }
}

/// Metadata-only events from one exported message (content is never read).
/// Returns (task_started, task_done_or_model, failure).
pub fn parse_export_message(
    v: &serde_json::Value,
) -> (
    Option<AgentEvent>,
    Option<AgentEvent>,
    Option<FailureRecord>,
) {
    let id = db::str_of(v.get("id")).unwrap_or_default();
    let created = db::u64_of(Some(&v["time"]["created"])).map(|ms| ms / 1000);
    let mtype = db::str_of(v.get("type")).unwrap_or_default();
    let finish = db::str_of(v.get("finish"));
    let agent = db::str_of(v.get("agent"));
    let mk = |kind: EventKind, sev: Severity, summary: String| AgentEvent {
        provider: ProviderId::OpenCode,
        id: format!("opencode:msg:{id}:{kind:?}"),
        session_id: None,
        turn_id: Some(id.clone()),
        ts_secs: created,
        kind,
        severity: sev,
        tool: None,
        summary,
    };
    match mtype.as_str() {
        "user" => (
            Some(mk(
                EventKind::TaskStarted,
                Severity::Info,
                "user turn started".into(),
            )),
            None,
            None,
        ),
        "assistant" => match finish.as_deref() {
            Some("error") => (
                None,
                Some(mk(
                    EventKind::Error,
                    Severity::Error,
                    "assistant turn ended with error (provider-reported)".into(),
                )),
                Some(FailureRecord {
                    provider: ProviderId::OpenCode,
                    id: format!("opencode:fail:{id}:error"),
                    session_id: None,
                    ts_secs: created,
                    category: FailureCategory::ProviderError,
                    class: FailureClass::AgentExecution,
                    suspected: false,
                    detail: "assistant turn ended with finish=error (content not stored)".into(),
                    count: 1,
                }),
            ),
            Some("tool-calls") => (
                None,
                Some(mk(
                    EventKind::ModelInvocation,
                    Severity::Info,
                    format!(
                        "model turn continued with tool calls{}",
                        agent.clone().map(|a| format!(" ({a})")).unwrap_or_default()
                    ),
                )),
                None,
            ),
            Some("stop") => (
                None,
                Some(mk(
                    EventKind::TaskCompleted,
                    Severity::Info,
                    format!(
                        "assistant turn completed{}",
                        agent.map(|a| format!(" ({a})")).unwrap_or_default()
                    ),
                )),
                None,
            ),
            _ => (None, None, None),
        },
        _ => (None, None, None),
    }
}

//__EXP4__

/// Turn one `message` row (JSON `data` column) into events + optional failure.
pub fn parse_message_row(
    v: &serde_json::Value,
) -> (
    Option<AgentEvent>,
    Option<AgentEvent>,
    Option<FailureRecord>,
) {
    let id = db::str_of(v.get("id")).unwrap_or_default();
    let session = db::str_of(v.get("session_id"));
    let data: serde_json::Value = db::str_of(v.get("data"))
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::Value::Null);
    let role = db::str_of(Some(&data["role"])).unwrap_or_default();
    let created = db::u64_of(Some(&data["time"]["created"]))
        .map(|ms| ms / 1000)
        .or_else(|| db::u64_of(v.get("time_created")).map(|ms| ms / 1000));
    let err_name = db::str_of(Some(&data["error"]["name"]));
    let agent = db::str_of(Some(&data["agent"]));
    let mut task = None;
    let mut done = None;
    let mut failure = None;
    let mk = |kind: EventKind, sev: Severity, summary: String| AgentEvent {
        provider: ProviderId::OpenCode,
        id: format!("opencode:msg:{id}:{kind:?}"),
        session_id: session.clone(),
        turn_id: Some(id.clone()),
        ts_secs: created,
        kind,
        severity: sev,
        tool: None,
        summary,
    };
    match role.as_str() {
        "user" => {
            task = Some(mk(
                EventKind::TaskStarted,
                Severity::Info,
                "user turn started".into(),
            ))
        }
        "assistant" => {
            if let Some(name) = &err_name {
                let interrupted = name.contains("Abort") || name.contains("Cancel");
                let kind = if interrupted {
                    EventKind::Interruption
                } else {
                    EventKind::Error
                };
                let sev = if interrupted {
                    Severity::Warning
                } else {
                    Severity::Error
                };
                done = Some(mk(
                    kind,
                    sev,
                    format!("assistant message ended with {name}"),
                ));
                failure = Some(FailureRecord {
                    provider: ProviderId::OpenCode,
                    id: format!(
                        "opencode:fail:{id}:{}",
                        if interrupted { "interrupted" } else { "error" }
                    ),
                    session_id: session,
                    ts_secs: created,
                    category: if interrupted {
                        FailureCategory::InterruptedSession
                    } else {
                        FailureCategory::ProviderError
                    },
                    class: FailureClass::AgentExecution,
                    suspected: false,
                    detail: format!(
                        "assistant message failed: {name} (message content not stored)"
                    ),
                    count: 1,
                });
            } else {
                done = Some(mk(
                    EventKind::TaskCompleted,
                    Severity::Info,
                    format!(
                        "assistant turn completed{}",
                        agent.map(|a| format!(" ({a})")).unwrap_or_default()
                    ),
                ));
            }
        }
        _ => {}
    }
    (task, done, failure)
}

impl crate::ai_monitor::provider::Provider for OpenCodeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenCode
    }
    fn name(&self) -> &'static str {
        NAME
    }
    fn description(&self) -> &'static str {
        DESCRIPTION
    }
    fn docs_url(&self) -> &'static str {
        DOCS
    }

    fn onboarding(&self) -> Onboarding {
        let npm = crate::linux::which("npm").is_some();
        let curl_sh = crate::linux::which("curl").is_some();
        let mut methods = vec![];
        if npm {
            methods.push(InstallMethod {
                label: "npm (official)",
                command: "npm install -g opencode-ai".into(),
                requires: &["npm"],
                notes: "Official npm package; installs the binary for your user account.",
            });
        }
        if curl_sh {
            methods.push(InstallMethod { label: "Official install script", command: "curl -fsSL https://opencode.ai/install | bash".into(), requires: &["curl", "bash"], notes: "Downloads the platform binary from opencode.ai. Review the script before confirming; it runs with your user's permissions only." });
        }
        if methods.is_empty() {
            methods.push(InstallMethod { label: "npm (install Node.js first)", command: "npm install -g opencode-ai".into(), requires: &["node", "npm"], notes: "Node.js/npm were not detected. Install Node.js (https://nodejs.org), then run this command." });
        }
        Onboarding {
            install_methods: methods,
            auth_command: Some("opencode auth login".into()),
            auth_note: "OpenCode's official provider authentication wizard. Multiple upstream model providers can be configured; credentials are stored by OpenCode itself and are never read by SystemMonitor.",
            config_paths: &["~/.config/opencode/opencode.json", "~/.opencode/opencode.json"],
            missing_message: "OpenCode is not installed on this system. Install OpenCode to enable agent monitoring, session tracking, and execution observability.".into(),
        }
    }

    fn request_refresh(&mut self) {
        self.refresh = true;
    }

    fn discover(&mut self) -> ProviderStatus {
        let (exe, mut avail) = find_exe();
        let version = if avail.usable() {
            let exe = exe.clone().unwrap_or_else(|| "opencode".into());
            match util::run_trim(
                &exe.to_string_lossy(),
                &["--version"],
                std::time::Duration::from_secs(20),
            ) {
                Ok(o) => Some(o),
                Err(e) => {
                    // permission problems and execution failures get explicit states
                    avail = Availability::from_exec_error(e);
                    None
                }
            }
        } else {
            None
        };
        let st = base_status(avail, exe, version);
        self.status = Some(st.clone());
        self.refresh = false;
        st
    }

    fn collect(&mut self, env: &CollectEnv) -> Collected {
        let mut collected = Collected::default();
        if self.refresh || self.status.is_none() {
            let st = self.discover();
            if !st.availability.usable() {
                collected.status = Some(st);
                return collected;
            }
        }
        let mut status = self.status.clone().unwrap_or_else(|| self.discover());
        if !status.availability.usable() {
            collected.status = Some(status);
            return collected;
        }
        let exe = status.exe.clone().unwrap_or_else(|| "opencode".into());
        // ---- interface negotiation ----
        // OpenCode 2.x removed the `db` subcommand but gained `session list --format
        // json` + `session export` + `stats --json`; 1.x exposes `db`. Try the v2
        // interface first and fall back to the v1 SQL interface when unavailable.
        // `session list` is project-scoped; HOME gives the broadest coverage.
        let home = crate::linux::home().to_string_lossy().into_owned();
        if let Ok(list) = util::run_trim_in(
            &home,
            &exe,
            &["session", "list", "--format", "json", "-n", "200"],
            std::time::Duration::from_secs(90),
        ) {
            if let Ok(serde_json::Value::Array(rows)) =
                serde_json::from_str::<serde_json::Value>(&list)
            {
                return self.collect_v2(env, &mut status, collected, &exe, &home, rows);
            }
        }
        self.collect_v1(env, &mut status, collected, &exe)
    }
}

impl OpenCodeProvider {
    /// OpenCode ≥2.x: `session list` + bounded `session export` per changed session,
    /// plus account-level aggregates from `stats --json --all`.
    fn collect_v2(
        &mut self,
        env: &CollectEnv,
        status: &mut ProviderStatus,
        mut collected: Collected,
        exe: &str,
        home: &str,
        rows: Vec<serde_json::Value>,
    ) -> Collected {
        let mut diag: Vec<Diagnostic> = vec![];
        let mut sessions: Vec<AgentSession> = rows
            .iter()
            .filter_map(|r| parse_session_list_row(r, env.now))
            .collect();
        // export metadata only for sessions NEW to us, a few per pass, so routine
        // collection stays fast; failed exports retry after a cooldown.
        let export_budget = if self.exported.is_empty() { 0 } else { 3 };
        let now_ms = env.now * 1000;
        let mut exports = 0usize;
        for s in sessions.iter_mut() {
            if exports >= export_budget {
                break;
            }
            let updated = s.updated_secs.map(|u| u * 1000).unwrap_or(0);
            if self.exported.contains_key(&s.id) {
                continue; // already exported; refreshed when its timestamp changes
            }
            if self
                .export_failed
                .get(&s.id)
                .map(|t| now_ms.saturating_sub(*t) < 10 * 60 * 1000)
                .unwrap_or(false)
            {
                continue; // recent failure: cooldown before retrying
            }
            let Ok(text) = util::run_trim(
                exe,
                &["session", "export", &s.id],
                std::time::Duration::from_secs(45),
            ) else {
                diag.push(Diagnostic {
                    provider: ProviderId::OpenCode,
                    ts_secs: env.now,
                    ok: false,
                    source: "session.export".into(),
                    message: format!(
                        "export failed or timed out for {} (retry after cooldown)",
                        s.id
                    ),
                });
                self.export_failed.insert(s.id.clone(), now_ms);
                continue;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
                diag.push(Diagnostic {
                    provider: ProviderId::OpenCode,
                    ts_secs: env.now,
                    ok: false,
                    source: "session.export".into(),
                    message: format!("export did not parse as JSON for {}", s.id),
                });
                continue;
            };
            apply_export_info(s, &v["info"]);
            for m in v
                .get("messages")
                .and_then(|m| m.as_array())
                .into_iter()
                .flatten()
            {
                let (mut task, mut done, mut failure) = parse_export_message(m);
                if let Some(ev) = task.as_mut() {
                    ev.session_id = Some(s.id.clone());
                }
                if let Some(ev) = done.as_mut() {
                    ev.session_id = Some(s.id.clone());
                }
                if let Some(f) = failure.as_mut() {
                    f.session_id = Some(s.id.clone());
                }
                if task.is_some() || done.is_some() || failure.is_some() {
                    collected.events.extend(task);
                    collected.events.extend(done);
                    collected.failures.extend(failure);
                }
            }
            s.errors = collected
                .failures
                .iter()
                .filter(|f| f.session_id.as_deref() == Some(s.id.as_str()))
                .map(|f| f.count)
                .sum();
            self.exported.insert(s.id.clone(), updated);
            self.export_failed.remove(&s.id);
            exports += 1;
        }
        if self.exported.len() > 400 {
            self.exported.clear();
        }
        if self.export_failed.len() > 400 {
            self.export_failed.clear();
        }
        diag.push(Diagnostic {
            provider: ProviderId::OpenCode,
            ts_secs: env.now,
            ok: true,
            source: "session.list".into(),
            message: format!(
                "v2 interface: {} session(s), {} exported",
                sessions.len(),
                exports
            ),
        });
        status.diagnostics.extend(diag.clone());
        if status.diagnostics.len() > 40 {
            status.diagnostics.drain(..status.diagnostics.len() - 40);
        }
        status.capabilities.tool_calls = Support::Unavailable; // v2 export carries no tool metadata
        status.capabilities.sessions = if sessions.is_empty() {
            Support::Unavailable
        } else {
            Support::Available
        };
        status.security = read_config().0;
        status.last_collection_secs = Some(env.now);
        let sessions = finish_v2(sessions, env, &mut collected);
        collected.sessions = sessions;
        collected.processes = self.scan_processes(env, &mut collected.events);
        let mut totals = totals_for_sessions(&collected.sessions);
        // account-level aggregates across all projects (`stats --json --all`):
        // measured tokens, provider-measured cost, tool reliability, model usage
        if let Ok(stats_text) = util::run_trim_in(
            home,
            exe,
            &["stats", "--json", "--all"],
            std::time::Duration::from_secs(120),
        ) {
            if let Ok(st) = serde_json::from_str::<serde_json::Value>(&stats_text) {
                let u = |v: &serde_json::Value| db::u64_of(Some(v));
                totals.sessions = u(&st["sessions"]).unwrap_or(totals.sessions);
                totals.usage = TokenUsage {
                    input: u(&st["tokens"]["input"]),
                    output: u(&st["tokens"]["output"]),
                    cached_input: u(&st["tokens"]["cache"]["read"]),
                    cache_write: u(&st["tokens"]["cache"]["write"]),
                    reasoning: u(&st["tokens"]["reasoning"]),
                    total: None,
                };
                totals.tool_calls = u(&st["tools"]["totals"]["calls"]).unwrap_or(totals.tool_calls);
                totals.errors = u(&st["tools"]["totals"]["failed"]).unwrap_or(totals.errors);
                totals.cost = db::f64_of(Some(&st["cost"]));
                totals.tool_stats = st["tools"]["usage"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|t| ToolStatAggregate {
                                name: db::str_of(t.get("name")).unwrap_or_default(),
                                calls: u(&t["calls"]).unwrap_or(0),
                                failed: u(&t["failed"]).unwrap_or(0),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                totals.model_usage = st["models"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .map(|m| ModelUsage {
                                model: db::str_of(Some(&m["model"]["id"])).unwrap_or_default(),
                                upstream: db::str_of(Some(&m["model"]["providerID"]))
                                    .unwrap_or_default(),
                                steps: u(&m["steps"]),
                                input: u(&m["tokens"]["input"]),
                                output: u(&m["tokens"]["output"]),
                                reasoning: u(&m["tokens"]["reasoning"]),
                                cache_read: u(&m["tokens"]["cache"]["read"]),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                diag.push(Diagnostic {
                    provider: ProviderId::OpenCode,
                    ts_secs: env.now,
                    ok: true,
                    source: "stats".into(),
                    message: format!(
                        "account aggregates: {} session(s), {} tool call(s)",
                        totals.sessions, totals.tool_calls
                    ),
                });
            }
        }
        collected.totals = Some(totals.clone());
        collected.usage_point = Some(UsagePoint {
            provider: ProviderId::OpenCode,
            ts_secs: env.now,
            usage: totals.usage,
            sessions: totals.sessions,
            rate_used_percent: None,
        });
        collected.status = Some(status.clone());
        collected
    }

    /// OpenCode 1.x: read-only SQL through the supported `opencode db` CLI.
    fn collect_v1(
        &mut self,
        env: &CollectEnv,
        status: &mut ProviderStatus,
        mut collected: Collected,
        exe: &str,
    ) -> Collected {
        let mut diag: Vec<Diagnostic> = vec![];

        // 1) sessions (newest first, bounded)
        let mut sessions = vec![];
        match db::query(
            &exe,
            "select id, project_id, slug, directory, title, version, agent, model, cost, tokens_input, tokens_output, tokens_reasoning, tokens_cache_read, tokens_cache_write, time_created, time_updated, time_archived from session order by time_updated desc limit 300",
        ) {
            Ok(rows) => {
                for r in &rows {
                    if let Some(s) = parse_session_row(r, env.now) {
                        sessions.push(s);
                    }
                }
            }
            Err(e) => diag.push(Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: env.now,
                ok: false,
                source: "db.session".into(),
                message: e,
            }),
        }

        // 2) recent messages → events + failures (deduped by message id)
        let mut events: Vec<AgentEvent> = vec![];
        let mut failures: Vec<FailureRecord> = vec![];
        match db::query(
            &exe,
            "select id, session_id, time_created, time_updated, data from message order by time_updated desc limit 500",
        ) {
            Ok(rows) => {
                let mut fresh = 0usize;
                for r in &rows {
                    let id = db::str_of(r.get("id")).unwrap_or_default();
                    if id.is_empty() || !self.seen_msgs.insert(id) {
                        continue;
                    }
                    let (task, done, failure) = parse_message_row(r);
                    fresh += usize::from(task.is_some() || done.is_some());
                    events.extend(task);
                    events.extend(done);
                    failures.extend(failure);
                }
                if self.seen_msgs.len() > 4000 {
                    let extra: Vec<String> = self.seen_msgs.iter().skip(2000).cloned().collect();
                    for id in extra {
                        self.seen_msgs.remove(&id);
                    }
                }
                if env.verbose {
                    diag.push(Diagnostic {
                        provider: ProviderId::OpenCode,
                        ts_secs: env.now,
                        ok: true,
                        source: "db.message".into(),
                        message: format!("{fresh} new message record(s) turned into events"),
                    });
                }
            }
            Err(e) => diag.push(Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: env.now,
                ok: false,
                source: "db.message".into(),
                message: e,
            }),
        }

        // 3) tool invocation counts + failures per session (metadata only)
        match db::query(
            &exe,
            "select session_id, count(*) n from part where json_extract(data,'$.type')='tool' group by session_id",
        ) {
            Ok(rows) => {
                let mut by_session: HashMap<String, u64> = rows
                    .iter()
                    .filter_map(|r| {
                        Some((
                            db::str_of(r.get("session_id"))?,
                            db::u64_of(r.get("n")).unwrap_or(0),
                        ))
                    })
                    .collect();
                for s in &mut sessions {
                    if let Some(n) = by_session.remove(&s.id) {
                        s.tool_calls = Some(n);
                    }
                }
            }
            Err(e) => diag.push(Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: env.now,
                ok: false,
                source: "db.part".into(),
                message: e,
            }),
        }
        match db::query(
            &exe,
            "select session_id, json_extract(data,'$.tool') tool, count(*) n from part where json_extract(data,'$.type')='tool' and json_extract(data,'$.state.status')='error' group by session_id, tool limit 100",
        ) {
            Ok(rows) => {
                for r in &rows {
                    let Some(sid) = db::str_of(r.get("session_id")) else {
                        continue;
                    };
                    let tool = db::str_of(r.get("tool")).unwrap_or_else(|| "unknown".into());
                    let n = db::u64_of(r.get("n")).unwrap_or(1);
                    failures.push(FailureRecord {
                        provider: ProviderId::OpenCode,
                        id: format!("opencode:toolfail:{sid}:{tool}"),
                        session_id: Some(sid),
                        ts_secs: None,
                        category: FailureCategory::ToolFailure,
                        class: FailureClass::AgentExecution,
                        suspected: false,
                        detail: format!(
                            "tool '{tool}' ended with error status ({n}×, output not stored)"
                        ),
                        count: n,
                    });
                }
            }
            Err(e) => diag.push(Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: env.now,
                ok: false,
                source: "db.part".into(),
                message: e,
            }),
        }
        for s in &mut sessions {
            s.errors = failures
                .iter()
                .filter(|f| f.session_id.as_deref() == Some(s.id.as_str()))
                .map(|f| f.count)
                .sum();
        }

        // 4) processes + 5) totals (shared helpers)
        let procs = self.scan_processes(env, &mut events);
        sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_secs.or(s.started_secs).unwrap_or(0)));
        let totals = totals_for_sessions(&sessions);
        let point = UsagePoint {
            provider: ProviderId::OpenCode,
            ts_secs: env.now,
            usage: totals.usage,
            sessions: totals.sessions,
            rate_used_percent: None,
        };

        status.diagnostics.extend(diag);
        if status.diagnostics.len() > 40 {
            status.diagnostics.drain(..status.diagnostics.len() - 40);
        }
        status.security = read_config().0;
        status.last_collection_secs = Some(env.now);
        if !db::db_path().exists() {
            status.diagnostics.push(Diagnostic {
                provider: ProviderId::OpenCode,
                ts_secs: env.now,
                ok: false,
                source: "db".into(),
                message: "no opencode.db found; run opencode once to create its store".into(),
            });
        }

        collected.sessions = sessions;
        collected.events = events;
        collected.failures = failures;
        collected.processes = procs;
        collected.totals = Some(totals);
        collected.usage_point = Some(point);
        collected.status = Some(status.clone());
        collected
    }
}

impl OpenCodeProvider {
    /// Shared process scan + exit tracking for both interface versions.
    fn scan_processes(
        &mut self,
        env: &CollectEnv,
        events: &mut Vec<AgentEvent>,
    ) -> Vec<AgentProcess> {
        let procs = self
            .tracker
            .sample(&env.scan, ProviderId::OpenCode, env.now, |p: &RawProc| {
                let is_oc = p.name == "opencode" || p.exe.contains("/opencode");
                if !is_oc {
                    return None;
                }
                Some(p.subcommand.clone())
            });
        let now_pids: Vec<i32> = procs.iter().filter(|p| p.direct).map(|p| p.pid).collect();
        for pid in &self.prev_pids {
            if !now_pids.contains(pid) {
                events.push(AgentEvent {
                    provider: ProviderId::OpenCode,
                    id: format!("opencode:proc-exit:{pid}:{}", env.now),
                    session_id: None,
                    turn_id: None,
                    ts_secs: Some(env.now),
                    kind: EventKind::ProcessExit,
                    severity: Severity::Info,
                    tool: None,
                    summary: format!("opencode process {pid} exited"),
                });
            }
        }
        self.prev_pids = now_pids;
        procs
    }
}

fn finish_v2(
    mut sessions: Vec<AgentSession>,
    _env: &CollectEnv,
    _collected: &mut Collected,
) -> Vec<AgentSession> {
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_secs.or(s.started_secs).unwrap_or(0)));
    sessions
}

/// Aggregate totals across sessions (sum of per-session provider counters — no
/// double counting); provider-measured cost is included as-is, never estimated.
fn totals_for_sessions(sessions: &[AgentSession]) -> UsageTotals {
    let usage = sessions
        .iter()
        .fold(TokenUsage::default(), |acc, s| acc.add(s.usage));
    let active = sessions
        .iter()
        .filter(|s| {
            matches!(
                s.state,
                SessionState::Running | SessionState::InferredActive
            )
        })
        .count();
    let cost_total = sessions
        .iter()
        .fold(0.0f64, |acc, s| acc + s.cost.unwrap_or(0.0));
    let any_cost_known = sessions.iter().any(|s| s.cost.is_some());
    UsageTotals {
        provider: ProviderId::OpenCode,
        sessions: sessions.len() as u64,
        active_sessions: active as u64,
        usage,
        tool_calls: sessions.iter().filter_map(|s| s.tool_calls).sum(),
        errors: sessions.iter().map(|s| s.errors).sum(),
        cost: any_cost_known.then_some(cost_total),
        tool_stats: vec![],
        model_usage: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_row_normalization() {
        let now = 1_797_500_000;
        let row = json!({
            "id": "ses_x", "project_id": "global", "slug": "eager-moon",
            "directory": "/home/u", "title": "New session - 2026-12-12", "version": "1.19.6",
            "agent": "build", "model": "{\"id\":\"gpt-6.3-astra\",\"providerID\":\"openai\"}",
            "cost": "0", "tokens_input": "69665", "tokens_output": 11016,
            "tokens_reasoning": 0, "tokens_cache_read": "359000", "tokens_cache_write": 0,
            "time_created": 1797498943308u64, "time_updated": 1797499340856u64, "time_archived": null
        });
        let s = parse_session_row(&row, now).unwrap();
        assert_eq!(s.id, "ses_x");
        assert_eq!(
            s.model.as_deref(),
            Some("gpt-6.3-astra"),
            "model parsed from JSON text column"
        );
        assert_eq!(
            s.upstream_provider.as_deref(),
            Some("openai"),
            "upstream vendor distinguished from agent provider"
        );
        assert_eq!(s.agent.as_deref(), Some("build"));
        assert_eq!(s.usage.input, Some(69665));
        assert_eq!(s.usage.total, Some(80681), "total = input+output+reasoning");
        assert_eq!(
            s.state,
            SessionState::InferredIdle,
            "updated long ago → inferred"
        );
        assert!(!s.state_confirmed);
        assert_eq!(s.cost, Some(0.0), "numeric string cost accepted");
        assert_eq!(s.started_secs, Some(1797498943));
    }

    #[test]
    fn archived_session_is_confirmed_state() {
        let row = json!({"id": "ses_a", "time_created": 1797498943308u64, "time_updated": 1797499340856u64, "time_archived": 1797500000000u64});
        let s = parse_session_row(&row, 1_797_500_000).unwrap();
        assert_eq!(s.state, SessionState::Archived);
        assert!(s.state_confirmed);
    }

    #[test]
    fn message_rows_become_task_events_and_failures() {
        let user = json!({"id": "msg_u", "session_id": "ses_x", "time_created": 1797498943284u64, "data": "{\"role\":\"user\",\"agent\":\"build\",\"time\":{\"created\":1797498943284}}"});
        let ok = json!({"id": "msg_a", "session_id": "ses_x", "data": "{\"role\":\"assistant\",\"agent\":\"build\",\"modelID\":\"m\",\"providerID\":\"openai\",\"cost\":0,\"tokens\":{\"input\":10,\"output\":5},\"time\":{\"created\":1797498943301,\"completed\":1797498990878}}"});
        let aborted = json!({"id": "msg_b", "session_id": "ses_x", "data": "{\"role\":\"assistant\",\"error\":{\"name\":\"MessageAbortedError\",\"data\":{\"message\":\"Aborted\"}}}"});
        let (t, d, f) = parse_message_row(&user);
        assert!(t.is_some() && d.is_none() && f.is_none());
        let (t2, d2, f2) = parse_message_row(&ok);
        assert!(t2.is_none() && d2.is_some() && f2.is_none());
        let (_, d3, f3) = parse_message_row(&aborted);
        let d3 = d3.unwrap();
        assert_eq!(d3.kind, EventKind::Interruption);
        let f3 = f3.unwrap();
        assert_eq!(f3.category, FailureCategory::InterruptedSession);
        assert!(!f3.suspected);
    }

    // Sanitized fixture from the observed v2 `session list --format json` schema.
    #[test]
    fn session_list_row_normalization() {
        let row = serde_json::json!({
            "id": "ses_x2", "title": "SigNoz observability lab setup",
            "updated": 1797662296821u64, "created": 1797660738807u64,
            "projectId": "d86807c8", "directory": "/home/u/projects/SystemMonitor"
        });
        let now = 1_797_662_400;
        let s = parse_session_list_row(&row, now).unwrap();
        assert_eq!(s.id, "ses_x2");
        assert_eq!(s.started_secs, Some(1797660738));
        assert_eq!(s.state, SessionState::InferredActive, "updated seconds ago");
        assert!(!s.state_confirmed, "list-level state is inferred");
        assert_eq!(s.usage.total, None, "list rows carry no token totals");
    }

    #[test]
    fn provider_reported_outcome_maps_to_confirmed_state() {
        assert_eq!(outcome_to_state("succeeded"), Some(SessionState::Completed));
        assert_eq!(outcome_to_state("aborted"), Some(SessionState::Interrupted));
        assert_eq!(
            outcome_to_state("something-new"),
            None,
            "unknown outcomes stay unknown"
        );

        let mut s = parse_session_list_row(
            &serde_json::json!({"id": "s", "updated": 1000, "created": 0}),
            100,
        )
        .unwrap();
        let info = serde_json::json!({
            "id": "s", "agent": "build",
            "model": {"id": "gpt-x", "providerID": "openai"},
            "cost": 0, "tokens": {"input": 83628, "output": 20894, "reasoning": 7676, "cache": {"read": 5119588, "write": 0}},
            "outcome": "succeeded",
            "time": {"created": 1000, "updated": 2000},
            "title": "T", "location": {"directory": "/d"}
        });
        apply_export_info(&mut s, &info);
        assert_eq!(s.state, SessionState::Completed);
        assert!(s.state_confirmed, "outcome comes from the provider itself");
        assert_eq!(s.upstream_provider.as_deref(), Some("openai"));
        assert_eq!(s.usage.input, Some(83628));
        assert_eq!(s.usage.total, Some(112198));
        assert_eq!(s.outcome.as_deref(), Some("succeeded"));
    }

    #[test]
    fn export_messages_become_metadata_events() {
        let user =
            serde_json::json!({"id": "m1", "time": {"created": 1797660738883u64}, "type": "user"});
        let ok = serde_json::json!({"id": "m2", "time": {"created": 10u64, "completed": 20u64}, "type": "assistant", "agent": "build", "finish": "stop"});
        let err = serde_json::json!({"id": "m3", "type": "assistant", "finish": "error"});
        let tools = serde_json::json!({"id": "m4", "type": "assistant", "finish": "tool-calls"});
        let (t, d, f) = parse_export_message(&user);
        assert!(t.is_some() && d.is_none() && f.is_none());
        let (_, d2, f2) = parse_export_message(&ok);
        assert_eq!(d2.unwrap().kind, EventKind::TaskCompleted);
        assert!(f2.is_none());
        let (_, d3, f3) = parse_export_message(&err);
        assert_eq!(d3.unwrap().kind, EventKind::Error);
        assert_eq!(f3.unwrap().category, FailureCategory::ProviderError);
        let (_, d4, _) = parse_export_message(&tools);
        assert_eq!(d4.unwrap().kind, EventKind::ModelInvocation);
    }

    #[test]
    fn exe_discovery_prefers_path_and_reports_fallback() {
        // shape only: the real PATH may or may not contain opencode on the test machine
        let (exe, avail) = find_exe();
        if exe.is_some() {
            assert!(avail.usable() || avail == Availability::InstalledNotInPath);
        } else {
            assert_eq!(avail, Availability::NotInstalled);
        }
    }
}
