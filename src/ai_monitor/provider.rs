//! Provider abstraction: the seam between provider-specific data collection and the
//! normalized core. Adding a provider means implementing this trait plus an entry in
//! `registry::defaults()` — nothing in the core architecture changes.
use super::models::*;
use std::sync::Arc;

/// Per-pass collection environment.
#[derive(Clone, Debug)]
pub struct CollectEnv {
    pub now: u64,
    /// Retention window in days (historical ingestion is bounded by it).
    pub retention_days: u32,
    /// Include verbose per-source diagnostics.
    pub verbose: bool,
    /// One shared /proc walk per pass; providers classify their own processes from it.
    pub scan: Arc<crate::ai_monitor::processes::ProcScan>,
}

/// Everything one provider contributes in a single collection pass.
/// Providers push only records backed by verified sources.
#[derive(Clone, Debug, Default)]
pub struct Collected {
    pub status: Option<ProviderStatus>,
    pub sessions: Vec<AgentSession>,
    pub events: Vec<AgentEvent>,
    pub tool_calls: Vec<ToolInvocation>,
    pub failures: Vec<FailureRecord>,
    pub traces: Vec<ExecutionTrace>,
    pub rate_limits: Vec<RateLimitSnapshot>,
    pub processes: Vec<AgentProcess>,
    pub usage_point: Option<UsagePoint>,
    pub totals: Option<UsageTotals>,
}

/// The common provider interface (identity, discovery, collection, onboarding).
pub trait Provider: Send + Sync {
    fn id(&self) -> ProviderId;
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn docs_url(&self) -> &'static str;
    /// Install/auth/config guidance, installation commands and prerequisites.
    fn onboarding(&self) -> Onboarding;
    /// (Re-)detect installation, version, availability and capabilities.
    fn discover(&mut self) -> ProviderStatus;
    /// One bounded, fault-tolerant collection pass. Failures are reported inside
    /// the returned status/diagnostics, never propagated as panics or errors.
    fn collect(&mut self, env: &CollectEnv) -> Collected;
    /// Ask for a fresh discovery on the next pass (GUI "Refresh Detection").
    fn request_refresh(&mut self);
}
