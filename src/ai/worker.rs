//! Background refresh worker: one plain thread (see docs/ARCHITECTURE.md rules) that
//! periodically refreshes due accounts, persists daily aggregates and quota samples,
//! evaluates alerts and publishes an immutable `Arc<Snapshot>` for the GUI.
//!
//! Failure isolation: every account refresh runs inside `catch_unwind`; a failing
//! provider records its error on that account only and never stops the others or the
//! thread. Per-provider minimum refresh intervals and short per-request timeouts keep
//! the load tiny; nothing here ever sends an inference request.
use crate::ai::{
    self, Account, AccountState, DailyUsage, Provider, QuotaSample, Source, aggregate,
    api_providers, claude, codex, detect, local, net, openrouter, store, timeutil,
};
use crate::linux::{Stop, now_secs};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

/// How often a provider kind is refreshed at most (seconds), overridden per provider by
/// `settings.provider_refresh`.
pub fn base_interval(p: Provider, settings: &store::AiSettings) -> u64 {
    if let Some(v) = settings.provider_refresh.get(p.id()) {
        return *v;
    }
    match ai::provider_group(p) {
        ai::Group::Assistant | ai::Group::Local => 60,
        _ => settings.refresh_secs.max(30),
    }
}

/// One account + its live state + its cached models, as shown in the GUI.
#[derive(Clone, Debug)]
pub struct AccountView {
    pub account: Account,
    pub state: AccountState,
    pub models: Vec<ai::ModelInfo>,
}

/// Immutable snapshot published for the UI (pointer swap, no lock held across I/O).
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub accounts: Vec<AccountView>,
    pub updated: u64,
    pub detections: Vec<detect::Detection>,
    pub models: Vec<ai::ModelInfo>,
    pub last_alerts: Vec<ai::notify::Alert>,
    pub summary: aggregate::Summary,
    pub token_series: VecDeque<(u64, f32)>,
}

pub struct Worker {
    stop: Arc<Stop>,
    state: Arc<Mutex<Arc<Snapshot>>>,
    manual: Arc<Mutex<BTreeSet<String>>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Worker {
    /// Start the worker; `wake` is called after every state change to request a repaint.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> Worker {
        let wake = Arc::new(wake);
        let stop = Arc::new(Stop::default());
        let state: Arc<Mutex<Arc<Snapshot>>> = Arc::default();
        let manual: Arc<Mutex<BTreeSet<String>>> = Arc::default();
        let (s2, st2, m2, wk2) = (stop.clone(), state.clone(), manual.clone(), wake.clone());
        let mut threads = Vec::new();
        threads.push(
            std::thread::Builder::new()
                .name("ai-refresh".into())
                .spawn(move || run(s2, st2, m2, wk2))
                .expect("spawn ai-refresh"),
        );
        Worker {
            stop,
            state,
            manual,
            threads,
        }
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Request an immediate refresh (all accounts when `id` is None).
    pub fn request_refresh(&self, id: Option<&str>) {
        let mut m = self.manual.lock().unwrap_or_else(|e| e.into_inner());
        match id {
            Some(id) => {
                m.insert(id.to_string());
            }
            None => {
                m.insert("*".into());
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.trigger();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn publish(state: &Mutex<Arc<Snapshot>>, s: Snapshot) {
    *state.lock().unwrap_or_else(|e| e.into_inner()) = Arc::new(s);
}

fn file_mtime(p: &std::path::Path) -> Option<u64> {
    std::fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn run(
    stop: Arc<Stop>,
    state: Arc<Mutex<Arc<Snapshot>>>,
    manual: Arc<Mutex<BTreeSet<String>>>,
    wake: Arc<dyn Fn() + Send + Sync>,
) {
    let mut cached_cfg = store::AiConfig::load();
    let mut cfg_mtime = file_mtime(&store::ai_dir().join("ai-config.json"));
    // first cycle: detect + adopt auto accounts, then refresh everything due
    let detections = detect::scan();
    for a in detect::auto_accounts(&detections, &cached_cfg) {
        if let Err(e) = store::AiConfig::update(|c| {
            if !c.accounts.iter().any(|x| x.provider == a.provider) {
                c.accounts.push(a.clone());
            }
        }) {
            eprintln!("ai: could not save detected account: {e}");
        }
    }
    cached_cfg = store::AiConfig::load();
    let mut model_cache = store::ModelCache::load();
    let mut http_offline: Option<bool> = None;
    let mut http = net::Http::new();
    let mut alert_state = store::AiUsage::load().alert_state;
    let mut published = false;

    loop {
        // reload config when it changed on disk (the GUI edits it)
        let m = file_mtime(&store::ai_dir().join("ai-config.json"));
        if m != cfg_mtime {
            cfg_mtime = m;
            cached_cfg = store::AiConfig::load();
        }
        let offline = cached_cfg.settings.offline;
        if http_offline != Some(offline) {
            http = net::Http::new().offline(offline);
            http_offline = Some(offline);
        }
        let usage = store::AiUsage::load();
        let now = now_secs();
        let due: Vec<Account> = {
            let mut reqs = manual.lock().unwrap_or_else(|e| e.into_inner());
            let all = reqs.remove("*");
            let v: Vec<Account> = cached_cfg
                .accounts
                .iter()
                .filter(|a| a.enabled && (all || reqs.contains(&a.id)))
                .filter(|a| {
                    let last = usage.latest.get(&a.id).and_then(|st| st.last_sync);
                    let interval = base_interval(a.provider, &cached_cfg.settings);
                    all || reqs.contains(&a.id)
                        || last
                            .map(|t| now.saturating_sub(t) >= interval)
                            .unwrap_or(true)
                })
                .cloned()
                .collect();
            reqs.clear();
            v
        };

        let mut changed = false;
        // each refresh gets its own copy of the cache; persisted by put_models
        let mut model_cache_for_refresh = model_cache.clone();
        for account in due {
            if stop.is_set() {
                return;
            }
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                refresh_account(
                    &http,
                    &account,
                    &cached_cfg,
                    &mut model_cache_for_refresh,
                    usage.retention_days,
                )
            }));
            let (new_state, day_rows) = match res {
                Ok(Ok(v)) => v,
                Ok(Err(e)) => (failed_state(&account, &usage, &e), vec![]),
                Err(_) => (
                    failed_state(&account, &usage, "refresh task ended unexpectedly"),
                    vec![],
                ),
            };
            if let Err(e) = persist(&account, &new_state, &day_rows, usage.retention_days) {
                eprintln!("ai: could not persist usage: {e}");
            }
            changed = true;
            manual
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&account.id);
            wake();
            if stop.sleep(std::time::Duration::from_millis(300)) {
                return;
            }
        }

        // model catalogs: refreshed inside refresh_catalogs at most every 24 h per provider
        if !offline {
            refresh_catalogs(&http, &cached_cfg, &mut model_cache);
        }

        if changed {
            let usage = store::AiUsage::load();
            let alerts = ai::notify::evaluate(
                &cached_cfg,
                &usage,
                month_estimated(&usage),
                week_tokens(&usage, 0),
                week_tokens(&usage, 1),
            );
            let fired = ai::notify::apply_cooldown(
                alerts,
                cached_cfg.settings.alert_cooldown_secs,
                &mut alert_state,
            );
            if cached_cfg.settings.desktop_notifications {
                ai::notify::send_desktop(&fired);
            }
            if let Err(e) = store::AiUsage::update(|u| u.alert_state = alert_state.clone()) {
                eprintln!("ai: could not persist alert state: {e}");
            }
            publish_snapshot(
                &state,
                &cached_cfg,
                &usage,
                &detections,
                &model_cache_for_refresh,
                fired,
            );
            model_cache = model_cache_for_refresh;
            published = true;
            wake();
        } else if !published {
            let usage = store::AiUsage::load();
            publish_snapshot(
                &state,
                &cached_cfg,
                &usage,
                &detections,
                &model_cache,
                vec![],
            );
            published = true;
            wake();
        }

        if stop.sleep(std::time::Duration::from_secs(1)) {
            return;
        }
    }
}

/// Build the published snapshot from the current persisted state.
fn publish_snapshot(
    state: &Mutex<Arc<Snapshot>>,
    cfg: &store::AiConfig,
    usage: &store::AiUsage,
    detections: &[detect::Detection],
    cache: &store::ModelCache,
    alerts: Vec<ai::notify::Alert>,
) {
    let mut models: Vec<ai::ModelInfo> = vec![];
    for p in Provider::ALL {
        if let Some(m) = cache.any(p.id()) {
            models.extend_from_slice(m);
        }
    }
    let filter = aggregate::Filter::default();
    let summary = aggregate::summarize(cfg, usage, &filter, models.len());
    let series: VecDeque<(u64, f32)> = aggregate::daily_series(usage, &filter, 30).into();
    let accounts = cfg
        .accounts
        .iter()
        .map(|a| AccountView {
            state: usage.latest.get(&a.id).cloned().unwrap_or_default(),
            models: cache.any(a.provider.id()).unwrap_or(&[]).to_vec(),
            account: a.clone(),
        })
        .collect();
    publish(
        state,
        Snapshot {
            accounts,
            updated: now_secs(),
            detections: detections.to_vec(),
            models,
            last_alerts: alerts,
            summary,
            token_series: series,
        },
    );
}

/// The persisted state after a failed refresh: keep the previous snapshot where it
/// exists, record the (masked) error, mark the data source.
fn failed_state(account: &Account, usage: &store::AiUsage, error: &str) -> AccountState {
    let mut st = usage.latest.get(&account.id).cloned().unwrap_or_default();
    st.last_error = Some(crate::ai::net::mask(error));
    st.data_source = if st.last_sync.is_some() {
        Source::Cached
    } else {
        Source::Unavailable
    };
    st
}

/// Persist one account refresh: latest state, daily usage rows (replacing the day's rows
/// for this account), an hourly quota sample.
pub(crate) fn persist(
    account: &Account,
    state: &AccountState,
    day_rows: &[(u64, Vec<DailyUsage>)],
    retention_days: u64,
) -> Result<(), String> {
    store::AiUsage::update(|u| {
        u.latest.insert(account.id.clone(), state.clone());
        if !u.known_accounts.contains(&account.id) {
            u.known_accounts.push(account.id.clone());
        }
        u.retention_days = retention_days;
        for (day, rows) in day_rows {
            u.merge_day(*day, rows.clone());
        }
        // quota sample at most once per hour per account
        let now = now_secs();
        let has_recent = u
            .quota_samples
            .iter()
            .any(|s| s.account == account.id && now.saturating_sub(s.ts) < 3600);
        if !has_recent {
            for q in &state.quotas {
                if let Some(pct) = q.pct() {
                    u.quota_samples.push(QuotaSample {
                        account: account.id.clone(),
                        ts: now,
                        pct,
                        window: q.window,
                        resets_at: q.resets_at,
                    });
                }
            }
        }
        u.updated = now;
    })
}

/// Estimated USD spend of the running month (for budget alerts).
fn month_estimated(usage: &store::AiUsage) -> f64 {
    let filter = aggregate::Filter {
        since_day: Some(timeutil::day_index(timeutil::month_start(now_secs()))),
        ..Default::default()
    };
    aggregate::daily_estimated_cost(usage, &filter, 31)
        .iter()
        .map(|(_, v)| *v)
        .sum()
}

/// Total observed tokens for `weeks_ago` (0 = this week, 1 = last week), Monday-based.
fn week_tokens(usage: &store::AiUsage, weeks_ago: usize) -> u64 {
    let now = now_secs();
    let this_week = timeutil::week_start(now);
    let start = this_week.saturating_sub(weeks_ago as u64 * 7 * 86_400);
    let end = start + 7 * 86_400;
    usage
        .rows()
        .into_iter()
        .filter(|(day, _)| {
            *day >= timeutil::day_index(start)
                && *day < timeutil::day_index(end).min(timeutil::day_index(now) + 1)
        })
        .map(|(_, r)| r.usage.total())
        .sum()
}

/// Refresh one account. Returns the new state and the day rows to persist.
/// Errors are returned as display strings (already masked, never containing keys).
pub fn refresh_account(
    http: &net::Http,
    account: &Account,
    cfg: &store::AiConfig,
    cache: &mut store::ModelCache,
    retention_days: u64,
) -> Result<(AccountState, Vec<(u64, Vec<DailyUsage>)>), String> {
    let t0 = std::time::Instant::now();
    let mut st = AccountState {
        data_source: Source::Unavailable,
        ..Default::default()
    };
    let mut rows: Vec<(u64, Vec<DailyUsage>)> = vec![];
    let key = account.resolve_key()?;
    let now = now_secs();
    let today = timeutil::day_index(now);
    let collect = cfg.settings.local_collection;

    match account.provider {
        // ---------- coding assistants: local, provider's own files ----------
        Provider::ClaudeCode if collect => {
            let mut auth = crate::ai::AuthStatus::Unauthenticated;
            if let Ok(c) = std::fs::read_to_string(claude::claude_dir().join(".credentials.json")) {
                if let Some(exp) = claude::parse_credentials_expiry(&c) {
                    auth = if exp < now {
                        crate::ai::AuthStatus::Rejected(
                            "OAuth token expired; run `claude` to log in again".into(),
                        )
                    } else {
                        crate::ai::AuthStatus::Detected
                    };
                }
            }
            if let Ok(c) = std::fs::read_to_string(crate::linux::home().join(".claude.json")) {
                let (a, _email, _org) = claude::parse_claude_json(&c);
                if auth == crate::ai::AuthStatus::Unauthenticated {
                    auth = a;
                }
            }
            st.auth = auth;
            for (day, per_model) in claude::collect_usage(&claude::claude_dir(), retention_days) {
                let mut v = vec![];
                for r in per_model {
                    let mut du = DailyUsage {
                        account: account.id.clone(),
                        provider: account.provider.id().into(),
                        model: r.model.clone(),
                        usage: r.usage,
                        source: Source::Local,
                        ..Default::default()
                    };
                    if let Some(c) = r.cost_usd {
                        du.cost_reported.insert("USD".into(), c);
                    }
                    du.cost_estimated_usd = estimate_row(&du, cache);
                    v.push(du);
                }
                if !v.is_empty() {
                    rows.push((day, v));
                }
            }
            st.data_source = Source::Local;
        }
        Provider::Codex if collect => {
            let dir = codex::codex_dir();
            let auth = std::fs::read_to_string(dir.join("auth.json"))
                .map_err(|e| format!("cannot read the Codex auth file: {e}"))?;
            let (auth_status, sub) = codex::parse_auth(&auth);
            st.auth = auth_status;
            st.subscription = sub;
            let (limits, fallback_model) = codex::latest_rate_limits(&dir, "");
            st.quotas = limits;
            for (day, per_model) in codex::collect_usage(
                &dir.join("sessions"),
                retention_days,
                fallback_model.as_deref().unwrap_or(""),
            ) {
                let mut v = vec![];
                for (m, u) in per_model {
                    let mut du = DailyUsage {
                        account: account.id.clone(),
                        provider: account.provider.id().into(),
                        model: m,
                        usage: u,
                        source: Source::Local,
                        ..Default::default()
                    };
                    du.cost_estimated_usd = estimate_row(&du, cache);
                    v.push(du);
                }
                if !v.is_empty() {
                    rows.push((day, v));
                }
            }
            st.data_source = Source::Local;
        }
        Provider::ZaiPlan | Provider::Copilot => {
            // detection only: plan quota lives in the provider console; Copilot has no
            // documented per-seat usage API
            st.auth = crate::ai::AuthStatus::Detected;
            st.data_source = Source::Local;
        }

        // ---------- API providers ----------
        Provider::OpenRouter => {
            let Some(k) = key.as_deref() else {
                return Err("no API key configured (edit the account to add one)".into());
            };
            let info = openrouter::key_info(http, k).map_err(err_s)?;
            let credits = openrouter::credits(http, k).ok();
            let (quotas, balances) = openrouter::quotas(&info, credits);
            st.quotas = quotas;
            st.balances = balances;
            st.auth = crate::ai::AuthStatus::Authenticated;
            st.data_source = Source::Official;
        }
        Provider::OpenaiApi => {
            let Some(k) = key.as_deref() else {
                return Err("no API key configured (edit the account to add one)".into());
            };
            let sp = api_providers::spec(Provider::OpenaiApi).unwrap();
            let m = api_providers::discover_models(http, &sp, Some(k)).map_err(err_s)?;
            st.model_count = Some(m.len());
            put_models(cache, Provider::OpenaiApi, m);
            st.auth = crate::ai::AuthStatus::Authenticated;
            // documented Usage API (needs usage scope; a 403 keeps tokens Unavailable)
            match api_providers::openai_usage(http, k, now.saturating_sub(30 * 86_400), now) {
                Ok(usage_rows) => {
                    let mut by_day: BTreeMap<u64, Vec<DailyUsage>> = BTreeMap::new();
                    for r in usage_rows {
                        let mut du = DailyUsage {
                            account: account.id.clone(),
                            provider: account.provider.id().into(),
                            model: r.model.clone(),
                            usage: r.usage,
                            source: Source::Official,
                            ..Default::default()
                        };
                        du.cost_reported = r.cost;
                        du.cost_estimated_usd = estimate_row(&du, cache);
                        by_day.entry(r.day).or_default().push(du);
                    }
                    for (day, v) in by_day {
                        rows.push((day, v));
                    }
                    st.data_source = Source::Official;
                }
                Err(e) => {
                    st.last_error = Some(format!(
                        "usage API unavailable: {}",
                        crate::ai::net::mask(&e.to_string())
                    ));
                    st.data_source = Source::Official;
                }
            }
        }
        Provider::AnthropicApi => {
            let Some(k) = key.as_deref() else {
                return Err("no API key configured (edit the account to add one)".into());
            };
            st.auth = crate::ai::AuthStatus::Authenticated;
            if k.starts_with("sk-ant-admin") {
                // Admin API key: documented usage report (tokens + costUSD)
                let report = claude::usage_report(http, k, now.saturating_sub(30 * 86_400), now)
                    .map_err(err_s)?;
                let mut by_day: BTreeMap<u64, Vec<DailyUsage>> = BTreeMap::new();
                for r in report {
                    let mut du = DailyUsage {
                        account: account.id.clone(),
                        provider: account.provider.id().into(),
                        model: r.model.clone(),
                        usage: r.usage,
                        source: Source::Official,
                        ..Default::default()
                    };
                    if let Some(c) = r.cost_usd {
                        du.cost_reported.insert("USD".into(), c);
                    }
                    du.cost_estimated_usd = estimate_row(&du, cache);
                    by_day.entry(r.day).or_default().push(du);
                }
                for (day, v) in by_day {
                    rows.push((day, v));
                }
                st.data_source = Source::Official;
            } else {
                let sp = api_providers::spec(Provider::AnthropicApi).unwrap();
                let m = api_providers::discover_models(http, &sp, Some(k)).map_err(err_s)?;
                st.model_count = Some(m.len());
                put_models(cache, Provider::AnthropicApi, m);
                st.data_source = Source::Official;
            }
        }
        Provider::DeepSeek => {
            let Some(k) = key.as_deref() else {
                return Err("no API key configured (edit the account to add one)".into());
            };
            let sp = api_providers::spec(Provider::DeepSeek).unwrap();
            let m = api_providers::discover_models(http, &sp, Some(k)).map_err(err_s)?;
            st.model_count = Some(m.len());
            put_models(cache, Provider::DeepSeek, m);
            st.balances = api_providers::deepseek_balance(http, k).map_err(err_s)?;
            st.auth = crate::ai::AuthStatus::Authenticated;
            st.data_source = Source::Official;
        }
        Provider::HuggingFace => {
            let Some(k) = key.as_deref() else {
                return Err("no token configured (edit the account to add one)".into());
            };
            let (name, _ty) = api_providers::hf_whoami(http, k).map_err(err_s)?;
            st.auth = if name.is_empty() {
                crate::ai::AuthStatus::Rejected("empty whoami response".into())
            } else {
                crate::ai::AuthStatus::Authenticated
            };
            let sp = api_providers::spec(Provider::HuggingFace).unwrap();
            if let Ok(m) = api_providers::discover_models(http, &sp, Some(k)) {
                st.model_count = Some(m.len());
                put_models(cache, Provider::HuggingFace, m);
            }
            st.data_source = Source::Official;
        }
        p if api_providers::spec(p).is_some() => {
            // catalog-only providers (xAI, Mistral, Groq, Together, Fireworks, Cerebras,
            // NVIDIA, Moonshot, MiniMax, Gemini, Z.AI); Together's catalog is public
            let sp = api_providers::spec(p).unwrap();
            let k = key.as_deref();
            if k.is_none() && !sp.public_models {
                return Err("no API key configured (edit the account to add one)".into());
            }
            let m = api_providers::discover_models(http, &sp, k).map_err(err_s)?;
            st.model_count = Some(m.len());
            put_models(cache, p, m);
            st.auth = crate::ai::AuthStatus::Authenticated;
            st.data_source = Source::Official;
        }
        Provider::Custom => {
            let base = account.base_url.clone().unwrap_or_default();
            if base.is_empty() {
                return Err("no base URL configured (edit the account to add one)".into());
            }
            let m = api_providers::discover_models_at(
                http,
                &base,
                api_providers::Auth::Bearer,
                key.as_deref(),
            )
            .map_err(err_s)?;
            st.model_count = Some(m.len());
            put_models(cache, Provider::Custom, m);
            st.auth = crate::ai::AuthStatus::Authenticated;
            st.data_source = Source::Official;
        }
        // ---------- local servers ----------
        p if ai::provider_group(p) == ai::Group::Local => {
            let base = account
                .base_url
                .clone()
                .unwrap_or_else(|| local::default_url(p).to_string());
            let probe = local::probe(http, p, &base).map_err(err_s)?;
            st.auth = probe.status;
            st.model_count = Some(probe.models.len());
            put_models(cache, p, probe.models);
            if let Some((reqs, per_model)) = probe.vllm {
                st.quotas.push(crate::ai::Quota {
                    name: "requests since server start".into(),
                    kind: crate::ai::LimitKind::Requests,
                    window: crate::ai::Window::None,
                    used_pct: None,
                    limit: Some(reqs as f64),
                    remaining: None,
                    resets_at: None,
                    source: Source::Local,
                    model: String::new(),
                });
                let mut v = vec![];
                for (m, (inp, outp)) in per_model {
                    v.push(DailyUsage {
                        account: account.id.clone(),
                        provider: p.id().into(),
                        model: m,
                        usage: crate::ai::Usage {
                            input: inp,
                            output: outp,
                            ..Default::default()
                        },
                        source: Source::Local,
                        ..Default::default()
                    });
                }
                if !v.is_empty() {
                    rows.push((today, v));
                }
            }
            st.data_source = Source::Local;
        }

        other => {
            return Err(format!(
                "provider '{}' has no refresh collector",
                other.id()
            ));
        }
    }

    st.last_sync = Some(now);
    st.latency_ms = Some(t0.elapsed().as_millis() as u64);
    Ok((st, rows))
}

/// Update the in-memory cache and persist it (atomic; small file).
fn put_models(cache: &mut store::ModelCache, p: Provider, models: Vec<ai::ModelInfo>) {
    cache.put(p.id(), models);
    if let Err(e) = cache.save() {
        eprintln!("ai: could not save the model cache: {e}");
    }
}

/// Refresh stale model catalogs (openrouter first — it carries live pricing used for
/// cost estimates). At most every 24 h per provider; failures keep the previous cache.
pub fn refresh_catalogs(http: &net::Http, cfg: &store::AiConfig, cache: &mut store::ModelCache) {
    const CATALOG_TTL: u64 = 24 * 3600;
    let now = now_secs();
    let mut providers: Vec<Provider> = vec![Provider::OpenRouter];
    for a in &cfg.accounts {
        if api_providers::spec(a.provider).is_some() && !providers.contains(&a.provider) {
            providers.push(a.provider);
        }
    }
    for p in providers {
        let fresh = cache.get(p.id(), CATALOG_TTL).is_some();
        if fresh {
            continue;
        }
        let res = if p == Provider::OpenRouter {
            openrouter::models(http).map(|m| (m.len(), m))
        } else if let Some(sp) = api_providers::spec(p) {
            let key = cfg
                .accounts
                .iter()
                .find(|a| a.provider == p)
                .and_then(|a| a.resolve_key().ok().flatten());
            api_providers::discover_models(http, &sp, key.as_deref()).map(|m| (m.len(), m))
        } else {
            continue;
        };
        match res {
            Ok((n, m)) if n > 0 => {
                put_models(cache, p, m);
            }
            Ok(_) => {}
            Err(e) => {
                // not an account error; the cache keeps serving (possibly empty)
                let _ = e;
            }
        }
    }
    let _ = now;
}

fn err_s(e: net::Error) -> String {
    e.to_string()
}

/// Estimate a row's cost from the cached catalog (live prices) or the user's
/// "pricing" entries in ai-models.json; None when no price is known.
fn estimate_row(du: &DailyUsage, cache: &store::ModelCache) -> Option<f64> {
    let catalog = cache.any("openrouter").unwrap_or(&[]).to_vec();
    let mut pricing = aggregate::pricing_for(&du.model, &catalog);
    if pricing.is_none() {
        pricing = aggregate::pricing_for(&du.model, cache.any("pricing").unwrap_or(&[]));
    }
    aggregate::estimate_cost(&du.usage, &pricing?)
}

/// One-shot refresh used by the CLI: refresh the given accounts (or all enabled) and
/// persist results. Returns (ok, failed) counts.
pub fn refresh_once(
    http: &net::Http,
    cfg: &store::AiConfig,
    ids: Option<&[String]>,
) -> (usize, usize) {
    let mut cache = store::ModelCache::load();
    let retention = cfg.settings.retention_days;
    let mut ok = 0;
    let mut failed = 0;
    for account in &cfg.accounts {
        if !account.enabled {
            continue;
        }
        if let Some(ids) = ids {
            if !ids.is_empty()
                && !ids
                    .iter()
                    .any(|i| i == &account.id || i == &account.alias || i == &account.provider.id())
            {
                continue;
            }
        }
        let a2 = account.clone();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            refresh_account(http, &a2, cfg, &mut cache, retention)
        }));
        match res {
            Ok(Ok((state, rows))) => match persist(&a2, &state, &rows, retention) {
                Ok(()) => ok += 1,
                Err(e) => {
                    eprintln!("{}: persist failed: {e}", a2.alias);
                    failed += 1;
                }
            },
            Ok(Err(e)) => {
                eprintln!("{}: {e}", a2.alias);
                let st = failed_state(&a2, &store::AiUsage::load(), &e);
                let _ = persist(&a2, &st, &[], retention);
                failed += 1;
            }
            Err(_) => {
                eprintln!("{}: refresh task ended unexpectedly", a2.alias);
                failed += 1;
            }
        }
    }
    (ok, failed)
}
