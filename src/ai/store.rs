//! AI module persistence: `ai-config.json` (accounts + settings), `ai-usage.json`
//! (bounded daily aggregates, quota samples, latest account snapshots, alert state),
//! `ai-models.json` (model catalog cache) and `ai-benchmarks.json` (user-supplied).
//!
//! Stored through the crate's standard `store` (atomic writes, 0600, flock, schema
//! versioning, migration backups, corruption recovery). Credentials never appear here:
//! API keys live in the Secret Service (GNOME Keyring & co.) under the `ai-account`
//! kind; when no Secret Service is available the key is kept in memory for the session
//! only and `account.session_key` marks that (it is skipped when serializing).
use crate::store::{self, Spec};
use crate::{ai, linux};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const CONFIG_SPEC: Spec<AiConfig> = Spec {
    file: "ai-config.json",
    version: 1,
    migrate: store::no_migration,
    validate: validate_config,
};
pub const USAGE_SPEC: Spec<AiUsage> = Spec {
    file: "ai-usage.json",
    version: 1,
    migrate: store::no_migration,
    validate: validate_usage,
};
pub const MODELS_SPEC: Spec<ModelCache> = Spec {
    file: "ai-models.json",
    version: 1,
    migrate: store::no_migration,
    validate: |_| vec![],
};

fn validate_config(c: &mut AiConfig) -> Vec<String> {
    let mut notes = vec![];
    let iv = c.settings.refresh_secs.clamp(30, 86_400);
    if iv != c.settings.refresh_secs {
        notes.push("refresh interval out of range, clamped".into());
        c.settings.refresh_secs = iv;
    }
    let keep = c.settings.retention_days.clamp(30, 3650);
    if keep != c.settings.retention_days {
        notes.push("retention out of range, clamped".into());
        c.settings.retention_days = keep;
    }
    if c.settings.thresholds.is_empty() {
        c.settings.thresholds = vec![50, 75, 90, 100];
    }
    c.settings.thresholds.sort_unstable();
    c.settings.thresholds.dedup();
    // drop duplicate accounts, keep order
    let n = c.accounts.len();
    let mut seen = std::collections::BTreeSet::new();
    c.accounts.retain(|a| seen.insert(a.id.clone()));
    if c.accounts.len() != n {
        notes.push("duplicate accounts removed".into());
    }
    // session-only keys must never be written; skipped by skip_serializing_if, but this
    // protects against a future field rename accidentally persisting them.
    for a in &mut c.accounts {
        a.session_key = None;
    }
    notes
}

fn validate_usage(u: &mut AiUsage) -> Vec<String> {
    let mut notes = vec![];
    let retention = if u.retention_days == 0 {
        400
    } else {
        u.retention_days
    };
    let cutoff = ai::timeutil::day_index(linux::now_secs()).saturating_sub(retention);
    let before = u.days.len();
    u.days.retain(|d, _| *d >= cutoff);
    if u.days.len() != before {
        notes.push(format!(
            "dropped {} days outside the retention window",
            before - u.days.len()
        ));
    }
    let cutoff_ts = linux::now_secs().saturating_sub(90 * 86_400);
    u.quota_samples.retain(|s| s.ts >= cutoff_ts);
    if u.quota_samples.len() > 5000 {
        let drop = u.quota_samples.len() - 5000;
        u.quota_samples.drain(..drop);
    }
    notes
}

// ---------- ai-config.json ----------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AiSettings {
    /// Seconds between automatic background refreshes.
    pub refresh_secs: u64,
    /// Offline mode: no provider network calls; cached data only.
    pub offline: bool,
    /// Collect local usage from the providers' own files/logs (can be turned off).
    pub local_collection: bool,
    /// Desktop notifications (notify-send) in addition to in-app alerts.
    pub desktop_notifications: bool,
    /// Alert thresholds in percent, ascending.
    pub thresholds: Vec<u64>,
    /// Cooldown per alert kind + account, seconds.
    pub alert_cooldown_secs: u64,
    /// History retention in days.
    pub retention_days: u64,
    /// Preferred currency for estimated costs (estimates are computed in USD and shown
    /// converted only when an explicit exchange rate is configured here).
    pub display_currency: String,
    /// Explicit exchange rates to USD (e.g. "EUR": 1.08) used for display conversion only.
    pub exchange_rates: BTreeMap<String, f64>,
    /// Per-provider refresh overrides (provider id -> seconds).
    pub provider_refresh: BTreeMap<String, u64>,
    /// Monthly budget total in USD for the budget alerts (0 = disabled).
    pub monthly_budget_usd: f64,
}

impl Default for AiSettings {
    fn default() -> Self {
        AiSettings {
            refresh_secs: 300,
            offline: false,
            local_collection: true,
            desktop_notifications: false,
            thresholds: vec![50, 75, 90, 100],
            alert_cooldown_secs: 6 * 3600,
            retention_days: 400,
            display_currency: "USD".into(),
            exchange_rates: BTreeMap::new(),
            provider_refresh: BTreeMap::new(),
            monthly_budget_usd: 0.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AiConfig {
    pub settings: AiSettings,
    pub accounts: Vec<ai::Account>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiConfigDoc {
    #[serde(flatten)]
    pub config: AiConfig,
}

impl AiConfig {
    pub fn load() -> AiConfig {
        let l = store::load(&ai_dir(), &CONFIG_SPEC);
        for n in &l.notes {
            eprintln!("ai-config: {n}");
        }
        if l.read_only {
            eprintln!("ai-config: file written by a newer version; changes are not saved");
        }
        l.value
    }

    pub fn save(&self) -> Result<(), String> {
        store::save(&ai_dir(), &CONFIG_SPEC, self)
    }

    pub fn update(f: impl FnOnce(&mut AiConfig)) -> Result<(), String> {
        store::update(&ai_dir(), &CONFIG_SPEC, |d: &mut AiConfig| f(d))
    }

    pub fn account(&self, id: &str) -> Option<&ai::Account> {
        self.accounts.iter().find(|a| a.id == id)
    }
}

// ---------- ai-usage.json ----------

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AiUsage {
    /// day index -> usage rows for that day (bounded by retention_days)
    pub days: BTreeMap<u64, Vec<ai::DailyUsage>>,
    /// account id -> latest provider snapshot (status, quotas, balances)
    pub latest: BTreeMap<String, ai::AccountState>,
    /// quota utilization samples for trends/heatmaps
    pub quota_samples: Vec<ai::QuotaSample>,
    /// alert dedup state: key -> last sent ts
    pub alert_state: BTreeMap<String, u64>,
    /// account ids this file has seen (guards latest against orphans)
    pub known_accounts: Vec<String>,
    pub retention_days: u64,
    pub updated: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AiUsageDoc {
    #[serde(flatten)]
    pub usage: AiUsage,
}

impl AiUsage {
    pub fn load() -> AiUsage {
        let l = store::load(&ai_dir(), &USAGE_SPEC);
        for n in &l.notes {
            eprintln!("ai-usage: {n}");
        }
        l.value
    }

    pub fn save(&self) -> Result<(), String> {
        store::save(&ai_dir(), &USAGE_SPEC, self)
    }

    /// Read-modify-write under the store lock.
    pub fn update(f: impl FnOnce(&mut AiUsage)) -> Result<(), String> {
        store::update(&ai_dir(), &USAGE_SPEC, |d: &mut AiUsage| f(d))
    }

    /// All daily rows flattened (for aggregation/exports).
    pub fn rows(&self) -> Vec<(u64, ai::DailyUsage)> {
        let mut v = vec![];
        for (d, rows) in &self.days {
            for r in rows {
                v.push((*d, r.clone()));
            }
        }
        v
    }

    /// Merge one day's usage, replacing rows of the same (account, model) — a re-read of
    /// local logs replaces instead of accumulating, so nothing is ever double-counted.
    pub fn merge_day(&mut self, day: u64, rows: Vec<ai::DailyUsage>) {
        let entry = self.days.entry(day).or_default();
        for r in rows {
            if let Some(e) = entry
                .iter_mut()
                .find(|e| e.account == r.account && e.model == r.model)
            {
                e.usage = r.usage;
                e.cost_reported = r.cost_reported.clone();
                e.cost_estimated_usd = r.cost_estimated_usd;
                e.source = r.source;
            } else {
                entry.push(r);
            }
        }
        if entry.is_empty() {
            self.days.remove(&day);
        }
    }
}

// ---------- ai-models.json (catalog cache) ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelCache {
    /// provider id -> (fetched ts, models)
    pub catalog: BTreeMap<String, (u64, Vec<ai::ModelInfo>)>,
}

impl ModelCache {
    pub fn load() -> ModelCache {
        store::load(&ai_dir(), &MODELS_SPEC).value
    }

    pub fn save(&self) -> Result<(), String> {
        store::save(&ai_dir(), &MODELS_SPEC, self)
    }

    /// Fresh entry only.
    pub fn get(&self, provider: &str, max_age_secs: u64) -> Option<&[ai::ModelInfo]> {
        let (ts, models) = self.catalog.get(provider)?;
        (linux::now_secs().saturating_sub(*ts) <= max_age_secs).then_some(models.as_slice())
    }

    pub fn put(&mut self, provider: &str, models: Vec<ai::ModelInfo>) {
        self.catalog
            .insert(provider.into(), (linux::now_secs(), models));
    }

    /// Newest entry regardless of age (for offline use).
    pub fn any(&self, provider: &str) -> Option<&[ai::ModelInfo]> {
        self.catalog.get(provider).map(|(_, m)| m.as_slice())
    }
}

// ---------- directory & secrets ----------

/// AI data directory under the app config dir.
pub fn ai_dir() -> PathBuf {
    linux::app_dir()
}

/// Secret Service kind used for provider credentials.
const SECRET_KIND: &str = "ai-account";

/// Store a credential in the Secret Service. Returns Err when no Secret Service exists.
pub fn secret_store(account_id: &str, secret: &str) -> Result<(), String> {
    linux::block_on(crate::secrets::store(
        SECRET_KIND,
        account_id,
        &format!("SystemMonitor AI — {account_id}"),
        secret,
    ))
}

/// Look up a stored credential.
pub fn secret_lookup(account_id: &str) -> Result<Option<String>, String> {
    linux::block_on(crate::secrets::lookup(SECRET_KIND, account_id))
}

/// Delete a stored credential (account removal).
pub fn secret_delete(account_id: &str) -> Result<(), String> {
    linux::block_on(crate::secrets::delete(SECRET_KIND, account_id))
}

/// Resolve the credential for an account: session key first, then the Secret Service.
/// The Ok(None) case means "no credential" (local-only accounts).
pub fn secret_resolve(account: &ai::Account) -> Result<Option<String>, String> {
    if let Some(k) = &account.session_key {
        return Ok(Some(k.clone()));
    }
    if account.secret_ref.is_some() {
        return secret_lookup(&account.id);
    }
    Ok(None)
}

// ---------- exports ----------

/// CSV header of the usage export (non-sensitive).
const CSV_HEADER: &str = "date,provider,account,model,input_tokens,cached_read_tokens,cache_write_tokens,output_tokens,reasoning_tokens,total_tokens,requests,cost_reported,cost_reported_currency,cost_estimated_usd,source";

fn csv_escape(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Export the usage history as CSV (never contains credentials or prompt content).
pub fn export_csv(usage: &AiUsage, filter: &dyn Fn(&(u64, &ai::DailyUsage)) -> bool) -> String {
    let mut out = format!("{CSV_HEADER}\n");
    for (day, r) in usage.rows() {
        if !filter(&(day, &r)) {
            continue;
        }
        let (cur, amt) = r
            .cost_reported
            .iter()
            .next()
            .map(|(c, a)| (c.clone(), Some(*a)))
            .unwrap_or(("".into(), None));
        let line = [
            ai::timeutil::fmt_day(day),
            r.provider.clone(),
            csv_escape(&r.account),
            csv_escape(&r.model),
            r.usage.input.to_string(),
            r.usage.cached_read.to_string(),
            r.usage.cache_write.to_string(),
            r.usage.output.to_string(),
            r.usage.reasoning.to_string(),
            r.usage.total().to_string(),
            r.usage.requests.to_string(),
            amt.map(|a| format!("{a:.4}")).unwrap_or_default(),
            cur,
            r.cost_estimated_usd
                .map(|c| format!("{c:.4}"))
                .unwrap_or_default(),
            r.source.label().into(),
        ];
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

/// Export as pretty JSON (usage + account snapshots, no credentials).
pub fn export_json(cfg: &AiConfig, usage: &AiUsage) -> String {
    let accounts: Vec<serde_json::Value> = cfg
        .accounts
        .iter()
        .map(|a| {
            serde_json::json!({
                "id": a.id, "provider": a.provider.id(), "alias": a.alias, "enabled": a.enabled,
                "manual": a.manual, "base_url": a.base_url, "currency": a.currency,
                "subscription_price": a.subscription_price,
                "state": usage.latest.get(&a.id),
            })
        })
        .collect();
    let days: serde_json::Map<String, serde_json::Value> = usage
        .days
        .iter()
        .map(|(d, rows)| {
            (
                ai::timeutil::fmt_day(*d),
                serde_json::to_value(rows).unwrap_or_default(),
            )
        })
        .collect();
    let v = serde_json::json!({
        "schema_version": 1,
        "exported_at": ai::timeutil::fmt_iso(linux::now_secs()),
        "settings": {"display_currency": cfg.settings.display_currency, "retention_days": cfg.settings.retention_days},
        "accounts": accounts,
        "usage_days": days,
        "quota_samples": usage.quota_samples,
    });
    serde_json::to_string_pretty(&v).unwrap_or_default()
}

/// Write an export file into the app dir (0600) and return its path.
pub fn write_export(name: &str, content: &str) -> Result<PathBuf, String> {
    let path = ai_dir().join(name);
    linux::write_atomic(&path, content, 0o600)?;
    Ok(path)
}
