//! `SystemMonitor --cli ai …`: provider-independent AI Monitor commands.
//!
//! Shares the exact collector and normalized model with the GUI. All commands work
//! headless (no GUI feature, no display) and support `--json` for scripts, plus
//! `--provider codex|opencode` filtering. One-shot commands do not write history;
//! use the GUI for continuous evidence collection.
use crate::ai_monitor::collector::{AiConfig, collect_once};
use crate::ai_monitor::models::*;
use crate::linux::{fmt_ts, human_bytes};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub const USAGE: &str = "\
AI Monitor (agent operations observability)

  SystemMonitor --cli ai [command] [options]

Commands:
  status                 providers, agents, sessions, tokens, rate limits (default)
  providers              detected providers with availability and capabilities
  agents                 live agent processes (pid, role, cpu, memory)
  sessions               recent sessions with state and usage
  usage                  token totals, breakdowns and rate-limit windows
  resources              per-provider process resource usage
  events                 normalized execution events (filter: --kind <name>)
  traces                 execution traces (per-turn spans, Codex)
  failures               observed failures (tool/provider/interrupted/suspected)
  diagnostics            provider diagnostics and data-source health
  watch                  repeat `status` every --interval seconds (default 30)
  install-guidance       headless installation instructions for a provider
  export [PATH]          export local history as JSON (default under the app dir)
  delete-history         delete all locally stored AI Monitor history (explicit)

Options:
  --provider <name>      codex | opencode (default: all enabled)
  --json                 machine-readable output
  --limit <n>            row cap for list commands (default 20)
  --kind <name>          event filter for `events` (e.g. tool_invocation, error)
  --interval <secs>      watch refresh interval
";

pub fn run(rest: &[String]) -> i32 {
    let cmd = rest.first().map(String::as_str).unwrap_or("status");
    let args: &[String] = if rest.is_empty() { &[] } else { &rest[1..] };
    let want_provider = opt_str(args, "--provider");
    let provider = want_provider.as_deref().and_then(ProviderId::parse);
    if want_provider.is_some() && provider.is_none() {
        eprintln!(
            "unknown provider '{}' (use codex or opencode)",
            want_provider.unwrap_or_default()
        );
        return 2;
    }
    let json = args.iter().any(|a| a == "--json");
    let limit: usize = opt_str(args, "--limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(20)
        .clamp(1, 1000);
    let kind = opt_str(args, "--kind").and_then(|k| EventKind::parse(&k));
    let cfg = Arc::new(cli_config(provider));
    match cmd {
        "status" => status(&cfg, provider, json),
        "providers" => providers(&cfg, json),
        "agents" => agents(&cfg, provider, json),
        "sessions" => sessions(&cfg, provider, limit, json),
        "usage" => usage(&cfg, provider, json),
        "resources" => resources(&cfg, provider, json),
        "events" => events(&cfg, provider, kind, limit, json),
        "traces" => traces(&cfg, provider, limit, json),
        "failures" => failures(&cfg, provider, limit, json),
        "diagnostics" => diagnostics(&cfg, provider, json),
        "watch" => watch(cfg, provider),
        "install-guidance" => install_guidance(provider),
        "export" => export(provider),
        "delete-history" => delete_history(),
        "help" | "-h" | "--help" => {
            print!("{USAGE}");
            0
        }
        other => {
            eprintln!("unknown ai command '{other}'\n\n{USAGE}");
            2
        }
    }
}

fn opt_str(args: &[String], flag: &str) -> Option<String> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn cli_config(provider: Option<ProviderId>) -> AiConfig {
    let c = AiConfig::default();
    let both = provider.is_none();
    c.codex_enabled.store(
        both || provider == Some(ProviderId::Codex),
        Ordering::Relaxed,
    );
    c.opencode_enabled.store(
        both || provider == Some(ProviderId::OpenCode),
        Ordering::Relaxed,
    );
    c.retention_days.store(14, Ordering::Relaxed);
    c.max_storage_mb.store(64, Ordering::Relaxed);
    // one-shot CLI runs stay read-only: no history writes, no surprise disk usage
    c.persist.store(false, Ordering::Relaxed);
    c
}

fn want(id: ProviderId, filter: Option<ProviderId>) -> bool {
    filter.map(|f| f == id).unwrap_or(true)
}

fn fmt_tokens(v: Option<u64>) -> String {
    match v {
        None => "unknown".into(),
        Some(0) => "0".into(),
        Some(n) if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1_000_000.0),
        Some(n) if n >= 1_000 => format!("{:.1}k", n as f64 / 1_000.0),
        Some(n) => n.to_string(),
    }
}

fn session_state(s: &AgentSession) -> String {
    let base = match s.state {
        SessionState::Running => "running",
        SessionState::Completed => "completed",
        SessionState::Interrupted => "interrupted",
        SessionState::InferredActive => "active (inferred)",
        SessionState::InferredIdle => "idle (inferred)",
        SessionState::Archived => "archived",
        SessionState::Unknown => "unknown",
    };
    if s.state_confirmed {
        base.to_string()
    } else {
        format!("{base}*")
    }
}

fn avail_label(a: &Availability) -> String {
    match a {
        Availability::Misconfigured(m) => format!("misconfigured: {m}"),
        Availability::UnsupportedVersion(v) => format!("unsupported version: {v}"),
        Availability::DetectionFailed(m) => format!("detection failed: {m}"),
        Availability::PermissionDenied(m) => format!("permission denied: {m}"),
        Availability::ExecutionFailed(m) => format!("execution failed: {m}"),
        other => other.label().to_string(),
    }
}

fn status(cfg: &AiConfig, provider: Option<ProviderId>, json: bool) -> i32 {
    let snap = collect_once(cfg);
    if json {
        let v = serde_json::json!({
            "schema": snap.schema,
            "generated": snap.generated_secs,
            "providers": snap.providers.iter().filter(|p| want(p.id, provider)).map(status_json).collect::<Vec<_>>(),
            "totals": snap.totals.iter().filter(|t| want(t.provider, provider)).map(totals_json).collect::<Vec<_>>(),
            "processes": snap.processes.iter().filter(|p| want(p.provider, provider)).map(proc_json).collect::<Vec<_>>(),
            "rate_limits": snap.rate_limits.iter().filter(|r| want(r.provider, provider)).map(rl_json).collect::<Vec<_>>(),
            "recent_failures": snap.failures.iter().filter(|f| want(f.provider, provider)).take(5).map(failure_json).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    println!("AI Monitor · generated {}", fmt_ts(snap.generated_secs));
    for p in snap.providers.iter().filter(|p| want(p.id, provider)) {
        println!();
        println!(
            "{:<10} {} — {}",
            p.id.as_str(),
            p.name,
            avail_label(&p.availability)
        );
        if let Some(v) = &p.version {
            println!(
                "  version {}  exe {}",
                v,
                p.exe.clone().unwrap_or_else(|| "?".into())
            );
        }
        if let Some(a) = &p.auth {
            println!("  auth: {a}");
        }
        if let Some(t) = snap.totals_for(p.id) {
            println!(
                "  sessions {} ({} active)  tokens in {} out {} cached {}  tools {}  errors {}",
                t.sessions,
                t.active_sessions,
                fmt_tokens(t.usage.input),
                fmt_tokens(t.usage.output),
                fmt_tokens(t.usage.cached_input),
                fmt_tokens(Some(t.tool_calls)),
                t.errors
            );
        }
        if let Some(rl) = snap.rate_limit(p.id)
            && let Some(pct) = rl.used_percent
        {
            let reset = rl
                .resets_at_secs
                .map(|r| format!(" resets {}", fmt_ts(r)))
                .unwrap_or_default();
            println!(
                "  rate limit: {pct:.0}% used{reset} ({})",
                rl.window_minutes
                    .map(|m| format!("{}h window", m / 60))
                    .unwrap_or_else(|| "window unknown".into())
            );
        }
        let procs: Vec<_> = snap
            .processes
            .iter()
            .filter(|q| q.provider == p.id)
            .collect();
        if !procs.is_empty() {
            println!(
                "  processes: {} ({} direct)",
                procs.len(),
                procs.iter().filter(|q| q.direct).count()
            );
        }
        if let Some(e) = &p.last_error {
            println!("  last collection error: {e}");
        }
    }
    let any_usable = snap
        .providers
        .iter()
        .filter(|p| want(p.id, provider))
        .any(|p| p.availability.usable());
    if !any_usable {
        println!();
        println!("No monitored AI agent providers are installed and usable.");
        println!(
            "Run `SystemMonitor --cli ai install-guidance` for official installation commands."
        );
    }
    0
}

fn status_json(p: &ProviderStatus) -> serde_json::Value {
    serde_json::json!({
        "id": p.id.as_str(), "availability": avail_label(&p.availability).replace(' ', "_"),
        "version": p.version, "exe": p.exe, "auth": p.auth,
        "last_collection": p.last_collection_secs, "last_error": p.last_error,
    })
}

fn totals_json(t: &UsageTotals) -> serde_json::Value {
    serde_json::json!({
        "provider": t.provider.as_str(), "sessions": t.sessions, "active_sessions": t.active_sessions,
        "tokens": usage_json(&t.usage), "tool_calls": t.tool_calls, "errors": t.errors, "cost": t.cost,
    })
}

fn usage_json(u: &TokenUsage) -> serde_json::Value {
    serde_json::json!({"input": u.input, "output": u.output, "cached_input": u.cached_input, "cache_write": u.cache_write, "reasoning": u.reasoning, "total": u.total})
}

fn proc_json(p: &AgentProcess) -> serde_json::Value {
    serde_json::json!({"provider": p.provider.as_str(), "pid": p.pid, "ppid": p.ppid, "name": p.name, "direct": p.direct, "role": p.role, "cpu_pct": p.cpu_pct, "mem_bytes": p.mem_bytes, "threads": p.threads, "started": p.started_secs})
}

fn rl_json(r: &RateLimitSnapshot) -> serde_json::Value {
    serde_json::json!({"provider": r.provider.as_str(), "limit_id": r.limit_id, "window_minutes": r.window_minutes, "used_percent": r.used_percent, "resets_at": r.resets_at_secs, "captured_at": r.captured_secs})
}

fn failure_json(f: &FailureRecord) -> serde_json::Value {
    serde_json::json!({"provider": f.provider.as_str(), "category": f.category.as_str(), "class": format!("{:?}", f.class), "suspected": f.suspected, "session": f.session_id, "ts": f.ts_secs, "count": f.count, "detail": f.detail})
}

fn providers(cfg: &AiConfig, json: bool) -> i32 {
    let snap = collect_once(cfg);
    if json {
        let v: Vec<_> = snap.providers.iter().map(|p| serde_json::json!({"id": p.id.as_str(), "name": p.name, "description": p.description, "availability": avail_label(&p.availability), "version": p.version, "capabilities": p.capabilities, "docs": p.docs_url})).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    for p in &snap.providers {
        println!(
            "{:<10} {:<14} {:<12} {}",
            p.id.as_str(),
            p.name,
            avail_label(&p.availability),
            p.version.clone().unwrap_or_else(|| "version ?".into())
        );
        let c = &p.capabilities;
        println!(
            "  capabilities: sessions={} events={} usage={} rate_limits={} costs={} traces={} security={}",
            s(c.sessions),
            s(c.events),
            s(c.token_usage),
            s(c.rate_limits),
            s(c.costs),
            s(c.traces),
            s(c.security_config)
        );
    }
    0
}

fn s(v: Support) -> &'static str {
    match v {
        Support::Available => "yes",
        Support::Unavailable => "unavailable",
        Support::Unsupported => "unsupported",
    }
}

fn agents(cfg: &AiConfig, provider: Option<ProviderId>, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<_> = snap
        .processes
        .iter()
        .filter(|p| want(p.provider, provider))
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows.iter().map(|p| proc_json(p)).collect::<Vec<_>>())
                .unwrap_or_default()
        );
        return 0;
    }
    if rows.is_empty() {
        println!("No agent processes are running.");
        return 0;
    }
    println!(
        "{:<10} {:>7} {:<12} {:<10} {:>7} {:>10} {:>7}  UP",
        "PROVIDER", "PID", "NAME", "ROLE", "CPU %", "MEMORY", "THREADS"
    );
    for p in rows {
        let up = p
            .started_secs
            .map(|st| crate::linux::human_duration(crate::linux::now_secs().saturating_sub(st)))
            .unwrap_or_else(|| "?".into());
        let role = p.role.clone().unwrap_or_else(|| {
            if p.direct {
                "agent".into()
            } else {
                "child".into()
            }
        });
        println!(
            "{:<10} {:>7} {:<12} {:<10} {:>7.1} {:>10} {:>7}  {}",
            p.provider.as_str(),
            p.pid,
            p.name,
            role,
            p.cpu_pct,
            human_bytes(p.mem_bytes),
            p.threads,
            up
        );
    }
    0
}

fn sessions(cfg: &AiConfig, provider: Option<ProviderId>, limit: usize, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&AgentSession> = snap
        .sessions
        .iter()
        .filter(|s| want(s.provider, provider))
        .take(limit)
        .collect();
    if json {
        let v: Vec<_> = rows.iter().map(|s| serde_json::json!({
            "provider": s.provider.as_str(), "id": s.id, "title": s.title, "cwd": s.cwd,
            "project": s.project_id, "model": s.model, "upstream_provider": s.upstream_provider,
            "agent": s.agent, "state": session_state(s), "state_confirmed": s.state_confirmed,
            "started": s.started_secs, "ended": s.ended_secs, "updated": s.updated_secs,
            "usage": usage_json(&s.usage), "tool_calls": s.tool_calls, "errors": s.errors, "cost": s.cost,
        })).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    if rows.is_empty() {
        println!("No sessions found (is a provider installed and enabled?).");
        return 0;
    }
    println!("(*) = inferred state, not provider-confirmed");
    println!(
        "{:<10} {:<26} {:<20} {:<16} {:>10} {:>10} LAST ACTIVITY",
        "PROVIDER", "ID", "STATE", "MODEL", "TOKENS", "COST"
    );
    for s in rows {
        println!(
            "{:<10} {:<26} {:<20} {:<16} {:>10} {:>10} {}",
            s.provider.as_str(),
            s.id.chars().take(26).collect::<String>(),
            session_state(s),
            s.model.clone().unwrap_or_else(|| "?".into()),
            fmt_tokens(s.usage.total),
            s.cost
                .map(|c| format!("${c:.2}"))
                .unwrap_or_else(|| "unsupported".into()),
            s.updated_secs.map(fmt_ts).unwrap_or_else(|| "?".into())
        );
    }
    0
}

fn usage(cfg: &AiConfig, provider: Option<ProviderId>, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&UsageTotals> = snap
        .totals
        .iter()
        .filter(|t| want(t.provider, provider))
        .collect();
    if json {
        let v = serde_json::json!({
            "totals": rows.iter().map(|t| totals_json(t)).collect::<Vec<_>>(),
            "rate_limits": snap.rate_limits.iter().filter(|r| want(r.provider, provider)).map(rl_json).collect::<Vec<_>>(),
            "per_model": model_breakdown(&snap, provider),
            "per_project": project_breakdown(&snap, provider),
            "history_points": snap.usage_points.iter().filter(|u| want(u.provider, provider)).map(|u| serde_json::json!({"provider": u.provider.as_str(), "ts": u.ts_secs, "usage": usage_json(&u.usage), "rate_used_percent": u.rate_used_percent})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    for t in rows {
        println!(
            "{}  sessions {}  tokens in {} out {} cached {} reasoning {} total {}",
            t.provider.as_str(),
            t.sessions,
            fmt_tokens(t.usage.input),
            fmt_tokens(t.usage.output),
            fmt_tokens(t.usage.cached_input),
            fmt_tokens(t.usage.reasoning),
            fmt_tokens(t.usage.total)
        );
        match snap.provider(t.provider).map(|p| p.capabilities.costs) {
            Some(Support::Available) => println!(
                "  cost: ${:.4} (measured by the provider)",
                t.cost.unwrap_or(0.0)
            ),
            Some(Support::Unsupported) => println!(
                "  cost: unsupported (no verified price source; subscription allowance is not API billing)"
            ),
            _ => println!("  cost: unavailable"),
        }
        if let Some(rl) = snap.rate_limit(t.provider) {
            if let Some(pct) = rl.used_percent {
                println!(
                    "  rate limit: {:.0}% used · window {}h · resets {}",
                    pct,
                    rl.window_minutes.unwrap_or(0) / 60,
                    rl.resets_at_secs
                        .map(fmt_ts)
                        .unwrap_or_else(|| "unknown".into())
                );
            } else {
                println!("  rate limit: unavailable (not exposed locally)");
            }
        }
        if !t.tool_stats.is_empty() {
            println!("  tool reliability (provider-reported):");
            for ts in t.tool_stats.iter().take(8) {
                let ok = ts.calls.saturating_sub(ts.failed);
                let pct = if ts.calls > 0 {
                    ok as f64 / ts.calls as f64 * 100.0
                } else {
                    100.0
                };
                println!(
                    "    {:<16} {} calls · {:.1}% succeeded",
                    ts.name, ts.calls, pct
                );
            }
        }
    }
    let per_model = model_breakdown(&snap, provider);
    if !per_model.is_empty() {
        println!();
        println!("Per model / upstream provider:");
        for m in per_model {
            if let (Some(i), Some(o)) = (m["tokens_input"].as_u64(), m["tokens_output"].as_u64()) {
                println!(
                    "  {:<28} {:<18} tokens in {} out {}",
                    m["model"].as_str().unwrap_or("?"),
                    m["upstream"].as_str().unwrap_or("-"),
                    fmt_tokens(Some(i)),
                    fmt_tokens(Some(o))
                );
            } else {
                println!(
                    "  {:<28} {:<18} tokens total {}",
                    m["model"].as_str().unwrap_or("?"),
                    m["upstream"].as_str().unwrap_or("-"),
                    fmt_tokens(m["tokens_total"].as_u64())
                );
            }
        }
    }
    let per_project = project_breakdown(&snap, provider);
    if !per_project.is_empty() {
        println!();
        println!("Per project/workspace:");
        for p in per_project {
            println!(
                "  {:<40} sessions {}",
                p["project"].as_str().unwrap_or("?"),
                p["sessions"]
            );
        }
    }
    0
}

fn model_breakdown(snap: &AiSnapshot, provider: Option<ProviderId>) -> Vec<serde_json::Value> {
    // provider-reported per-model aggregates win over session-derived sums
    let mut out: Vec<serde_json::Value> = vec![];
    for t in snap.totals.iter().filter(|t| want(t.provider, provider)) {
        for m in &t.model_usage {
            out.push(serde_json::json!({
                "model": m.model, "upstream": m.upstream, "steps": m.steps,
                "tokens_input": m.input, "tokens_output": m.output,
                "tokens_reasoning": m.reasoning, "tokens_cache_read": m.cache_read,
                "source": "provider-reported aggregate",
            }));
        }
    }
    if !out.is_empty() {
        return out;
    }
    let mut acc: std::collections::BTreeMap<(String, String), (u64, u64)> = Default::default();
    for s in snap.sessions.iter().filter(|s| want(s.provider, provider)) {
        let key = (
            s.model.clone().unwrap_or_else(|| "unknown".into()),
            s.upstream_provider.clone().unwrap_or_else(|| "-".into()),
        );
        let e = acc.entry(key).or_default();
        e.0 += s.usage.total.unwrap_or(0);
        e.1 += 1;
    }
    acc.into_iter().map(|((model, upstream), (tokens, sessions))| serde_json::json!({"model": model, "upstream": upstream, "tokens_total": tokens, "sessions": sessions, "source": "sum over collected sessions"})).collect()
}

fn project_breakdown(snap: &AiSnapshot, provider: Option<ProviderId>) -> Vec<serde_json::Value> {
    let mut acc: std::collections::BTreeMap<String, u64> = Default::default();
    for s in snap.sessions.iter().filter(|s| want(s.provider, provider)) {
        let key = s
            .cwd
            .clone()
            .or_else(|| s.project_id.clone())
            .unwrap_or_else(|| "unknown".into());
        *acc.entry(key).or_default() += 1;
    }
    acc.into_iter()
        .map(|(project, sessions)| serde_json::json!({"project": project, "sessions": sessions}))
        .collect()
}

fn resources(cfg: &AiConfig, provider: Option<ProviderId>, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&AgentProcess> = snap
        .processes
        .iter()
        .filter(|p| want(p.provider, provider))
        .collect();
    if json {
        let v = serde_json::json!({
            "processes": rows.iter().map(|p| proc_json(p)).collect::<Vec<_>>(),
            "samples": snap.resources.iter().filter(|r| want(r.provider, provider)).map(|r| serde_json::json!({"provider": r.provider.as_str(), "ts": r.ts_secs, "cpu_pct": r.cpu_pct, "mem_bytes": r.mem_bytes, "processes": r.processes, "read_bps": r.read_bps, "write_bps": r.write_bps})).collect::<Vec<_>>(),
        });
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    if rows.is_empty() {
        println!("No agent processes to sample.");
        return 0;
    }
    for r in snap.resources.iter().filter(|r| want(r.provider, provider)) {
        println!(
            "{} aggregate: cpu {:.1}%  mem {}  processes {}  disk r/s {}  w/s {}",
            r.provider.as_str(),
            r.cpu_pct,
            human_bytes(r.mem_bytes),
            r.processes,
            human_bytes(r.read_bps.max(0.0) as u64),
            human_bytes(r.write_bps.max(0.0) as u64)
        );
    }
    println!();
    println!("CPU attribution needs two samples; rates are 0 on the first pass.");
    for p in rows {
        println!(
            "  {:<10} pid {:>7} {:<14} cpu {:>5.1}%  mem {:>9}  threads {:>3}{}",
            p.provider.as_str(),
            p.pid,
            p.name,
            p.cpu_pct,
            human_bytes(p.mem_bytes),
            p.threads,
            if p.direct { "" } else { "  (child)" }
        );
    }
    println!("Network activity per agent is not reliably attributable and is not reported.");
    0
}

fn events(
    cfg: &AiConfig,
    provider: Option<ProviderId>,
    kind: Option<EventKind>,
    limit: usize,
    json: bool,
) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&AgentEvent> = snap
        .events
        .iter()
        .filter(|e| want(e.provider, provider) && kind.map(|k| e.kind == k).unwrap_or(true))
        .rev()
        .take(limit)
        .collect();
    if json {
        let v: Vec<_> = rows.iter().map(|e| serde_json::json!({"provider": e.provider.as_str(), "id": e.id, "session": e.session_id, "turn": e.turn_id, "ts": e.ts_secs, "kind": e.kind.as_str(), "severity": format!("{:?}", e.severity), "tool": e.tool, "summary": e.summary})).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    if rows.is_empty() {
        println!("No events match the filters.");
        println!(
            "Event kinds: {}",
            crate::ai_monitor::models::ALL_EVENT_KINDS
                .iter()
                .map(|k| k.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
        return 0;
    }
    for e in rows.iter().rev() {
        println!(
            "{}  {:<10} {:<18} {:<5} {} {}",
            e.ts_secs
                .map(fmt_ts)
                .unwrap_or_else(|| "unspecified".into()),
            e.provider.as_str(),
            e.kind.as_str(),
            match e.severity {
                Severity::Info => "info",
                Severity::Warning => "warn",
                Severity::Error => "error",
            },
            e.session_id.clone().unwrap_or_else(|| "-".into()),
            e.summary
        );
    }
    0
}

fn traces(cfg: &AiConfig, provider: Option<ProviderId>, limit: usize, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&ExecutionTrace> = snap
        .traces
        .iter()
        .filter(|t| want(t.provider, provider))
        .take(limit)
        .collect();
    if json {
        let v: Vec<_> = rows.iter().map(|t| serde_json::json!({"provider": t.provider.as_str(), "id": t.id, "session": t.session_id, "started": t.started_secs, "ended": t.ended_secs, "spans": t.spans.iter().map(|sp| serde_json::json!({"kind": sp.kind, "name": sp.name, "started": sp.started_secs, "ended": sp.ended_secs, "failed": sp.failed})).collect::<Vec<_>>()})).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    if rows.is_empty() {
        println!("No traces available.");
        println!(
            "Codex provides per-turn traces from rollout files; OpenCode span-level traces are unsupported in Phase 1."
        );
        return 0;
    }
    for t in rows {
        println!(
            "{}  turn {}  session {}",
            t.started_secs
                .map(fmt_ts)
                .unwrap_or_else(|| "unspecified".into()),
            t.id.trim_start_matches("codex:turn:"),
            t.session_id.clone().unwrap_or_else(|| "-".into())
        );
        for sp in &t.spans {
            println!(
                "    {:<6} {:<28} {} → {} {}",
                sp.kind,
                sp.name,
                sp.started_secs.map(fmt_ts).unwrap_or_else(|| "?".into()),
                sp.ended_secs.map(fmt_ts).unwrap_or_else(|| "open".into()),
                if sp.failed { "FAILED" } else { "" }
            );
        }
    }
    0
}

fn failures(cfg: &AiConfig, provider: Option<ProviderId>, limit: usize, json: bool) -> i32 {
    let snap = collect_once(cfg);
    let rows: Vec<&FailureRecord> = snap
        .failures
        .iter()
        .filter(|f| want(f.provider, provider))
        .take(limit)
        .collect();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows.iter().map(|f| failure_json(f)).collect::<Vec<_>>())
                .unwrap_or_default()
        );
        return 0;
    }
    if rows.is_empty() {
        println!(
            "No failures observed. A completed session is never counted as a confirmed successful task; this only reports observed failure evidence."
        );
        return 0;
    }
    for f in rows {
        println!(
            "{}  {:<10} {:<20} {:<22} {} ×{} {}",
            f.ts_secs
                .map(fmt_ts)
                .unwrap_or_else(|| "unspecified".into()),
            f.provider.as_str(),
            f.category.as_str(),
            format!("{:?}", f.class),
            f.session_id.clone().unwrap_or_else(|| "-".into()),
            f.count,
            f.detail
        );
        if f.suspected {
            println!("    ^ suspected condition (heuristic), not a confirmed behavioral failure");
        }
    }
    0
}

fn diagnostics(cfg: &AiConfig, provider: Option<ProviderId>, json: bool) -> i32 {
    let snap = collect_once(cfg);
    if json {
        let v: Vec<_> = snap.providers.iter().filter(|p| want(p.id, provider)).map(|p| serde_json::json!({
            "id": p.id.as_str(), "availability": avail_label(&p.availability), "version": p.version, "exe": p.exe, "auth": p.auth,
            "capabilities": p.capabilities, "security": p.security, "diagnostics": p.diagnostics.iter().map(|d| serde_json::json!({"ok": d.ok, "source": d.source, "message": d.message, "ts": d.ts_secs})).collect::<Vec<_>>(),
            "last_collection": p.last_collection_secs, "last_error": p.last_error,
        })).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return 0;
    }
    for p in snap.providers.iter().filter(|p| want(p.id, provider)) {
        println!(
            "{} ({}) — {}",
            p.id.as_str(),
            p.name,
            avail_label(&p.availability)
        );
        println!(
            "  exe: {}  version: {}",
            p.exe.clone().unwrap_or_else(|| "not found".into()),
            p.version.clone().unwrap_or_else(|| "?".into())
        );
        println!(
            "  auth: {}",
            p.auth.clone().unwrap_or_else(|| "unknown".into())
        );
        println!(
            "  last collection: {}  error: {}",
            p.last_collection_secs
                .map(fmt_ts)
                .unwrap_or_else(|| "never".into()),
            p.last_error.clone().unwrap_or_else(|| "none".into())
        );
        for d in &p.diagnostics {
            println!(
                "  [{}{}] {}: {}",
                if d.ok { "+" } else { "!" },
                d.source,
                fmt_ts(d.ts_secs),
                d.message
            );
        }
        if p.diagnostics.is_empty() {
            println!("  no collection diagnostics recorded");
        }
    }
    0
}

fn watch(cfg: Arc<AiConfig>, provider: Option<ProviderId>) -> i32 {
    // watch re-collects in a loop; Ctrl+C stops the process (docker events behaves the same)
    loop {
        let code = status(&cfg, provider, false);
        if code != 0 {
            return code;
        }
        println!("\n--- refreshing in 30 s (Ctrl+C to stop) ---\n");
        std::thread::sleep(Duration::from_secs(30));
    }
}

fn install_guidance(provider: Option<ProviderId>) -> i32 {
    for mut p in crate::ai_monitor::registry::defaults() {
        if !want(p.id(), provider) {
            continue;
        }
        let ob = p.onboarding();
        let status = p.discover();
        println!("=== {} ===", p.name());
        match &status.availability {
            Availability::NotInstalled => println!("{}", ob.missing_message),
            Availability::InstalledNotInPath => println!(
                "Installed but not in PATH{}.",
                status
                    .exe
                    .as_ref()
                    .map(|path| format!(" (executable: {})", path))
                    .unwrap_or_default()
            ),
            Availability::Available | Availability::Running => println!(
                "Installed and available{} (status: run `SystemMonitor --cli ai status --provider {}`).",
                status
                    .version
                    .as_deref()
                    .map(|version| format!(" (version {})", version))
                    .unwrap_or_default(),
                p.id().as_str()
            ),
            Availability::NotAuthenticated => println!(
                "Installed but not authenticated. Use the official authentication flow below."
            ),
            Availability::Misconfigured(reason) => {
                println!("Installed but misconfigured: {}", reason)
            }
            Availability::UnsupportedVersion(version) => println!(
                "Installed, but the detected version is unsupported: {}",
                version
            ),
            Availability::DetectionFailed(reason) => {
                println!("Installation detection failed: {}", reason)
            }
            Availability::PermissionDenied(reason) => println!("Permission denied: {}", reason),
            Availability::ExecutionFailed(reason) => println!("Execution failed: {}", reason),
            Availability::DetectionInProgress => println!("Detection in progress"),
        }
        println!();
        println!("Prerequisites:");
        let mut listed = std::collections::BTreeSet::new();
        for m in &ob.install_methods {
            for r in m.requires {
                if listed.insert(*r) {
                    let ok = crate::linux::which(r).is_some();
                    println!(
                        "  {} {} ({})",
                        if ok { "✓" } else { "✗" },
                        r,
                        if ok { "found" } else { "missing" }
                    );
                }
            }
        }
        println!();
        println!("Official installation commands (run in a terminal; you confirm each one):");
        for m in &ob.install_methods {
            println!("  [{}] {}", m.label, m.command);
            if !m.notes.is_empty() {
                println!("      {}", m.notes);
            }
        }
        println!();
        if let Some(auth) = &ob.auth_command {
            println!("Authentication (official flow):");
            println!("  {auth}");
            println!("  {}", ob.auth_note);
            println!();
        }
        println!("Configuration files:");
        for c in ob.config_paths {
            println!("  {c}");
        }
        println!();
        println!(
            "After installing, verify with: SystemMonitor --cli ai status --provider {}",
            p.id().as_str()
        );
        println!();
    }
    0
}

fn export(provider: Option<ProviderId>) -> i32 {
    // export does not collect; it dumps the local store (GUI/background evidence)
    let dir = crate::linux::app_dir().join("ai_monitor");
    let store = crate::ai_monitor::storage::Store::new(dir.clone());
    let out = dir.join(format!(
        "export-{}{}.json",
        crate::linux::now_secs(),
        provider
            .map(|p| format!("-{}", p.as_str()))
            .unwrap_or_default()
    ));
    match store.export_all(&out, crate::linux::now_secs()) {
        Ok(path) => {
            println!("History exported to {path} (0600 permissions, stays on this machine).");
            0
        }
        Err(e) => {
            eprintln!("export failed: {e}");
            1
        }
    }
}

fn delete_history() -> i32 {
    let dir = crate::linux::app_dir().join("ai_monitor");
    let store = crate::ai_monitor::storage::Store::new(dir);
    match store.delete_all() {
        Ok(n) => {
            println!(
                "Deleted {n} history file(s). Monitoring evidence starts fresh on the next collection."
            );
            0
        }
        Err(e) => {
            eprintln!("deletion failed: {e}");
            1
        }
    }
}
