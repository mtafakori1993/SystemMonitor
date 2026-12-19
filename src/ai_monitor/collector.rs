//! Background collection worker for AI Monitor.
//!
//! One plain thread (same shape as the system sampler in `crate::monitor`): every
//! pass it performs one shared /proc walk, runs each enabled provider's collection
//! inside `catch_unwind` (a panic or failure in one provider cannot affect the other
//! or the host app), merges the normalized records into bounded in-memory state,
//! appends new evidence to the local store, and publishes an immutable
//! `Arc<AiSnapshot>` under a short lock. Dropping the worker stops and joins the
//! thread; `linux::shutdown()` also cancels it.
use crate::ai_monitor::models::*;
use crate::ai_monitor::processes;
use crate::ai_monitor::provider::{CollectEnv, Collected, Provider};
use crate::ai_monitor::registry;
use crate::ai_monitor::storage::Store;
use crate::linux::Stop;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Live configuration shared with the settings page (atomics, like `monitor::Config`).
#[derive(Default)]
pub struct AiConfig {
    pub interval_ms: AtomicU64,
    pub retention_days: AtomicU32,
    pub max_storage_mb: AtomicU64,
    pub verbose: AtomicBool,
    pub codex_enabled: AtomicBool,
    pub opencode_enabled: AtomicBool,
    pub persist: AtomicBool,
    /// Set by the GUI "Refresh Detection" button; discovered again next pass.
    pub refresh_requested: AtomicBool,
}

impl AiConfig {
    pub fn enabled(&self, id: ProviderId) -> bool {
        match id {
            ProviderId::Codex => self.codex_enabled.load(Ordering::Relaxed),
            ProviderId::OpenCode => self.opencode_enabled.load(Ordering::Relaxed),
        }
    }
}

/// Aggregate resource usage of one provider's processes between two passes.
#[derive(Clone, Copy, Default)]
struct IoPrev {
    read: u64,
    write: u64,
    ts: u64,
}

/// Working state owned by the collector thread; cloned into each published snapshot.
#[derive(Default)]
struct State {
    providers: Vec<ProviderStatus>,
    sessions: Vec<AgentSession>,
    events: Vec<AgentEvent>,
    tool_calls: Vec<ToolInvocation>,
    failures: Vec<FailureRecord>,
    traces: Vec<ExecutionTrace>,
    rate_limits: Vec<RateLimitSnapshot>,
    processes: Vec<AgentProcess>,
    resources: VecDeque<ResourceSample>,
    usage_points: VecDeque<UsagePoint>,
    totals: Vec<UsageTotals>,
    seen_events: HashSet<String>,
    seen_tools: HashSet<String>,
    seen_traces: HashSet<String>,
    io_prev: HashMap<ProviderId, IoPrev>,
    /// Per-provider passes to skip after a failure (bounded backoff).
    backoff_until: HashMap<ProviderId, u64>,
}

const MAX_EVENTS: usize = 2000;
const MAX_TOOLS: usize = 1000;
const MAX_FAILURES: usize = 500;
const MAX_SESSIONS: usize = 300;
const MAX_TRACES: usize = 100;
const MAX_RESOURCES: usize = 300;
const MAX_USAGE_POINTS: usize = 500;
const MAX_SEEN: usize = 6000;

impl State {
    /// Merge one provider's pass results; returns what is new (drives persistence).
    fn merge(&mut self, got: Collected, now: u64) -> MergedDelta {
        let mut d = MergedDelta::default();
        if let Some(st) = got.status {
            match self.providers.iter().position(|p| p.id == st.id) {
                Some(i) => self.providers[i] = st,
                None => self.providers.push(st),
            }
        }
        for s in got.sessions {
            match self
                .sessions
                .iter()
                .position(|x| x.id == s.id && x.provider == s.provider)
            {
                Some(i) => self.sessions[i] = s,
                None => {
                    d.new_sessions += 1;
                    self.sessions.push(s);
                }
            }
        }
        self.sessions
            .sort_by_key(|s| std::cmp::Reverse(s.updated_secs.or(s.started_secs).unwrap_or(0)));
        if self.sessions.len() > MAX_SESSIONS {
            self.sessions.truncate(MAX_SESSIONS);
        }
        for e in got.events {
            if e.id.is_empty() || !self.seen_events.insert(e.id.clone()) {
                continue;
            }
            d.events.push(e.clone());
            self.events.push(e);
        }
        while self.events.len() > MAX_EVENTS {
            self.events.remove(0);
        }
        if self.seen_events.len() > MAX_SEEN {
            self.seen_events.clear(); // cheap bound; a re-seen id only re-appends one copy
        }
        for t in got.tool_calls {
            if t.id.is_empty() || !self.seen_tools.insert(t.id.clone()) {
                continue;
            }
            d.tools.push(t.clone());
            self.tool_calls.push(t);
        }
        while self.tool_calls.len() > MAX_TOOLS {
            self.tool_calls.remove(0);
        }
        if self.seen_tools.len() > MAX_SEEN {
            self.seen_tools.clear();
        }
        for f in got.failures {
            match self.failures.iter_mut().find(|x| x.id == f.id) {
                Some(slot) => {
                    slot.count = slot.count.max(f.count);
                    slot.ts_secs = slot.ts_secs.max(f.ts_secs);
                }
                None => {
                    d.failures.push(f.clone());
                    self.failures.push(f);
                }
            }
        }
        self.failures
            .sort_by_key(|f| std::cmp::Reverse(f.ts_secs.unwrap_or(0)));
        if self.failures.len() > MAX_FAILURES {
            self.failures.truncate(MAX_FAILURES);
        }
        for t in got.traces {
            if self.seen_traces.insert(t.id.clone()) {
                self.traces.push(t);
            } else if let Some(slot) = self.traces.iter_mut().find(|x| x.id == t.id) {
                *slot = t;
            }
        }
        self.traces
            .sort_by_key(|t| std::cmp::Reverse(t.started_secs.unwrap_or(0)));
        if self.traces.len() > MAX_TRACES {
            self.traces.truncate(MAX_TRACES);
        }
        for r in got.rate_limits {
            match self
                .rate_limits
                .iter()
                .position(|x| x.provider == r.provider)
            {
                Some(i) => self.rate_limits[i] = r,
                None => self.rate_limits.push(r),
            }
        }
        if let Some(t) = got.totals {
            match self.totals.iter().position(|x| x.provider == t.provider) {
                Some(i) => self.totals[i] = t,
                None => self.totals.push(t),
            }
        }
        // processes replace wholesale per provider; each pass yields one aggregate sample
        let mut by_provider: HashMap<ProviderId, Vec<AgentProcess>> = HashMap::new();
        for p in got.processes {
            by_provider.entry(p.provider).or_default().push(p);
        }
        self.processes
            .retain(|p| by_provider.contains_key(&p.provider));
        for (id, list) in by_provider {
            self.processes.retain(|p| p.provider != id);
            self.processes.extend(list.iter().cloned());
            let cpu: f32 = list.iter().map(|p| p.cpu_pct).sum();
            let mem: u64 = list.iter().map(|p| p.mem_bytes).sum();
            let read: u64 = list.iter().filter_map(|p| p.read_bytes).sum();
            let write: u64 = list.iter().filter_map(|p| p.write_bytes).sum();
            let (rb, wb) = match self.io_prev.get(&id).copied() {
                Some(pv) if now > pv.ts => {
                    let dt = (now - pv.ts) as f64;
                    (
                        read.saturating_sub(pv.read) as f64 / dt,
                        write.saturating_sub(pv.write) as f64 / dt,
                    )
                }
                _ => (0.0, 0.0),
            };
            self.io_prev.insert(
                id,
                IoPrev {
                    read,
                    write,
                    ts: now,
                },
            );
            let sample = ResourceSample {
                provider: id,
                ts_secs: now,
                cpu_pct: cpu,
                mem_bytes: mem,
                processes: list.len() as u32,
                read_bps: rb,
                write_bps: wb,
            };
            d.resource = Some(sample);
            self.resources.push_back(sample);
            while self.resources.len() > MAX_RESOURCES {
                self.resources.pop_front();
            }
        }
        if let Some(u) = got.usage_point {
            let changed = match self.usage_points.back() {
                Some(last) => {
                    last.provider != u.provider
                        || last.usage.total != u.usage.total
                        || last.rate_used_percent != u.rate_used_percent
                }
                None => true,
            };
            if changed {
                d.usage_point = Some(u.clone());
                self.usage_points.push_back(u);
                while self.usage_points.len() > MAX_USAGE_POINTS {
                    self.usage_points.pop_front();
                }
            }
        }
        d
    }
}

/// What one pass added (drives the persistence appends).
#[derive(Default)]
struct MergedDelta {
    events: Vec<AgentEvent>,
    tools: Vec<ToolInvocation>,
    failures: Vec<FailureRecord>,
    new_sessions: u64,
    resource: Option<ResourceSample>,
    usage_point: Option<UsagePoint>,
}

fn publish(state: &State, cfg: &AiConfig, store: Option<&Store>) -> Arc<AiSnapshot> {
    let retention = cfg.retention_days.load(Ordering::Relaxed);
    let max_mb = cfg.max_storage_mb.load(Ordering::Relaxed);
    let storage = store
        .map(|s| s.stats(retention, max_mb * 1024 * 1024))
        .unwrap_or_default();
    // Enabled providers that have not completed their first discovery yet get an
    // explicit ⚪ "Detection in progress" placeholder instead of being invisible.
    let mut providers = state.providers.clone();
    for id in [ProviderId::Codex, ProviderId::OpenCode] {
        if cfg.enabled(id) && !providers.iter().any(|p| p.id == id) {
            providers.push(ProviderStatus {
                id,
                name: id.display_name(),
                description: "Awaiting the first discovery pass…",
                availability: Availability::DetectionInProgress,
                version: None,
                exe: None,
                auth: None,
                auth_support: Support::Unavailable,
                capabilities: ProviderCapabilities::none_detected(),
                security: SecurityInfo::default(),
                diagnostics: vec![],
                last_collection_secs: None,
                last_error: None,
                docs_url: "",
            });
        }
    }
    Arc::new(AiSnapshot {
        schema: SCHEMA_VERSION,
        generated_secs: crate::linux::now_secs(),
        providers,
        sessions: state.sessions.clone(),
        events: state.events.clone(),
        tool_calls: state.tool_calls.clone(),
        failures: state.failures.clone(),
        traces: state.traces.clone(),
        rate_limits: state.rate_limits.clone(),
        processes: state.processes.clone(),
        resources: state.resources.iter().copied().collect(),
        usage_points: state.usage_points.iter().cloned().collect(),
        totals: state.totals.clone(),
        storage,
    })
}

/// Owns the collector thread. Dropping it cancels and joins (sampler semantics).
pub struct AiWorker {
    shared: Arc<Mutex<Arc<AiSnapshot>>>,
    cfg: Arc<AiConfig>,
    stop: Arc<Stop>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl AiWorker {
    pub fn snapshot(&self) -> Arc<AiSnapshot> {
        self.shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Ask for provider re-discovery on the next pass (GUI "Refresh Detection").
    pub fn request_refresh(&self) {
        self.cfg.refresh_requested.store(true, Ordering::Relaxed);
    }
}

impl Drop for AiWorker {
    fn drop(&mut self) {
        self.stop.trigger();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Start the background collector. `wake` runs after every publish (the GUI passes
/// `ctx.request_repaint`; a CLI watch loop passes a no-op).
pub fn start(cfg: Arc<AiConfig>, wake: impl Fn() + Send + Sync + 'static) -> AiWorker {
    let shared: Arc<Mutex<Arc<AiSnapshot>>> = Arc::new(Mutex::new(Arc::new(AiSnapshot::default())));
    let out = shared.clone();
    let stop = Arc::new(Stop::default());
    let st = stop.clone();
    let cfg2 = cfg.clone();
    let handle = std::thread::Builder::new()
        .name("ai-collector".into())
        .spawn(move || {
            let mut providers = registry::defaults();
            let mut state = State::default();
            let store = Store::new(crate::linux::app_dir().join("ai_monitor"));
            loop {
                if st.is_set() {
                    return;
                }
                // publish a liveness snapshot before the (potentially slow) first pass
                *shared.lock().unwrap_or_else(|e| e.into_inner()) =
                    publish(&state, &cfg2, Some(&store));
                wake();
                let now = crate::linux::now_secs();
                run_pass(
                    &cfg2,
                    &st,
                    providers.as_mut_slice(),
                    &mut state,
                    Some(&store),
                    now,
                );
                *shared.lock().unwrap_or_else(|e| e.into_inner()) =
                    publish(&state, &cfg2, Some(&store));
                wake();
                let iv = Duration::from_millis(
                    cfg2.interval_ms
                        .load(Ordering::Relaxed)
                        .clamp(5_000, 600_000),
                );
                if st.sleep(iv) {
                    return;
                }
            }
        })
        .expect("spawn ai-collector");
    AiWorker {
        shared: out,
        cfg,
        stop,
        handle: Some(handle),
    }
}

/// One synchronous collection pass, shared by the worker loop and the CLI.
/// Provider failures (including panics) are captured as collection diagnostics.
fn run_pass(
    cfg: &AiConfig,
    stop: &Stop,
    providers: &mut [Box<dyn Provider>],
    state: &mut State,
    store: Option<&Store>,
    now: u64,
) {
    if cfg.refresh_requested.swap(false, Ordering::Relaxed) {
        for p in providers.iter_mut() {
            p.request_refresh();
        }
    }
    let scan = processes::scan().unwrap_or_default();
    let env = CollectEnv {
        now,
        retention_days: cfg.retention_days.load(Ordering::Relaxed),
        verbose: cfg.verbose.load(Ordering::Relaxed),
        scan: Arc::new(scan),
    };
    for p in providers.iter_mut() {
        let id = p.id();
        if !cfg.enabled(id) {
            continue;
        }
        if state
            .backoff_until
            .get(&id)
            .map(|t| now < *t)
            .unwrap_or(false)
        {
            continue;
        }
        if stop.is_set() {
            return;
        }
        let got = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| p.collect(&env))) {
            Ok(g) => g,
            Err(_) => {
                // a provider bug must never take the collector (or the app) down
                let c = Collected {
                    status: Some(ProviderStatus { id, name: p.name(), description: p.description(), availability: Availability::DetectionFailed("collection panicked; provider isolated".into()), version: None, exe: None, auth: None, auth_support: Support::Unavailable, capabilities: ProviderCapabilities::default(), security: SecurityInfo::default(), diagnostics: vec![Diagnostic { provider: id, ts_secs: now, ok: false, source: "collector".into(), message: "provider collection panicked; the provider was isolated and will be retried".into() }], last_collection_secs: None, last_error: Some("panic".into()), docs_url: p.docs_url() }),
                    ..Default::default()
                };
                let d = state.merge(c, now);
                persist(cfg, store, &d);
                state.backoff_until.insert(id, now + 60);
                continue;
            }
        };
        let failed = got
            .status
            .as_ref()
            .and_then(|s| s.last_error.clone())
            .is_some();
        let d = state.merge(got, now);
        persist(cfg, store, &d);
        if failed {
            state.backoff_until.insert(id, now + 30);
        } else {
            state.backoff_until.remove(&id);
        }
    }
    // periodic retention on the store (cheap when nothing changed)
    if let Some(s) = store
        && cfg.persist.load(Ordering::Relaxed)
    {
        let _ = s.enforce_retention(
            cfg.retention_days.load(Ordering::Relaxed),
            cfg.max_storage_mb.load(Ordering::Relaxed) * 1024 * 1024,
            now,
        );
    }
}

fn persist(cfg: &AiConfig, store: Option<&Store>, d: &MergedDelta) {
    let Some(s) = store else { return };
    if !cfg.persist.load(Ordering::Relaxed) {
        return;
    }
    s.append(crate::ai_monitor::storage::EVENTS, &d.events);
    s.append(crate::ai_monitor::storage::FAILURES, &d.failures);
    if let Some(r) = d.resource {
        s.append(crate::ai_monitor::storage::RESOURCES, &[r]);
    }
    if let Some(u) = d.usage_point.clone() {
        s.append(crate::ai_monitor::storage::USAGE, &[u]);
    }
}

/// One-shot collection for the CLI (no background thread, no wake callback).
pub fn collect_once(cfg: &AiConfig) -> Arc<AiSnapshot> {
    let mut providers = registry::defaults();
    let mut state = State::default();
    let stop = Stop::default();
    let store = Store::new(crate::linux::app_dir().join("ai_monitor"));
    run_pass(
        cfg,
        &stop,
        providers.as_mut_slice(),
        &mut state,
        Some(&store),
        crate::linux::now_secs(),
    );
    publish(&state, cfg, Some(&store))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai_monitor::models::Onboarding;
    use crate::ai_monitor::provider::{CollectEnv, Collected};

    struct FakeProvider {
        id: ProviderId,
        panic_on_collect: bool,
        calls: std::sync::atomic::AtomicU32,
    }

    impl Provider for FakeProvider {
        fn id(&self) -> ProviderId {
            self.id
        }
        fn name(&self) -> &'static str {
            "Fake"
        }
        fn description(&self) -> &'static str {
            "test provider"
        }
        fn docs_url(&self) -> &'static str {
            "https://example.invalid"
        }
        fn onboarding(&self) -> Onboarding {
            Onboarding {
                install_methods: vec![],
                auth_command: None,
                auth_note: "",
                config_paths: &[],
                missing_message: "fake missing".into(),
            }
        }
        fn discover(&mut self) -> ProviderStatus {
            ProviderStatus {
                id: self.id,
                name: "Fake",
                description: "",
                availability: Availability::Available,
                version: Some("0.0.0".into()),
                exe: None,
                auth: Some("ok".into()),
                auth_support: Support::Available,
                capabilities: ProviderCapabilities::default(),
                security: SecurityInfo::default(),
                diagnostics: vec![],
                last_collection_secs: None,
                last_error: None,
                docs_url: "",
            }
        }
        fn collect(&mut self, _env: &CollectEnv) -> Collected {
            let n = self
                .calls
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                + 1;
            if self.panic_on_collect {
                panic!("synthetic provider panic");
            }
            let mut c = Collected::default();
            c.status = Some(self.discover());
            c.events = vec![AgentEvent {
                provider: self.id,
                id: format!("fake:{n}"),
                session_id: None,
                turn_id: None,
                ts_secs: Some(1),
                kind: EventKind::Collection,
                severity: Severity::Info,
                tool: None,
                summary: "tick".into(),
            }];
            c.usage_point = Some(UsagePoint {
                provider: self.id,
                ts_secs: 1,
                usage: TokenUsage {
                    total: Some(10 * n as u64),
                    ..Default::default()
                },
                sessions: 1,
                rate_used_percent: None,
            });
            c
        }
        fn request_refresh(&mut self) {}
    }

    fn test_cfg(enabled: bool) -> AiConfig {
        let c = AiConfig::default();
        c.codex_enabled.store(enabled, Ordering::Relaxed);
        c.opencode_enabled.store(enabled, Ordering::Relaxed);
        c.retention_days.store(7, Ordering::Relaxed);
        c.max_storage_mb.store(64, Ordering::Relaxed);
        c.persist.store(true, Ordering::Relaxed);
        c
    }

    #[test]
    fn merge_dedups_events_and_skips_unchanged_usage() {
        let mut st = State::default();
        let ev = |n: u64| AgentEvent {
            provider: ProviderId::Codex,
            id: format!("e{n}"),
            session_id: None,
            turn_id: None,
            ts_secs: Some(n),
            kind: EventKind::Collection,
            severity: Severity::Info,
            tool: None,
            summary: String::new(),
        };
        let mut c1 = Collected::default();
        c1.events = vec![ev(1), ev(2)];
        c1.usage_point = Some(UsagePoint {
            provider: ProviderId::Codex,
            ts_secs: 1,
            usage: TokenUsage {
                total: Some(5),
                ..Default::default()
            },
            sessions: 1,
            rate_used_percent: None,
        });
        let d = st.merge(c1, 1);
        assert_eq!(d.events.len(), 2);
        let mut c2 = Collected::default();
        c2.events = vec![ev(1), ev(2), ev(3)];
        c2.usage_point = Some(UsagePoint {
            provider: ProviderId::Codex,
            ts_secs: 2,
            usage: TokenUsage {
                total: Some(5),
                ..Default::default()
            },
            sessions: 1,
            rate_used_percent: None,
        });
        let d2 = st.merge(c2, 2);
        assert_eq!(d2.events.len(), 1, "only the new event is a delta");
        assert_eq!(st.events.len(), 3);
        assert!(
            d2.usage_point.is_none(),
            "unchanged usage is not re-recorded"
        );
    }

    #[test]
    fn panicking_provider_is_isolated_and_backed_off() {
        let cfg = test_cfg(true);
        let stop = Stop::default();
        let mut providers: Vec<Box<dyn Provider>> = vec![Box::new(FakeProvider {
            id: ProviderId::Codex,
            panic_on_collect: true,
            calls: std::sync::atomic::AtomicU32::new(0),
        })];
        let mut state = State::default();
        run_pass(&cfg, &stop, providers.as_mut_slice(), &mut state, None, 100);
        let st = state
            .providers
            .iter()
            .find(|p| p.id == ProviderId::Codex)
            .unwrap();
        assert_eq!(
            st.availability,
            Availability::DetectionFailed("collection panicked; provider isolated".into())
        );
        assert_eq!(state.backoff_until.get(&ProviderId::Codex), Some(&160));
        // disabled providers contribute nothing at all
        let cfg_off = test_cfg(false);
        let mut state2 = State::default();
        run_pass(
            &cfg_off,
            &stop,
            providers.as_mut_slice(),
            &mut state2,
            None,
            200,
        );
        assert!(state2.providers.is_empty());
    }

    #[test]
    fn worker_starts_publishes_and_stops_promptly() {
        let cfg = Arc::new(test_cfg(true));
        // interval is clamped to ≥5 s; the Stop flag must still interrupt the sleep
        cfg.interval_ms.store(600_000, Ordering::Relaxed);
        cfg.persist.store(false, Ordering::Relaxed);
        let w = start(cfg, || {});
        let t0 = std::time::Instant::now();
        while w.snapshot().generated_secs == 0 && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(w.snapshot().generated_secs > 0, "first snapshot published");
        let t1 = std::time::Instant::now();
        drop(w);
        assert!(
            t1.elapsed() < Duration::from_secs(3),
            "joined promptly ({t1:?})"
        );
    }
}
