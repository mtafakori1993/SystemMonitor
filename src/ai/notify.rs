//! Alerts: quota thresholds, low credits, budget, subscription expiry, upcoming resets,
//! authentication failures, rate limits, connectivity failures and unusual usage spikes.
//!
//! Notifications are de-duplicated by (kind, level, account) with a per-pair cooldown.
//! A threshold alert re-fires immediately when the utilization climbs to a higher level,
//! and re-arms when utilization drops back below the level. Text never contains
//! credentials; balances are shown with their currency.
use crate::ai::store::{AiConfig, AiUsage};
use crate::ai::{AuthStatus, Quota, Source};
use crate::linux::Kind;
use std::collections::BTreeMap;

/// One alert to show/notify.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub key: String,
    pub kind: Kind,
    pub title: String,
    pub text: String,
}

/// Kinds (used in dedup keys).
pub mod kinds {
    pub const QUOTA: &str = "quota";
    pub const CREDIT: &str = "credit";
    pub const BUDGET: &str = "budget";
    pub const SUBSCRIPTION: &str = "subscription";
    pub const RESET: &str = "reset";
    pub const AUTH: &str = "auth";
    pub const RATE: &str = "rate";
    pub const CONNECT: &str = "connect";
    pub const SPIKE: &str = "spike";
}

/// Evaluate the current state against the configured thresholds. Pure function of the
/// inputs so it can be unit-tested; the caller applies cooldowns.
pub fn evaluate(
    cfg: &AiConfig,
    usage: &AiUsage,
    month_estimated_usd: f64,
    week_tokens: u64,
    prev_week_tokens: u64,
) -> Vec<Alert> {
    let now = crate::linux::now_secs();
    let mut out = vec![];
    for a in cfg.accounts.iter().filter(|a| a.enabled) {
        let Some(st) = usage.latest.get(&a.id) else {
            continue;
        };
        // authentication failures
        if let AuthStatus::Rejected(m) = &st.auth {
            out.push(Alert {
                key: format!("{}/{}", kinds::AUTH, a.id),
                kind: Kind::Error,
                title: format!("{}: authentication failed", a.alias),
                text: crate::ai::net::mask(m),
            });
        }
        // connectivity failures (never synced + an error recorded)
        if let Some(err) = &st.last_error {
            if !matches!(st.auth, AuthStatus::Rejected(_)) && st.last_sync.is_none() {
                out.push(Alert {
                    key: format!("{}/{}", kinds::CONNECT, a.id),
                    kind: Kind::Warning,
                    title: format!("{}: provider unreachable", a.alias),
                    text: crate::ai::net::mask(err),
                });
            }
        }
        // quotas
        for q in &st.quotas {
            if let Some(pct) = q.pct() {
                if let Some(level) = cfg
                    .settings
                    .thresholds
                    .iter()
                    .rev()
                    .find(|t| pct >= **t as f64)
                {
                    let exhausted = pct >= 100.0;
                    out.push(Alert {
                        key: format!("{}/{}/{}", kinds::QUOTA, a.id, level),
                        kind: if exhausted || *level >= 90 {
                            Kind::Error
                        } else {
                            Kind::Warning
                        },
                        title: format!(
                            "{}: {:.0}% of {} quota used",
                            a.alias,
                            pct,
                            q.window.label()
                        ),
                        text: match q.source {
                            Source::Official => "provider-reported quota".into(),
                            Source::Local => "observed locally from the provider's logs".into(),
                            s => format!("data source: {}", s.label()),
                        },
                    });
                }
            }
            // upcoming resets (within 1 h)
            if let Some(r) = q.resets_at {
                let until = r.saturating_sub(now);
                if until > 0 && until <= 3600 && q.pct().unwrap_or(0.0) > 10.0 {
                    out.push(Alert {
                        key: format!("{}/{}", kinds::RESET, a.id),
                        kind: Kind::Info,
                        title: format!(
                            "{}: quota resets in {}",
                            a.alias,
                            crate::ai::timeutil::human_until(now, Some(r))
                        ),
                        text: q.window.label(),
                    });
                }
            }
        }
        // low credit balance
        for b in &st.balances {
            if let Some(total) = b.total {
                if total < 5.0 {
                    out.push(Alert {
                        key: format!("{}/{}", kinds::CREDIT, a.id),
                        kind: Kind::Warning,
                        title: format!("{}: low credit balance", a.alias),
                        text: format!("{:.2} {} remaining", total, b.currency),
                    });
                }
            }
        }
        // subscription expiry (within 7 days)
        if let Some(sub) = &st.subscription {
            if let Some(exp) = sub.expires_at {
                let until = exp.saturating_sub(now);
                if until <= 7 * 86_400 {
                    out.push(Alert {
                        key: format!("{}/{}", kinds::SUBSCRIPTION, a.id),
                        kind: Kind::Warning,
                        title: format!(
                            "{}: subscription expires {}",
                            a.alias,
                            crate::ai::timeutil::human_until(now, Some(exp))
                        ),
                        text: if sub.plan.is_empty() {
                            String::new()
                        } else {
                            format!("plan: {}", sub.plan)
                        },
                    });
                }
            }
        }
    }
    // monthly budget
    if cfg.settings.monthly_budget_usd > 0.0
        && month_estimated_usd > cfg.settings.monthly_budget_usd
    {
        out.push(Alert {
            key: kinds::BUDGET.into(),
            kind: Kind::Error,
            title: "monthly budget exceeded".into(),
            text: format!(
                "estimated spend {:.2} USD > budget {:.2} USD",
                month_estimated_usd, cfg.settings.monthly_budget_usd
            ),
        });
    }
    // unusual usage increase (> 2x last week and the increase is > 100k tokens)
    if prev_week_tokens > 0
        && week_tokens > prev_week_tokens * 2
        && week_tokens - prev_week_tokens > 100_000
    {
        out.push(Alert { key: kinds::SPIKE.into(), kind: Kind::Info, title: "unusual usage increase".into(), text: format!("this week's observed tokens ({week_tokens}) are more than double last week's ({prev_week_tokens})") });
    }
    out
}

/// Apply the cooldown rules: returns the alerts that should fire now, updating `state`
/// (key -> last sent ts).
pub fn apply_cooldown(
    alerts: Vec<Alert>,
    cooldown_secs: u64,
    state: &mut BTreeMap<String, u64>,
) -> Vec<Alert> {
    let now = crate::linux::now_secs();
    let mut fire = vec![];
    for a in alerts {
        let last = state.get(&a.key).copied().unwrap_or(0);
        if now.saturating_sub(last) >= cooldown_secs {
            state.insert(a.key.clone(), now);
            fire.push(a);
        }
    }
    fire
}

/// Re-arm alert keys whose condition cleared (level dropped below the threshold), so
/// the alert can fire again the next time the level is reached.
pub fn rearm(state: &mut BTreeMap<String, u64>, keys: &[String]) {
    for k in keys {
        state.remove(k);
    }
}

/// Fire desktop notifications via `notify-send` when enabled and available. Text is the
/// same sanitized alert text (no credentials by construction).
pub fn send_desktop(alerts: &[Alert]) {
    if crate::linux::which("notify-send").is_none() {
        return;
    }
    for a in alerts {
        let summary = format!("SystemMonitor — {}", a.title);
        let _ = crate::linux::run("notify-send", &[&summary, &a.text]);
    }
}

/// Last send time for a key.
pub fn last_sent(state: &BTreeMap<String, u64>, key: &str) -> Option<u64> {
    state.get(key).copied()
}

/// Helper for the CLI/GUI: quotas at/above a threshold.
pub fn quotas_above(quotas: &[Quota], threshold: f64) -> Vec<&Quota> {
    quotas
        .iter()
        .filter(|q| q.pct().map(|p| p >= threshold).unwrap_or(false))
        .collect()
}
