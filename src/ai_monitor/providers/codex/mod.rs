//! Codex provider adapter (OpenAI Codex CLI).
//!
//! Verified Phase 1 data sources (Codex CLI 0.179.x):
//! * `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl` — structured session
//!   records (session_meta, turn_context, event_msg, response_item, token records).
//! * `~/.codex/session_index.jsonl` — session id → display name / updated time.
//! * `~/.codex/config.toml` — default model and trusted-project boundaries.
//! * `codex --version`, `codex login status` (status text only — no secrets are read).
//! * `/proc` — live `codex` processes (tui / app-server / daemon roles).
//!
//! `auth.json`, `history.jsonl` (raw prompts) and every other credential-bearing
//! file are never opened.
pub mod rollout;

use crate::ai_monitor::models::*;
use crate::ai_monitor::processes::{ProcTracker, RawProc};
use crate::ai_monitor::provider::{CollectEnv, Collected};
use crate::ai_monitor::util;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const NAME: &str = "OpenAI Codex";
pub const DESCRIPTION: &str = "OpenAI's coding agent CLI (terminal-first, ChatGPT or API account)";
pub const DOCS: &str = "https://developers.openai.com/codex/";

/// Incremental per-provider state owned by the collector thread.
pub struct CodexProvider {
    status: Option<ProviderStatus>,
    refresh: bool,
    offsets: HashMap<PathBuf, u64>,
    index: HashMap<String, (String, Option<u64>)>, // session id -> (name, updated)
    tracker: ProcTracker,
    prev_pids: Vec<i32>,
}

impl CodexProvider {
    pub fn new() -> Self {
        Self {
            status: None,
            refresh: true,
            offsets: HashMap::new(),
            index: HashMap::new(),
            tracker: ProcTracker::default(),
            prev_pids: vec![],
        }
    }
}

/// codex --version prints "codex-cli 0.179.0".
pub fn parse_version(out: &str) -> Option<String> {
    out.split_whitespace()
        .last()
        .filter(|s| s.chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|s| s.to_string())
}

/// Classify `codex login status` output without ever touching credential files.
pub fn login_state(out: &str) -> Option<String> {
    let l = out.trim().to_ascii_lowercase();
    if l.contains("logged in") {
        Some(out.trim().lines().next().unwrap_or("Logged in").to_string())
    } else if l.contains("not logged in") || l.contains("logged out") {
        Some("Not logged in".into())
    } else {
        None
    }
}

/// Installation state from PATH lookup + well-known fallback locations. An auth or
/// config problem is never reported as a missing installation (Section 22.1).
pub fn install_state(exe: Option<PathBuf>, home_markers: &[PathBuf]) -> Availability {
    if exe.is_some() {
        return Availability::Available;
    }
    for m in home_markers {
        if m.is_file() {
            return Availability::InstalledNotInPath;
        }
    }
    Availability::NotInstalled
}

/// Parse `session_index.jsonl` (id, thread_name, updated_at) into a lookup map.
pub fn parse_session_index(text: &str) -> HashMap<String, (String, Option<u64>)> {
    let mut m = HashMap::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let Some(id) = v.get("id").and_then(|x| x.as_str()) else {
            continue;
        };
        let name = v
            .get("thread_name")
            .and_then(|x| x.as_str())
            .unwrap_or_default()
            .to_string();
        let upd = v
            .get("updated_at")
            .and_then(|x| x.as_str())
            .and_then(rollout::parse_rfc3339_utc);
        m.insert(id.to_string(), (name, upd));
    }
    m
}

/// All rollout files under the sessions root, newest first.
pub fn session_files(root: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    walk_files(root, 0, &mut out);
    out.sort_by_key(|p| std::cmp::Reverse(file_mtime(p)));
    out
}

fn walk_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > 3 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk_files(&p, depth + 1, out);
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
            .unwrap_or(false)
        {
            out.push(p);
        }
    }
}

fn file_mtime(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Session id from a rollout file name (…-<uuid>.jsonl).
pub fn session_id_from_name(p: &Path) -> Option<String> {
    let stem = p.file_stem()?.to_str()?;
    let parts: Vec<&str> = stem.rsplit('-').take(5).collect();
    if parts.len() == 5 && parts.iter().all(|s| !s.is_empty()) {
        Some(parts.iter().rev().copied().collect::<Vec<_>>().join("-"))
    } else {
        None
    }
}

fn code_dir() -> PathBuf {
    util::codex_home()
}

fn read_config() -> (SecurityInfo, Vec<String>) {
    let path = code_dir().join("config.toml");
    let mut sec = SecurityInfo {
        provider: Some(ProviderId::Codex),
        config_path: Some(path.display().to_string()),
        ..Default::default()
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return (
            sec,
            vec!["config.toml not readable (defaults in use)".into()],
        );
    };
    sec.default_model = util::toml_get(&text, "model");
    sec.approval_policy = util::toml_get(&text, "approval_policy");
    sec.sandbox = util::toml_get(&text, "sandbox_mode");
    sec.trusted_workspaces = util::toml_sections_with(&text, "projects", "trust_level", "trusted");
    (sec, vec![])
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
        rate_limits: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        context_window: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        tool_calls: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        traces: if ok {
            Support::Available
        } else {
            Support::Unavailable
        },
        costs: Support::Unsupported, // no verified price source; subscription usage is not API billing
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
    id_avail: Availability,
    version: Option<String>,
    exe: Option<PathBuf>,
    auth: Option<String>,
    auth_support: Support,
) -> ProviderStatus {
    let (sec, diag) = read_config();
    let caps = capabilities_for(&id_avail);
    let mut st = ProviderStatus {
        id: ProviderId::Codex,
        name: NAME,
        description: DESCRIPTION,
        availability: id_avail.clone(),
        version,
        exe: exe.map(|p| p.display().to_string()),
        auth: auth.clone(),
        auth_support,
        capabilities: caps,
        security: sec,
        diagnostics: diag
            .into_iter()
            .map(|m| Diagnostic {
                provider: ProviderId::Codex,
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
    if positive_not_logged_in(&st) {
        // downgrade only on positive evidence; an unknown auth state must not hide data
        st.availability = Availability::NotAuthenticated;
        st.capabilities = capabilities_for(&st.availability);
    }
    st
}

/// True only when the provider itself reports "not logged in" (never inferred from a
/// failed status command — Section 22.1: auth problems are not installation problems).
fn positive_not_logged_in(st: &ProviderStatus) -> bool {
    matches!(st.auth.as_deref(), Some(a) if a.eq_ignore_ascii_case("Not logged in"))
        && st.availability.usable()
}

fn discovery_exe() -> (Option<PathBuf>, Vec<PathBuf>, bool) {
    let candidate = crate::ai_monitor::executable::first(
        "codex",
        crate::ai_monitor::executable::configured(ProviderId::Codex).as_deref(),
    );
    let mut markers = vec![
        crate::linux::home().join(".npm-global/bin/codex"),
        crate::linux::home().join(".local/bin/codex"),
        crate::linux::home().join(".opencode/bin/codex"),
        PathBuf::from("/usr/local/lib/node_modules/@openai/codex"),
    ];
    if let Some(c) = candidate {
        if c.in_path {
            markers.clear();
        }
        return (Some(c.path), markers, c.in_path);
    }
    (None, markers, false)
}

impl crate::ai_monitor::provider::Provider for CodexProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Codex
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
        let brew = crate::linux::which("brew").is_some();
        let mut methods = vec![];
        if npm {
            methods.push(InstallMethod { label: "npm (official)", command: "npm install -g @openai/codex".into(), requires: &["npm"], notes: "Installs the npm package globally for your user account; sudo is not required when npm's global prefix is user-writable." });
        }
        if brew {
            methods.push(InstallMethod {
                label: "Homebrew",
                command: "brew install codex".into(),
                requires: &["brew"],
                notes: "Community-maintained formula.",
            });
        }
        if methods.is_empty() {
            methods.push(InstallMethod { label: "npm (install Node.js first)", command: "npm install -g @openai/codex".into(), requires: &["node", "npm"], notes: "Node.js/npm were not detected. Install Node.js (https://nodejs.org) or your distribution's nodejs package, then run this command." });
        }
        Onboarding {
            install_methods: methods,
            auth_command: Some("codex login".into()),
            auth_note: "Opens Codex's official sign-in flow in the terminal. SystemMonitor never sees or stores your credentials.",
            config_paths: &["~/.codex/config.toml"],
            missing_message: "OpenAI Codex is not installed on this system. Install Codex to enable AI monitoring, session tracking, usage analytics, and execution observability.".into(),
        }
    }

    fn request_refresh(&mut self) {
        self.refresh = true;
    }

    fn discover(&mut self) -> ProviderStatus {
        let (exe, markers, in_path) = discovery_exe();
        // PATH membership comes from the resolver (symlink-aware); a canonicalized
        // path must never be compared against `which()` output directly.
        let avail = if exe.is_some() {
            if in_path {
                Availability::Available
            } else {
                Availability::InstalledNotInPath
            }
        } else {
            install_state(None, &markers)
        };
        if !avail.usable() {
            let st = base_status(avail, None, exe, None, Support::Unavailable);
            self.status = Some(st.clone());
            return st;
        }
        let exe = exe.unwrap_or_else(|| PathBuf::from("codex"));
        // A failed probe is classified explicitly: permission problems are never
        // reported as a missing installation (Section 22.1 / 4).
        let version = match util::run_trim(
            &exe.to_string_lossy(),
            &["--version"],
            std::time::Duration::from_secs(10),
        ) {
            Ok(o) => parse_version(&o),
            Err(e) => {
                let st = base_status(
                    Availability::from_exec_error(e),
                    None,
                    Some(exe),
                    None,
                    Support::Unavailable,
                );
                self.status = Some(st.clone());
                self.refresh = false;
                return st;
            }
        };
        let auth = util::run_trim_combined(
            &exe.to_string_lossy(),
            &["login", "status"],
            std::time::Duration::from_secs(10),
        )
        .ok()
        .and_then(|o| login_state(&o));
        let st = base_status(avail, version, Some(exe), auth, Support::Available);
        self.status = Some(st.clone());
        self.refresh = false;
        st
    }

    fn collect(&mut self, env: &CollectEnv) -> Collected {
        let mut out = Collected::default();
        // discovery on first pass or on request; after that the cached status is reused
        if self.refresh || self.status.is_none() {
            let st = self.discover();
            if !st.availability.usable() {
                out.status = Some(st);
                return out;
            }
        }
        let mut status = self.status.clone().unwrap_or_else(|| self.discover());
        let collected = Collected {
            status: Some(status.clone()),
            ..Default::default()
        };
        if !status.availability.usable() {
            return collected;
        }

        // session index (display names) — cheap, small
        match std::fs::read_to_string(code_dir().join("session_index.jsonl")) {
            Ok(t) => self.index = parse_session_index(&t),
            Err(_) => self.index.clear(),
        }

        // incremental rollout ingestion, newest files first, bounded by retention
        let cutoff = env.now.saturating_sub(env.retention_days as u64 * 86400);
        let files = session_files(&code_dir().join("sessions"));
        let mut handled = 0usize;
        let mut sessions: Vec<AgentSession> = vec![];
        let mut events: Vec<AgentEvent> = vec![];
        let mut tools: Vec<ToolInvocation> = vec![];
        let mut traces: Vec<ExecutionTrace> = vec![];
        let mut failures: Vec<FailureRecord> = vec![];
        let mut rate_limit: Option<RateLimitSnapshot> = None;
        let mut context_window: Option<u64> = None;
        let mut security = status.security.clone();
        let mut malformed = 0u64;
        for f in files.iter().take(300) {
            if file_mtime(f) < cutoff {
                break; // sorted newest-first: everything below is out of retention
            }
            let len = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
            let offset = self.offsets.get(f).copied().unwrap_or(0);
            if len == 0 {
                continue;
            }
            // rotation/truncation: restart from the beginning
            let start = if offset > len { 0 } else { offset };
            let Some(text) = read_from(f, start) else {
                status.diagnostics.push(Diagnostic {
                    provider: ProviderId::Codex,
                    ts_secs: env.now,
                    ok: false,
                    source: "sessions".into(),
                    message: format!("unreadable rollout {}", f.display()),
                });
                continue;
            };
            let fallback = session_id_from_name(f).unwrap_or_else(|| {
                f.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default()
            });
            let parsed = rollout::parse(&text, &fallback, env.now);
            malformed += parsed.malformed;
            if let Some(mut s) = parsed.session {
                if let Some((name, upd)) = self.index.get(&s.id) {
                    if !name.is_empty() {
                        s.title = Some(name.clone());
                    }
                    s.updated_secs = s.updated_secs.max(*upd).or(s.updated_secs);
                }
                sessions.push(s);
            }
            events.extend(parsed.events.iter().cloned());
            tools.extend(parsed.tools.iter().cloned());
            traces.extend(parsed.traces.iter().cloned());
            failures.extend(parsed.failures.iter().cloned());
            let newer = rate_limit
                .as_ref()
                .map(|cur| {
                    parsed
                        .rate_limit
                        .as_ref()
                        .map(|r| r.captured_secs > cur.captured_secs)
                        .unwrap_or(false)
                })
                .unwrap_or(parsed.rate_limit.is_some());
            if newer {
                rate_limit = parsed.rate_limit.clone();
            }
            if parsed.context_window.is_some() {
                context_window = parsed.context_window;
            }
            if parsed.security.provider.is_some() {
                security = parsed.security.clone();
            }
            let new_offset = start + text.len() as u64;
            self.offsets.insert(f.clone(), new_offset);
            handled += 1;
        }
        if env.verbose || malformed > 0 {
            status.diagnostics.push(Diagnostic {
                provider: ProviderId::Codex,
                ts_secs: env.now,
                ok: true,
                source: "sessions".into(),
                message: format!(
                    "{handled} rollout file(s) ingested, {malformed} malformed line(s), {} tracked",
                    self.offsets.len()
                ),
            });
        }
        if status.diagnostics.len() > 40 {
            status.diagnostics.drain(..status.diagnostics.len() - 40);
        }
        status.security = security;
        status.last_collection_secs = Some(env.now);
        finish_collect(
            self,
            env,
            &mut status,
            collected,
            sessions,
            events,
            tools,
            traces,
            failures,
            rate_limit,
            context_window,
        )
    }
}

/// Shared tail of a collection pass: processes, exit tracking, totals, usage point.
#[allow(clippy::too_many_arguments)]
fn finish_collect(
    me: &mut CodexProvider,
    env: &CollectEnv,
    status: &mut ProviderStatus,
    mut collected: Collected,
    mut sessions: Vec<AgentSession>,
    mut events: Vec<AgentEvent>,
    tools: Vec<ToolInvocation>,
    traces: Vec<ExecutionTrace>,
    mut failures: Vec<FailureRecord>,
    rate_limit: Option<RateLimitSnapshot>,
    context_window: Option<u64>,
) -> Collected {
    // live processes
    let procs = me
        .tracker
        .sample(&env.scan, ProviderId::Codex, env.now, |p: &RawProc| {
            let is_codex =
                p.name == "codex" || p.exe.contains("/codex") || p.exe.ends_with("/codex");
            if !is_codex {
                return None;
            }
            Some(p.subcommand.clone())
        });
    // exit tracking for previously seen direct processes (exit status is not exposed)
    let now_pids: Vec<i32> = procs.iter().filter(|p| p.direct).map(|p| p.pid).collect();
    for pid in &me.prev_pids {
        if !now_pids.contains(pid) {
            events.push(AgentEvent {
                provider: ProviderId::Codex,
                id: format!("codex:proc-exit:{pid}:{}", env.now),
                session_id: None,
                turn_id: None,
                ts_secs: Some(env.now),
                kind: EventKind::ProcessExit,
                severity: Severity::Info,
                tool: None,
                summary: format!("codex process {pid} exited"),
            });
            failures.push(FailureRecord { provider: ProviderId::Codex, id: format!("codex:proc-exit:{pid}:{}", env.now), session_id: None, ts_secs: Some(env.now), category: FailureCategory::ProcessExit, class: FailureClass::Infrastructure, suspected: false, detail: format!("codex process {pid} is no longer running (the provider does not expose its exit status)"), count: 1 });
        }
    }
    me.prev_pids = now_pids;

    // context window is model-level; attach to the newest session for display
    if let (Some(w), Some(s)) = (context_window, sessions.first_mut()) {
        s.context_window = Some(w);
    }
    sessions.sort_by_key(|s| std::cmp::Reverse(s.updated_secs.or(s.started_secs).unwrap_or(0)));

    // aggregate totals (sum of per-session cumulative counters — no double counting)
    let totals_usage = sessions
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
    let tool_total: u64 = sessions.iter().filter_map(|s| s.tool_calls).sum();
    let errors_total: u64 = sessions.iter().map(|s| s.errors).sum();
    let totals = UsageTotals {
        provider: ProviderId::Codex,
        sessions: sessions.len() as u64,
        active_sessions: active as u64,
        usage: totals_usage,
        tool_calls: tool_total,
        errors: errors_total,
        cost: None,
        tool_stats: vec![],
        model_usage: vec![],
    };
    let point = UsagePoint {
        provider: ProviderId::Codex,
        ts_secs: env.now,
        usage: totals_usage,
        sessions: sessions.len() as u64,
        rate_used_percent: rate_limit.as_ref().and_then(|r| r.used_percent),
    };

    collected.sessions = sessions;
    collected.events = events;
    collected.tool_calls = tools;
    collected.traces = traces;
    collected.failures = failures;
    collected.rate_limits = rate_limit.into_iter().collect();
    collected.processes = procs;
    collected.totals = Some(totals);
    collected.usage_point = Some(point);
    collected.status = Some(status.clone());
    collected
}

/// Read a file from a byte offset (incremental ingestion); None when unreadable.
fn read_from(path: &Path, offset: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(path).ok()?;
    if offset > 0 {
        f.seek(SeekFrom::Start(offset)).ok()?;
    }
    let mut buf = Vec::new();
    f.read_to_end(&mut buf).ok()?;
    // drop a torn trailing line: the next pass re-reads it from the saved offset
    let mut end = buf.len();
    if end > 0 && buf[end - 1] != b'\n' {
        if let Some(pos) = buf.iter().rposition(|b| *b == b'\n') {
            end = pos + 1;
        } else {
            end = 0;
        }
    }
    String::from_utf8(buf[..end].to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_and_login_parsing() {
        assert_eq!(parse_version("codex-cli 0.179.0"), Some("0.179.0".into()));
        assert_eq!(
            parse_version("codex-cli 1.2.3-beta"),
            Some("1.2.3-beta".into())
        );
        assert_eq!(parse_version("no version here"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(
            login_state("Logged in using ChatGPT"),
            Some("Logged in using ChatGPT".into())
        );
        assert_eq!(login_state("Not logged in"), Some("Not logged in".into()));
        assert_eq!(login_state(""), None);
    }

    #[test]
    fn install_states_distinguish_missing_vs_not_in_path() {
        assert_eq!(
            install_state(Some(PathBuf::from("/usr/bin/codex")), &[]),
            Availability::Available
        );
        let dir = std::env::temp_dir().join(format!("sysmon-codex-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("codex");
        std::fs::write(&marker, b"").unwrap();
        assert_eq!(
            install_state(None, &[marker.clone()]),
            Availability::InstalledNotInPath
        );
        let absent = dir.join("nope");
        assert_eq!(install_state(None, &[absent]), Availability::NotInstalled);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn session_index_parsing() {
        let m = parse_session_index(concat!(
            r#"{"id":"a1","thread_name":"Respond to greeting","updated_at":"2026-11-29T09:01:03.400196305Z"}"#,
            "\n",
            r#"{"id":"a2","thread_name":"Refactor","updated_at":"2026-12-05T05:30:46.908532614Z"}"#,
            "\n",
            "not json\n",
            r#"{"id":"a3"}"#,
            "\n",
        ));
        assert_eq!(m.len(), 3);
        assert_eq!(m["a1"].0, "Respond to greeting");
        assert!(m["a1"].1.is_some());
        assert_eq!(m["a3"].0, "", "missing name stays empty");
    }

    #[test]
    fn session_id_from_rollout_name() {
        let p = Path::new("rollout-2026-11-29T15-17-09-01a22721-62d6-7cb1-8258-602d430151dd.jsonl");
        assert_eq!(
            session_id_from_name(p),
            Some("01a22721-62d6-7cb1-8258-602d430151dd".into())
        );
        assert_eq!(session_id_from_name(Path::new("rollout-bad.jsonl")), None);
    }

    #[test]
    fn incremental_reads_resume_from_offset_and_drop_torn_lines() {
        let dir = std::env::temp_dir().join(format!("sysmon-codex-incr-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("rollout-test.jsonl");
        let l1 = r#"{"timestamp":"2026-12-07T08:00:00.000Z","ordinal":0,"type":"session_meta","payload":{"session_id":"s"}}"#;
        std::fs::write(&f, format!("{l1}\n")).unwrap();
        let t = read_from(&f, 0).unwrap();
        assert!(t.contains("session_meta"));
        let off = t.len() as u64;
        // appended record without trailing newline (as a live writer would leave it)
        let l2 = r#"{"timestamp":"2026-12-07T08:00:01.000Z","ordinal":1,"type":"event_msg","payload":{"type":"task_started","turn_id":"t"}}"#;
        std::fs::write(&f, format!("{l1}\n{l2}")).unwrap();
        let t2 = read_from(&f, off).unwrap();
        assert_eq!(t2, "", "torn trailing line is deferred to the next pass");
        std::fs::write(&f, format!("{l1}\n{l2}\n")).unwrap();
        let t3 = read_from(&f, off).unwrap();
        assert!(t3.contains("task_started"));
        // truncation is detected by the caller via len < offset (offset resets in collect)
        assert!(std::fs::remove_dir_all(dir).is_ok());
    }
}
