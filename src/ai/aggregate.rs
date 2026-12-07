//! Aggregation, filtering, distributions and forecasting over the usage history.
//!
//! Rules enforced here:
//! * Only compatible metrics are summed. Tokens are tokens; costs are **never** summed
//!   across currencies; subscription fees are tracked separately from metered spend.
//! * Reported (official) and estimated costs are kept apart everywhere.
//! * Forecasts state their assumptions and are computed from actual consumption rates.
use crate::ai::{DailyUsage, Provider, Usage, store::AiConfig, store::AiUsage, timeutil};
use std::collections::{BTreeMap, BTreeSet};

/// Filter for history-based views (GUI + CLI share the same semantics).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Filter {
    pub provider: Option<Provider>,
    pub account: Option<String>,
    pub model: Option<String>,
    pub since_day: Option<u64>,
    pub until_day: Option<u64>,
}

impl Filter {
    pub fn matches(&self, day: u64, r: &DailyUsage) -> bool {
        if let Some(p) = self.provider {
            if r.provider != p.id() {
                return false;
            }
        }
        if let Some(a) = &self.account {
            if &r.account != a {
                return false;
            }
        }
        if let Some(m) = &self.model {
            if !model_matches(&r.model, m) {
                return false;
            }
        }
        if let Some(s) = self.since_day {
            if day < s {
                return false;
            }
        }
        if let Some(u) = self.until_day {
            if day > u {
                return false;
            }
        }
        true
    }

    /// Provider/account match only (no model/day conditions) — used by quota views.
    pub fn matches_account(&self, account: &str, provider: crate::ai::Provider) -> bool {
        if let Some(p) = self.provider {
            if provider != p {
                return false;
            }
        }
        match &self.account {
            Some(a) => a == account,
            None => true,
        }
    }

    /// Parse CLI-style filters: --provider id --account id --model name --since YYYY-MM-DD --until YYYY-MM-DD.
    pub fn parse(args: &[String]) -> (Filter, Vec<String>) {
        let mut f = Filter::default();
        let mut unknown = vec![];
        let mut it = args.iter();
        while let Some(a) = it.next() {
            let mut next = || it.next().cloned();
            match a.as_str() {
                "--provider" | "-p" => {
                    let v = next();
                    match v.as_deref().and_then(Provider::from_id) {
                        Some(p) => f.provider = Some(p),
                        None => {
                            unknown.push(format!("unknown provider '{}'", v.unwrap_or_default()))
                        }
                    }
                }
                "--account" | "-a" => f.account = next(),
                "--model" | "-m" => f.model = next(),
                "--since" => match next().as_deref().and_then(timeutil::parse_day) {
                    Some(d) => f.since_day = Some(d),
                    None => unknown.push("bad --since date".into()),
                },
                "--until" => match next().as_deref().and_then(timeutil::parse_day) {
                    Some(d) => f.until_day = Some(d),
                    None => unknown.push("bad --until date".into()),
                },
                other => unknown.push(format!("unknown option '{other}'")),
            }
        }
        (f, unknown)
    }
}

/// Case-insensitive substring model match ("sonnet" matches "claude-sonnet-4-5").
pub fn model_matches(model: &str, needle: &str) -> bool {
    model.to_lowercase().contains(&needle.to_lowercase())
}

// ---------- summary ----------

/// Aggregate totals shown on the Overview tab / `--cli ai status`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub providers_connected: usize,
    pub accounts_active: usize,
    pub accounts_total: usize,
    pub models_total: usize,
    pub tokens: Usage,
    /// Reported (official) costs by currency — never merged across currencies.
    pub cost_reported: BTreeMap<String, f64>,
    /// Estimated costs (USD) from published prices.
    pub cost_estimated_usd: Option<f64>,
    /// Monthly subscription fees by currency (user-entered plan prices).
    pub subscription_monthly: BTreeMap<String, f64>,
    /// Remaining API credits by currency.
    pub credits: BTreeMap<String, f64>,
    pub approaching_limit: Vec<String>,
    pub upcoming_resets: Vec<(String, u64)>,
    pub most_used_provider: Option<String>,
    pub most_used_model: Option<String>,
}

/// Compute the summary over the filtered history.
pub fn summarize(cfg: &AiConfig, usage: &AiUsage, filter: &Filter, models_total: usize) -> Summary {
    let mut s = Summary {
        models_total,
        ..Default::default()
    };
    let mut prov_tokens: BTreeMap<String, u64> = BTreeMap::new();
    let mut model_tokens: BTreeMap<String, u64> = BTreeMap::new();
    for (day, r) in usage.rows() {
        if !filter.matches(day, &r) {
            continue;
        }
        s.tokens.add(&r.usage);
        *prov_tokens.entry(r.provider.clone()).or_default() += r.usage.total();
        if !r.model.is_empty() {
            *model_tokens.entry(r.model.clone()).or_default() += r.usage.total();
        }
        for (cur, amount) in &r.cost_reported {
            *s.cost_reported.entry(cur.clone()).or_default() += amount;
        }
        if let Some(c) = r.cost_estimated_usd {
            s.cost_estimated_usd = Some(s.cost_estimated_usd.unwrap_or(0.0) + c);
        }
    }
    s.most_used_provider = prov_tokens
        .into_iter()
        .max_by_key(|(_, v)| *v)
        .map(|(k, _)| k);
    s.most_used_model = model_tokens
        .into_iter()
        .max_by_key(|(_, v)| *v)
        .map(|(k, _)| k);

    // accounts
    s.accounts_total = cfg.accounts.len();
    for a in &cfg.accounts {
        if !a.enabled {
            continue;
        }
        s.accounts_active += 1;
        if let Some((amount, cur)) = a.subscription_price.as_ref() {
            *s.subscription_monthly.entry(cur.clone()).or_default() += *amount;
        }
        if let Some(st) = usage.latest.get(&a.id) {
            for b in &st.balances {
                if let Some(total) = b.total {
                    *s.credits.entry(b.currency.clone()).or_default() += total;
                }
            }
            for q in &st.quotas {
                if let Some(pct) = q.pct() {
                    if pct >= crate::ai::QUOTA_ORANGE {
                        s.approaching_limit.push(format!(
                            "{} — {:.0}% of {}",
                            a.alias,
                            pct,
                            q.window.label()
                        ));
                    }
                    if let Some(r) = q.resets_at {
                        s.upcoming_resets.push((a.alias.clone(), r));
                    }
                }
            }
        }
    }
    // distinct connected providers = providers with at least one ok account
    let connected: BTreeSet<Provider> = cfg
        .accounts
        .iter()
        .filter(|a| {
            a.enabled
                && usage
                    .latest
                    .get(&a.id)
                    .map(|st| st.auth.ok())
                    .unwrap_or(false)
        })
        .map(|a| a.provider)
        .collect();
    s.providers_connected = connected.len();
    s.upcoming_resets.sort_by_key(|(_, t)| *t);
    s.upcoming_resets.dedup_by(|a, b| a.0 == b.0);
    s
}

/// Total tokens per UTC day (filling gaps with 0) for the token-over-time chart.
pub fn daily_series(usage: &AiUsage, filter: &Filter, days: usize) -> Vec<(u64, f32)> {
    let today = timeutil::day_index(crate::linux::now_secs());
    let start = today.saturating_sub(days as u64 - 1);
    let mut vals: BTreeMap<u64, f32> = (start..=today).map(|d| (d, 0.0)).collect();
    for (day, r) in usage.rows() {
        if day >= start && filter.matches(day, &r) {
            *vals.entry(day).or_default() += r.usage.total() as f32;
        }
    }
    vals.into_iter().collect()
}

/// (name, value) distribution of tokens, for stacked bars.
pub fn distribution(usage: &AiUsage, filter: &Filter, by: By) -> Vec<(String, f64)> {
    let mut acc: BTreeMap<String, f64> = BTreeMap::new();
    for (day, r) in usage.rows() {
        if !filter.matches(day, &r) {
            continue;
        }
        let key = match by {
            By::Provider => r.provider.clone(),
            By::Model if r.model.is_empty() => "(unknown model)".into(),
            By::Model => r.model.clone(),
            By::Account => r.account.clone(),
            By::TokenKind => String::new(),
        };
        if by == By::TokenKind {
            *acc.entry("input".into()).or_default() += r.usage.input as f64;
            *acc.entry("cached read".into()).or_default() += r.usage.cached_read as f64;
            *acc.entry("cache write".into()).or_default() += r.usage.cache_write as f64;
            *acc.entry("output".into()).or_default() += r.usage.output as f64;
        } else {
            *acc.entry(key).or_default() += r.usage.total() as f64;
        }
    }
    let mut v: Vec<(String, f64)> = acc.into_iter().filter(|(_, v)| *v > 0.0).collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    v
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum By {
    Provider,
    Model,
    Account,
    TokenKind,
}

// ---------- costs & forecasting ----------

/// Per-million-token price set for cost estimation (USD). All fields optional: a cost
/// can only be estimated when the needed prices are known.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pricing {
    pub input: Option<f64>,
    pub cached_read: Option<f64>,
    pub cache_write: Option<f64>,
    pub output: Option<f64>,
}

/// Estimate the USD cost of a usage with a price set; None when prices are unknown
/// (shown as "estimated cost unavailable" rather than zero).
pub fn estimate_cost(u: &Usage, p: &Pricing) -> Option<f64> {
    if u.total() == 0 {
        return None;
    }
    let m = 1_000_000.0;
    let need_any = u.input > 0 || u.output > 0 || u.cached_read > 0 || u.cache_write > 0;
    if !need_any {
        return None;
    }
    let mut total = 0.0;
    let mut any = false;
    if u.input > 0 {
        total += (u.input as f64 / m) * p.input?;
        any = true;
    }
    if u.output > 0 {
        total += (u.output as f64 / m) * p.output?;
        any = true;
    }
    if u.cached_read > 0 {
        // fall back to the plain input price when cached pricing is not published
        let pc = p.cached_read.or(p.input)?;
        total += (u.cached_read as f64 / m) * pc;
        any = true;
    }
    if u.cache_write > 0 {
        // cache writes are billed like input when no separate price exists
        let pw = p.cache_write.or(p.input)?;
        total += (u.cache_write as f64 / m) * pw;
        any = true;
    }
    any.then_some(total)
}

/// Pick the price set for a model: the OpenRouter catalog entry (live prices) matched by
/// id, then by name similarity. No hardcoded price table — unknown models have no
/// estimate instead of a made-up one.
pub fn pricing_for(model: &str, catalog: &[crate::ai::ModelInfo]) -> Option<Pricing> {
    let m = catalog
        .iter()
        .find(|c| c.id == model)
        .or_else(|| catalog.iter().find(|c| model_matches(&c.id, model)))?;
    let p = Pricing {
        input: m.price_in,
        cached_read: m.price_cached,
        cache_write: None,
        output: m.price_out,
    };
    (p.input.is_some() || p.output.is_some()).then_some(p)
}

/// Forecast from the daily spend series: (projected 30-day spend, days until the budget
/// runs out, assumption text). Linear rate over the whole window; the caller decides the
/// window (14 or 30 days) and states it.
#[derive(Clone, Debug, PartialEq)]
pub struct Forecast {
    pub per_day_usd: f64,
    pub projected_30d_usd: f64,
    /// None = no budget configured or no consumption.
    pub days_until_budget: Option<f64>,
    pub basis_days: usize,
    pub assumptions: String,
}

/// `series` is (day, estimated_usd) spend per day; `budget_usd` is the monthly budget
/// in USD (0 disables the budget part).
pub fn forecast(series: &[(u64, f64)], budget_usd: f64) -> Option<Forecast> {
    if series.is_empty() {
        return None;
    }
    let total: f64 = series.iter().map(|(_, v)| *v).sum();
    let days = series.len() as f64;
    if total <= 0.0 || days < 1.0 {
        return Some(Forecast {
            per_day_usd: 0.0,
            projected_30d_usd: 0.0,
            days_until_budget: None,
            basis_days: series.len(),
            assumptions: "no estimated spend in the window yet".into(),
        });
    }
    let per_day = total / days;
    let days_until = (budget_usd > 0.0 && per_day > 0.0).then_some(budget_usd / per_day);
    Some(Forecast {
        per_day_usd: per_day,
        projected_30d_usd: per_day * 30.0,
        days_until_budget: days_until,
        basis_days: series.len(),
        assumptions: format!(
            "linear extrapolation of the last {} days (avg {:.2} USD/day); assumes unchanged usage patterns and prices; reported subscription fees not included",
            series.len(),
            per_day
        ),
    })
}

/// Daily estimated-USD series over the last `days` days (for `forecast`).
pub fn daily_estimated_cost(usage: &AiUsage, filter: &Filter, days: usize) -> Vec<(u64, f64)> {
    let today = timeutil::day_index(crate::linux::now_secs());
    let start = today.saturating_sub(days as u64 - 1);
    let mut vals: BTreeMap<u64, f64> = (start..=today).map(|d| (d, 0.0)).collect();
    for (day, r) in usage.rows() {
        if day >= start && filter.matches(day, &r) {
            *vals.entry(day).or_default() += r.cost_estimated_usd.unwrap_or(0.0);
        }
    }
    vals.into_iter().collect()
}

/// Days until a quota is exhausted at the current consumption rate.
/// `pct` utilization, `window_secs` the quota window, `observed_secs` how long the
/// observed usage ran (e.g. hours since reset). Returns None when unknown.
pub fn quota_exhaustion_eta(pct: f64, window_secs: u64, observed_secs: u64) -> Option<f64> {
    if pct <= 0.0 || observed_secs == 0 || window_secs == 0 {
        return None;
    }
    let rate_per_sec = pct / observed_secs as f64; // percent per second
    let remaining_pct = 100.0 - pct;
    if rate_per_sec <= 0.0 {
        return None;
    }
    let eta = remaining_pct / rate_per_sec;
    (eta <= window_secs as f64).then_some(eta)
}

/// Convert a USD amount for display when an explicit exchange rate exists.
/// Without a rate the amount stays USD (never invented).
pub fn convert_usd(usd: f64, target: &str, rates: &BTreeMap<String, f64>) -> (f64, String) {
    match rates.get(target) {
        Some(rate) if *rate > 0.0 => (usd * rate, target.to_string()),
        _ => (usd, "USD".into()),
    }
}
