//! Normalized, provider-independent domain model for AI Monitor.
//!
//! Everything the GUI and CLI consume flows through these types; provider-specific
//! records are parsed into them inside `providers/`. Missing information stays
//! `None`/unknown and never becomes zero or success.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Schema version of the normalized records written to local history.
pub const SCHEMA_VERSION: u32 = 1;

/// Identity of a monitored agent provider (the agent product, not the upstream model vendor).
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    #[default]
    Codex,
    OpenCode,
}

impl ProviderId {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderId::Codex => "codex",
            ProviderId::OpenCode => "opencode",
        }
    }
    /// Human-readable provider name (used for pre-discovery placeholders).
    pub fn display_name(self) -> &'static str {
        match self {
            ProviderId::Codex => "OpenAI Codex",
            ProviderId::OpenCode => "OpenCode",
        }
    }
    pub fn parse(s: &str) -> Option<ProviderId> {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" => Some(ProviderId::Codex),
            "opencode" => Some(ProviderId::OpenCode),
            _ => None,
        }
    }
}

/// Whether a capability is backed by a verified source, expected but absent right now,
/// or not exposed by the provider at all. Never simulated.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Support {
    #[default]
    /// A verified data source currently provides it.
    Available,
    /// The provider exposes it, but nothing usable was found in this pass.
    Unavailable,
    /// No verified source exists; shown as explicitly unsupported.
    Unsupported,
}

/// Provider lifecycle states (installation is not inferred from auth or config problems).
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    DetectionInProgress,
    NotInstalled,
    /// A binary exists outside PATH.
    InstalledNotInPath,
    Available,
    NotAuthenticated,
    PermissionDenied(String),
    ExecutionFailed(String),
    Misconfigured(String),
    UnsupportedVersion(String),
    DetectionFailed(String),
    /// Installed, authenticated and currently has live processes.
    Running,
}

impl Availability {
    pub fn usable(&self) -> bool {
        matches!(self, Availability::Available | Availability::Running)
    }
    /// Classify a failed `--version` probe: a permission problem is never reported
    /// as a missing installation (Section 22.1), and any other execution failure
    /// gets its own explicit state instead of silently degrading to "unknown".
    pub fn from_exec_error(msg: String) -> Availability {
        if msg.contains("Permission denied") || msg.contains("os error 13") {
            Availability::PermissionDenied(msg)
        } else {
            Availability::ExecutionFailed(msg)
        }
    }
    pub fn label(&self) -> &'static str {
        match self {
            Availability::DetectionInProgress => "Detection in progress",
            Availability::NotInstalled => "Not installed",
            Availability::InstalledNotInPath => "Installed, not in PATH",
            Availability::Available => "Available",
            Availability::NotAuthenticated => "Installed, not authenticated",
            Availability::PermissionDenied(_) => "Permission denied",
            Availability::ExecutionFailed(_) => "Execution failed",
            Availability::Misconfigured(_) => "Installed, misconfigured",
            Availability::UnsupportedVersion(_) => "Unsupported version",
            Availability::DetectionFailed(_) => "Detection failed",
            Availability::Running => "Running",
        }
    }
}

/// Token accounting; every field is optional so unknown stays unknown.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub cached_input: Option<u64>,
    pub cache_write: Option<u64>,
    pub reasoning: Option<u64>,
    pub total: Option<u64>,
}

impl TokenUsage {
    /// Element-wise sum that keeps `None` when both sides are unknown.
    pub fn add(self, o: TokenUsage) -> TokenUsage {
        let f = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (None, None) => None,
            (a, b) => Some(a.unwrap_or(0).saturating_add(b.unwrap_or(0))),
        };
        TokenUsage {
            input: f(self.input, o.input),
            output: f(self.output, o.output),
            cached_input: f(self.cached_input, o.cached_input),
            cache_write: f(self.cache_write, o.cache_write),
            reasoning: f(self.reasoning, o.reasoning),
            total: f(self.total, o.total),
        }
    }
}

/// How a monetary figure came to be. Subscription allowance is never converted to money.
/// Phase 1 anchors the normalized model for AgentOps economics (CPST/TCPS arrive in a
/// later phase once task-success evidence exists).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostBasis {
    /// Reported by the provider itself (e.g. OpenCode's per-session cost field).
    Measured,
    /// Computed here from usage and user-configured prices.
    Estimated,
    /// No verified source; explicitly not computed.
    Unsupported,
}

#[allow(dead_code)]
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CostRecord {
    pub provider: ProviderId,
    pub session_id: Option<String>,
    pub amount: Option<f64>,
    pub currency: String,
    pub basis: CostBasis,
}

/// Confirmed session states come from provider records; inferred states are labelled.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    #[default]
    Unknown,
    /// Live process matched to the session (confirmed by the provider).
    Running,
    /// Provider marked it complete (confirmed).
    Completed,
    /// Ended without a completion record (confirmed by record shape).
    Interrupted,
    /// No terminal record; inferred from last-activity recency.
    InferredActive,
    InferredIdle,
    Archived,
}

/// One observed agent session (a provider conversation thread — not a task, not a process).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct AgentSession {
    pub provider: ProviderId,
    pub id: String,
    /// Human-visible session name (provider-supplied metadata, not prompt content).
    pub title: Option<String>,
    /// Workspace directory the session ran in.
    pub cwd: Option<String>,
    /// Project identifier when the provider groups sessions (OpenCode project id).
    pub project_id: Option<String>,
    /// Model id, when known.
    pub model: Option<String>,
    /// Upstream model vendor (OpenCode multi-provider), distinct from `provider`.
    pub upstream_provider: Option<String>,
    /// Named agent/subagent inside the provider (OpenCode "build"/"plan", …).
    pub agent: Option<String>,
    /// Provider CLI version that wrote the session.
    pub cli_version: Option<String>,
    /// codex: tui | exec | …
    pub source: Option<String>,
    pub state: SessionState,
    /// true when `state` came from a provider record rather than an inference.
    pub state_confirmed: bool,
    pub started_secs: Option<u64>,
    pub ended_secs: Option<u64>,
    pub updated_secs: Option<u64>,
    pub usage: TokenUsage,
    pub context_window: Option<u64>,
    pub tool_calls: Option<u64>,
    pub errors: u64,
    pub cost: Option<f64>,
    /// Provider-reported session outcome when available (e.g. OpenCode v2 "succeeded").
    /// This is the provider's own classification — evidence, not a behavioral verdict.
    pub outcome: Option<String>,
}

impl AgentSession {
    /// Session duration from confirmed or inferred endpoints; unknown if either is missing.
    pub fn duration_secs(&self) -> Option<u64> {
        let s = self.started_secs?;
        let e = self.ended_secs.or(self.updated_secs)?;
        Some(e.saturating_sub(s))
    }
}

/// Severity of an event or failure.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Normalized execution-event kinds (the observable vocabulary of the Evidence Plane).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    SessionStarted,
    SessionCompleted,
    TaskStarted,
    TaskCompleted,
    ModelInvocation,
    ToolInvocation,
    ToolResult,
    CommandExecution,
    WorkspaceInteraction,
    ApprovalRequested,
    ApprovalDecided,
    Error,
    Retry,
    Cancellation,
    Interruption,
    RateLimit,
    ProcessExit,
    Collection,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::SessionStarted => "session_started",
            EventKind::SessionCompleted => "session_completed",
            EventKind::TaskStarted => "task_started",
            EventKind::TaskCompleted => "task_completed",
            EventKind::ModelInvocation => "model_invocation",
            EventKind::ToolInvocation => "tool_invocation",
            EventKind::ToolResult => "tool_result",
            EventKind::CommandExecution => "command_execution",
            EventKind::WorkspaceInteraction => "workspace_interaction",
            EventKind::ApprovalRequested => "approval_requested",
            EventKind::ApprovalDecided => "approval_decided",
            EventKind::Error => "error",
            EventKind::Retry => "retry",
            EventKind::Cancellation => "cancellation",
            EventKind::Interruption => "interruption",
            EventKind::RateLimit => "rate_limit",
            EventKind::ProcessExit => "process_exit",
            EventKind::Collection => "collection",
        }
    }
    pub fn parse(s: &str) -> Option<EventKind> {
        let want = s.trim().to_ascii_lowercase();
        ALL_EVENT_KINDS.iter().copied().find(|k| k.as_str() == want)
    }
}

pub const ALL_EVENT_KINDS: [EventKind; 18] = [
    EventKind::SessionStarted,
    EventKind::SessionCompleted,
    EventKind::TaskStarted,
    EventKind::TaskCompleted,
    EventKind::ModelInvocation,
    EventKind::ToolInvocation,
    EventKind::ToolResult,
    EventKind::CommandExecution,
    EventKind::WorkspaceInteraction,
    EventKind::ApprovalRequested,
    EventKind::ApprovalDecided,
    EventKind::Error,
    EventKind::Retry,
    EventKind::Cancellation,
    EventKind::Interruption,
    EventKind::RateLimit,
    EventKind::ProcessExit,
    EventKind::Collection,
];

/// One normalized execution event. `summary` is redacted operational metadata —
/// never prompt text, command output or tool payloads.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentEvent {
    pub provider: ProviderId,
    /// Stable dedup key (provider-scoped).
    pub id: String,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub ts_secs: Option<u64>,
    pub kind: EventKind,
    pub severity: Severity,
    /// Tool / command name when applicable.
    pub tool: Option<String>,
    pub summary: String,
}

/// A tool invocation observed from provider records (metadata only).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolInvocation {
    pub provider: ProviderId,
    pub id: String,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub name: String,
    pub ts_secs: Option<u64>,
    pub duration_ms: Option<u64>,
    /// Provider-reported status (completed/failed/...), when exposed.
    pub status: Option<String>,
    pub failed: bool,
}

/// Failure categories distinguish where the failure was observed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureCategory {
    ToolFailure,
    CommandFailure,
    ProviderError,
    RateLimit,
    InterruptedSession,
    ProcessExit,
    Collection,
    /// Repeated-operation heuristic — always `suspected`.
    SuspectedRetryLoop,
}

impl FailureCategory {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureCategory::ToolFailure => "tool_failure",
            FailureCategory::CommandFailure => "command_failure",
            FailureCategory::ProviderError => "provider_error",
            FailureCategory::RateLimit => "rate_limit",
            FailureCategory::InterruptedSession => "interrupted_session",
            FailureCategory::ProcessExit => "process_exit",
            FailureCategory::Collection => "collection",
            FailureCategory::SuspectedRetryLoop => "suspected_retry_loop",
        }
    }
}

/// Infrastructure failure vs agent execution failure vs suspected behavioral failure.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// SystemMonitor could not observe (collector, unreadable source).
    Infrastructure,
    /// The provider reported an execution error.
    AgentExecution,
    /// Heuristic detection; never presented as a confirmed behavioral failure.
    SuspectedBehavioral,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FailureRecord {
    pub provider: ProviderId,
    pub id: String,
    pub session_id: Option<String>,
    pub ts_secs: Option<u64>,
    pub category: FailureCategory,
    pub class: FailureClass,
    pub suspected: bool,
    /// Redacted, one-line description.
    pub detail: String,
    pub count: u64,
}

/// Subscription / API rate-limit window as reported by the provider.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RateLimitSnapshot {
    pub provider: ProviderId,
    pub limit_id: Option<String>,
    /// Primary window (e.g. Codex weekly window in minutes).
    pub window_minutes: Option<u64>,
    pub used_percent: Option<f64>,
    pub resets_at_secs: Option<u64>,
    pub captured_secs: u64,
}

/// One agent-related OS process sample (metadata + resources; argv reduced to a role hint).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentProcess {
    pub provider: ProviderId,
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    /// Direct agent binary vs spawned child (shell, helper).
    pub direct: bool,
    /// Short role hint from argv when safely recognizable ("tui", "app-server", "daemon", "upgrade").
    pub role: Option<String>,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    pub threads: u32,
    pub started_secs: Option<u64>,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
    pub ts_secs: u64,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct ResourceSample {
    pub provider: ProviderId,
    pub ts_secs: u64,
    pub cpu_pct: f32,
    pub mem_bytes: u64,
    pub processes: u32,
    pub read_bps: f64,
    pub write_bps: f64,
}

/// An execution trace: one correlated chain of spans (Phase 1: Codex turns).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionTrace {
    pub provider: ProviderId,
    pub id: String,
    pub session_id: Option<String>,
    pub started_secs: Option<u64>,
    pub ended_secs: Option<u64>,
    pub spans: Vec<TraceSpan>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TraceSpan {
    pub kind: String,
    pub name: String,
    pub started_secs: Option<u64>,
    pub ended_secs: Option<u64>,
    pub failed: bool,
}

/// Capability matrix advertised by a provider after discovery.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub installation: Support,
    pub version: Support,
    pub auth_status: Support,
    pub processes: Support,
    pub sessions: Support,
    pub events: Support,
    pub token_usage: Support,
    pub rate_limits: Support,
    pub context_window: Support,
    pub tool_calls: Support,
    pub traces: Support,
    pub costs: Support,
    pub security_config: Support,
    pub historical: Support,
}

impl ProviderCapabilities {
    /// Nothing verified yet — used for the pre-discovery placeholder so an
    /// unknown provider never looks accidentally "supported".
    pub fn none_detected() -> Self {
        Self {
            installation: Support::Unavailable,
            version: Support::Unavailable,
            auth_status: Support::Unavailable,
            processes: Support::Unavailable,
            sessions: Support::Unavailable,
            events: Support::Unavailable,
            token_usage: Support::Unavailable,
            rate_limits: Support::Unavailable,
            context_window: Support::Unavailable,
            tool_calls: Support::Unavailable,
            traces: Support::Unavailable,
            costs: Support::Unavailable,
            security_config: Support::Unavailable,
            historical: Support::Unavailable,
        }
    }
}

/// One diagnostic line about collection health or data-source availability.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub provider: ProviderId,
    pub ts_secs: u64,
    pub ok: bool,
    pub source: String,
    pub message: String,
}

/// Security-relevant configuration as exposed by the provider (read-only view).
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct SecurityInfo {
    pub provider: Option<ProviderId>,
    pub approval_policy: Option<String>,
    pub sandbox: Option<String>,
    /// File-system permission entries summarized from the provider config.
    pub fs_access: Option<String>,
    pub network_access: Option<String>,
    /// Trusted-project workspace boundaries (Codex config `[projects]`).
    pub trusted_workspaces: Vec<String>,
    pub default_model: Option<String>,
    pub config_path: Option<String>,
    pub raw: BTreeMap<String, String>,
}

/// Everything known about one provider at a point in time.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProviderStatus {
    pub id: ProviderId,
    pub name: &'static str,
    pub description: &'static str,
    pub availability: Availability,
    pub version: Option<String>,
    pub exe: Option<String>,
    pub auth: Option<String>,
    pub auth_support: Support,
    pub capabilities: ProviderCapabilities,
    pub security: SecurityInfo,
    pub diagnostics: Vec<Diagnostic>,
    /// Last successful collection pass (unix secs); None = never.
    pub last_collection_secs: Option<u64>,
    pub last_error: Option<String>,
    pub docs_url: &'static str,
}

/// Installation method offered by the onboarding workflow (all user-confirmed).
#[derive(Clone, Debug)]
pub struct InstallMethod {
    pub label: &'static str,
    /// The exact command the user will see and confirm.
    pub command: String,
    /// Prerequisites that must be present before the method is offered.
    pub requires: &'static [&'static str],
    pub notes: &'static str,
}

/// Reusable provider onboarding description (terminal install, auth, configuration).
#[derive(Clone, Debug)]
pub struct Onboarding {
    pub install_methods: Vec<InstallMethod>,
    pub auth_command: Option<String>,
    pub auth_note: &'static str,
    pub config_paths: &'static [&'static str],
    pub missing_message: String,
}

/// Provider-reported aggregate tool statistics (OpenCode v2 `stats`). Counts only —
/// no payloads, no session correlation unless the provider exposes ids.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolStatAggregate {
    pub name: String,
    pub calls: u64,
    pub failed: u64,
}

/// Provider-reported per-model usage aggregates (OpenCode v2 `stats --models`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: String,
    pub upstream: String,
    pub steps: Option<u64>,
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub cache_read: Option<u64>,
}

/// Aggregate view of one provider's usage at a point in time. `usage` is the
/// account-level measured total when the provider exposes one (OpenCode v2 `stats`),
/// otherwise the sum over collected sessions.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UsageTotals {
    pub provider: ProviderId,
    pub sessions: u64,
    pub active_sessions: u64,
    pub usage: TokenUsage,
    pub tool_calls: u64,
    pub errors: u64,
    /// Provider-reported cost when available (never estimated here).
    pub cost: Option<f64>,
    /// Per-tool aggregates when the provider reports them.
    pub tool_stats: Vec<ToolStatAggregate>,
    /// Per-model aggregates when the provider reports them.
    pub model_usage: Vec<ModelUsage>,
}

/// One historical usage sample (persisted for trends).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UsagePoint {
    pub provider: ProviderId,
    pub ts_secs: u64,
    pub usage: TokenUsage,
    pub sessions: u64,
    pub rate_used_percent: Option<f64>,
}

/// Local history statistics (Audit & Evidence view).
#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct StorageStats {
    pub dir: String,
    pub files: Vec<(String, u64)>,
    pub total_bytes: u64,
    pub oldest_secs: Option<u64>,
    pub retention_days: u32,
    pub max_bytes: u64,
}

/// The immutable snapshot published by the collector; readers clone the Arc.
/// (Not serializable as a whole: evidence is persisted per record kind instead.)
#[derive(Clone, Debug, Default)]
pub struct AiSnapshot {
    pub schema: u32,
    pub generated_secs: u64,
    pub providers: Vec<ProviderStatus>,
    pub sessions: Vec<AgentSession>,
    pub events: Vec<AgentEvent>,
    pub tool_calls: Vec<ToolInvocation>,
    pub failures: Vec<FailureRecord>,
    pub traces: Vec<ExecutionTrace>,
    pub rate_limits: Vec<RateLimitSnapshot>,
    pub processes: Vec<AgentProcess>,
    pub resources: Vec<ResourceSample>,
    pub usage_points: Vec<UsagePoint>,
    pub totals: Vec<UsageTotals>,
    pub storage: StorageStats,
}

impl AiSnapshot {
    pub fn provider(&self, id: ProviderId) -> Option<&ProviderStatus> {
        self.providers.iter().find(|p| p.id == id)
    }
    pub fn totals_for(&self, id: ProviderId) -> Option<&UsageTotals> {
        self.totals.iter().find(|t| t.provider == id)
    }
    pub fn rate_limit(&self, id: ProviderId) -> Option<&RateLimitSnapshot> {
        self.rate_limits.iter().find(|r| r.provider == id)
    }
    /// Totals restricted to the selected provider (None = all). One shared,
    /// tested implementation so every view filters identically.
    pub fn totals_filtered(&self, provider: Option<ProviderId>) -> Vec<&UsageTotals> {
        self.totals
            .iter()
            .filter(|t| provider.map(|p| t.provider == p).unwrap_or(true))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(provider: ProviderId) -> UsageTotals {
        UsageTotals {
            provider,
            ..Default::default()
        }
    }

    #[test]
    fn totals_filtering_respects_provider_selection() {
        let snap = AiSnapshot {
            totals: vec![totals(ProviderId::Codex), totals(ProviderId::OpenCode)],
            ..Default::default()
        };
        assert_eq!(snap.totals_filtered(None).len(), 2);
        let codex_only = snap.totals_filtered(Some(ProviderId::Codex));
        assert_eq!(codex_only.len(), 1);
        assert_eq!(codex_only[0].provider, ProviderId::Codex);
        assert!(
            snap.totals_filtered(Some(ProviderId::OpenCode))
                .iter()
                .all(|t| t.provider == ProviderId::OpenCode)
        );
    }

    #[test]
    fn exec_error_classification_permission_vs_failure() {
        assert!(matches!(
            Availability::from_exec_error("codex: Permission denied (os error 13)".into()),
            Availability::PermissionDenied(_)
        ));
        assert!(matches!(
            Availability::from_exec_error("codex exited with signal 6".into()),
            Availability::ExecutionFailed(_)
        ));
    }

    #[test]
    fn new_states_are_never_usable_and_labelled() {
        for a in [
            Availability::DetectionInProgress,
            Availability::PermissionDenied("x".into()),
            Availability::ExecutionFailed("x".into()),
        ] {
            assert!(!a.usable());
            assert!(!a.label().is_empty());
        }
        assert_eq!(
            Availability::DetectionInProgress.label(),
            "Detection in progress"
        );
    }

    #[test]
    fn none_detected_marks_every_capability_unavailable() {
        let caps = ProviderCapabilities::none_detected();
        for s in [
            caps.installation,
            caps.version,
            caps.auth_status,
            caps.processes,
            caps.sessions,
            caps.events,
            caps.token_usage,
            caps.rate_limits,
            caps.context_window,
            caps.tool_calls,
            caps.traces,
            caps.costs,
            caps.security_config,
            caps.historical,
        ] {
            assert_eq!(s, Support::Unavailable);
        }
    }

    #[test]
    fn display_names_are_stable() {
        assert_eq!(ProviderId::Codex.display_name(), "OpenAI Codex");
        assert_eq!(ProviderId::OpenCode.display_name(), "OpenCode");
    }
}
