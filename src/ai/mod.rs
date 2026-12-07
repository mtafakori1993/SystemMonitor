//! AI usage & analytics: provider integrations, account monitoring, token/quota tracking,
//! model comparison, cost analytics, alerts, CLI and GUI.
//!
//! Design rules (see docs/AI-USAGE.md for the full capability matrix):
//! * Every provider integration uses only **official, documented** interfaces: provider APIs,
//!   the provider's own config directories and its own local session logs. No private
//!   endpoints, no browser-session extraction, no authentication bypass.
//! * Automatic monitoring never sends billable inference requests. Only read-only usage,
//!   balance and catalog endpoints are called.
//! * Unavailable data is labeled `Unavailable`/`Unsupported` — never fabricated, never zero.
//! * Metrics carry a `Source` label: Official (provider API), Local (observed on this
//!   machine from the provider's own files), Estimated, Cached, Unsupported, Unavailable.
//! * Adding a provider means adding one enum entry, its capability row and one collector
//!   function; the GUI, CLI, storage and aggregation need no changes.
pub mod aggregate;
pub mod api_providers;
pub mod bench;
pub mod claude;
pub mod cli;
pub mod codex;
pub mod copilot;
pub mod detect;
pub mod local;
pub mod net;
pub mod notify;
pub mod openrouter;
pub mod providers;
pub mod store;
#[cfg(test)]
mod tests;
pub mod timeutil;
#[cfg(feature = "gui")]
pub mod ui;
pub mod worker;

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Every supported integration. `capabilities()` (in `providers.rs`) carries what each
/// integration can honestly provide.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash, Serialize, Deserialize)]
pub enum Provider {
    // AI coding assistants / subscription plans
    ClaudeCode,
    Codex,
    ZaiPlan,
    Copilot,
    GeminiCli,
    Cursor,
    Windsurf,
    AmazonQ,
    KimiPlan,
    MiniMaxPlan,
    QwenCode,
    OpenCode,
    // AI API providers
    OpenRouter,
    OpenaiApi,
    AnthropicApi,
    GeminiApi,
    ZaiApi,
    DeepSeek,
    Xai,
    Mistral,
    Groq,
    Together,
    Fireworks,
    Cerebras,
    HuggingFace,
    NvidiaNim,
    Moonshot,
    MiniMaxApi,
    Custom,
    // Local AI providers
    Ollama,
    LmStudio,
    LlamaCpp,
    Vllm,
    LocalCustom,
}

impl Provider {
    pub const ALL: &'static [Provider] = &[
        Provider::ClaudeCode,
        Provider::Codex,
        Provider::ZaiPlan,
        Provider::Copilot,
        Provider::GeminiCli,
        Provider::Cursor,
        Provider::Windsurf,
        Provider::AmazonQ,
        Provider::KimiPlan,
        Provider::MiniMaxPlan,
        Provider::QwenCode,
        Provider::OpenCode,
        Provider::OpenRouter,
        Provider::OpenaiApi,
        Provider::AnthropicApi,
        Provider::GeminiApi,
        Provider::ZaiApi,
        Provider::DeepSeek,
        Provider::Xai,
        Provider::Mistral,
        Provider::Groq,
        Provider::Together,
        Provider::Fireworks,
        Provider::Cerebras,
        Provider::HuggingFace,
        Provider::NvidiaNim,
        Provider::Moonshot,
        Provider::MiniMaxApi,
        Provider::Custom,
        Provider::Ollama,
        Provider::LmStudio,
        Provider::LlamaCpp,
        Provider::Vllm,
        Provider::LocalCustom,
    ];

    /// Stable id used in config files, CLI flags and exports.
    pub fn id(self) -> &'static str {
        match self {
            Provider::ClaudeCode => "claude-code",
            Provider::Codex => "codex",
            Provider::ZaiPlan => "zai-plan",
            Provider::Copilot => "copilot",
            Provider::GeminiCli => "gemini-cli",
            Provider::Cursor => "cursor",
            Provider::Windsurf => "windsurf",
            Provider::AmazonQ => "amazon-q",
            Provider::KimiPlan => "kimi-plan",
            Provider::MiniMaxPlan => "minimax-plan",
            Provider::QwenCode => "qwen-code",
            Provider::OpenCode => "opencode",
            Provider::OpenRouter => "openrouter",
            Provider::OpenaiApi => "openai",
            Provider::AnthropicApi => "anthropic",
            Provider::GeminiApi => "gemini-api",
            Provider::ZaiApi => "zai",
            Provider::DeepSeek => "deepseek",
            Provider::Xai => "xai",
            Provider::Mistral => "mistral",
            Provider::Groq => "groq",
            Provider::Together => "together",
            Provider::Fireworks => "fireworks",
            Provider::Cerebras => "cerebras",
            Provider::HuggingFace => "huggingface",
            Provider::NvidiaNim => "nvidia-nim",
            Provider::Moonshot => "moonshot",
            Provider::MiniMaxApi => "minimax",
            Provider::Custom => "custom",
            Provider::Ollama => "ollama",
            Provider::LmStudio => "lmstudio",
            Provider::LlamaCpp => "llamacpp",
            Provider::Vllm => "vllm",
            Provider::LocalCustom => "local",
        }
    }

    pub fn from_id(s: &str) -> Option<Provider> {
        Provider::ALL.iter().copied().find(|p| p.id() == s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    /// Subscription coding assistants (local tools, plan-based quota).
    Assistant,
    /// Metered HTTP APIs (pay-as-you-go credits).
    Api,
    /// Local model servers on this machine.
    Local,
    /// User-configured custom endpoints.
    Custom,
}

impl Group {
    pub fn name(self) -> &'static str {
        match self {
            Group::Assistant => "Coding assistants",
            Group::Api => "API providers",
            Group::Local => "Local servers",
            Group::Custom => "Custom endpoints",
        }
    }
}

/// Display name of an integration.
pub fn provider_name(p: Provider) -> &'static str {
    match p {
        Provider::ClaudeCode => "Anthropic Claude Code",
        Provider::Codex => "OpenAI Codex",
        Provider::ZaiPlan => "Z.AI Coding Plan (GLM)",
        Provider::Copilot => "GitHub Copilot",
        Provider::GeminiCli => "Google Gemini CLI",
        Provider::Cursor => "Cursor",
        Provider::Windsurf => "Windsurf",
        Provider::AmazonQ => "Amazon Q Developer",
        Provider::KimiPlan => "Kimi Coding Plan",
        Provider::MiniMaxPlan => "MiniMax Coding Plan",
        Provider::QwenCode => "Qwen Code",
        Provider::OpenCode => "OpenCode",
        Provider::OpenRouter => "OpenRouter",
        Provider::OpenaiApi => "OpenAI API",
        Provider::AnthropicApi => "Anthropic API",
        Provider::GeminiApi => "Google Gemini API",
        Provider::ZaiApi => "Z.AI API",
        Provider::DeepSeek => "DeepSeek",
        Provider::Xai => "xAI / Grok",
        Provider::Mistral => "Mistral AI",
        Provider::Groq => "Groq",
        Provider::Together => "Together AI",
        Provider::Fireworks => "Fireworks AI",
        Provider::Cerebras => "Cerebras",
        Provider::HuggingFace => "Hugging Face",
        Provider::NvidiaNim => "NVIDIA NIM",
        Provider::Moonshot => "Moonshot AI",
        Provider::MiniMaxApi => "MiniMax",
        Provider::Custom => "Custom OpenAI-compatible",
        Provider::Ollama => "Ollama",
        Provider::LmStudio => "LM Studio",
        Provider::LlamaCpp => "llama.cpp server",
        Provider::Vllm => "vLLM",
        Provider::LocalCustom => "Local OpenAI-compatible server",
    }
}

pub fn provider_group(p: Provider) -> Group {
    match p {
        Provider::ClaudeCode
        | Provider::Codex
        | Provider::ZaiPlan
        | Provider::Copilot
        | Provider::GeminiCli
        | Provider::Cursor
        | Provider::Windsurf
        | Provider::AmazonQ
        | Provider::KimiPlan
        | Provider::MiniMaxPlan
        | Provider::QwenCode
        | Provider::OpenCode => Group::Assistant,
        Provider::Ollama
        | Provider::LmStudio
        | Provider::LlamaCpp
        | Provider::Vllm
        | Provider::LocalCustom => Group::Local,
        Provider::Custom => Group::Custom,
        _ => Group::Api,
    }
}

// ---------- canonical metric types ----------

/// Where a displayed value comes from. Every shown metric is labeled with one of these.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Source {
    /// Reported by the provider's official API / config.
    Official,
    /// Observed locally from the provider's own files and logs on this machine.
    Local,
    /// Calculated by this program (e.g. cost from token counts and published prices).
    Estimated,
    /// Read from this program's cache; may be stale (shows its age).
    Cached,
    /// The provider does not offer this data through a supported interface.
    Unsupported,
    #[default]
    /// Data would exist but could not be read right now (error, offline).
    Unavailable,
}

impl Source {
    /// Short label used in the GUI and CLI ("official", "local", …).
    pub fn label(self) -> &'static str {
        match self {
            Source::Official => "official",
            Source::Local => "local",
            Source::Estimated => "estimated",
            Source::Cached => "cached",
            Source::Unsupported => "unsupported",
            Source::Unavailable => "unavailable",
        }
    }
}

/// Token usage in the canonical, non-double-counting form used everywhere in this module.
///
/// * `input` = fresh prompt tokens **excluding** cached reads and cache writes.
/// * `cached_read` = tokens served from the prompt cache.
/// * `cache_write` = tokens written to a prompt cache (billed like input; Anthropic
///   reports it separately).
/// * `output` = completion tokens; `reasoning` is a subset of `output`.
/// * `total()` = input + cached_read + cache_write + output (nothing counted twice).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub cached_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
    pub requests: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.input + self.cached_read + self.cache_write + self.output
    }

    pub fn add(&mut self, o: &Usage) {
        self.input += o.input;
        self.cached_read += o.cached_read;
        self.cache_write += o.cache_write;
        self.output += o.output;
        self.reasoning += o.reasoning.min(o.output);
        self.requests += o.requests;
    }
}

/// Quota window shapes seen across providers.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Window {
    #[default]
    None,
    /// Rolling ~5-hour window (Claude Code, GLM Coding Plan).
    FiveHours,
    Daily,
    Weekly,
    Monthly,
    /// Rolling window of `secs` seconds (e.g. Codex `window_minutes`).
    Rolling(u64),
    /// Billing-cycle / monthly subscription quota.
    Billing,
}

impl Window {
    pub fn label(self) -> String {
        match self {
            Window::None => "—".into(),
            Window::FiveHours => "5-hour".into(),
            Window::Daily => "daily".into(),
            Window::Weekly => "weekly".into(),
            Window::Monthly => "monthly".into(),
            Window::Rolling(s) => {
                if s % 86_400 == 0 {
                    format!("{}-day", s / 86_400)
                } else {
                    format!("{}h", (s + 1800) / 3600)
                }
            }
            Window::Billing => "billing cycle".into(),
        }
    }
}

/// What kind of limit a quota counts.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum LimitKind {
    Tokens,
    Requests,
    Credits,
    /// Percentage-only (provider reports utilization without absolute values).
    PercentOnly,
    Unlimited,
    #[default]
    Unknown,
}

impl LimitKind {
    pub fn unit(self) -> &'static str {
        match self {
            LimitKind::Tokens => "tokens",
            LimitKind::Requests => "requests",
            LimitKind::Credits => "credits",
            LimitKind::PercentOnly | LimitKind::Unknown => "%",
            LimitKind::Unlimited => "",
        }
    }
}

/// One quota/limit of an account (plans may have several: 5-hour + weekly, primary +
/// secondary, model-specific limits…). `None` fields stay `None`: unavailable ≠ zero.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Quota {
    pub name: String,
    pub kind: LimitKind,
    pub window: Window,
    /// 0..=100, provider-reported when available.
    pub used_pct: Option<f64>,
    /// Absolute limit in `kind` units, when the provider states it.
    pub limit: Option<f64>,
    /// Absolute remaining value in `kind` units, when the provider states it.
    pub remaining: Option<f64>,
    /// Unix seconds of the next reset, when known.
    pub resets_at: Option<u64>,
    /// Where this quota came from.
    pub source: Source,
    /// Model this limit applies to (model-specific limits), empty for account-wide.
    #[serde(default)]
    pub model: String,
}

impl Quota {
    /// Utilization 0..=100 from used_pct, or remaining/limit.
    pub fn pct(&self) -> Option<f64> {
        if let Some(p) = self.used_pct {
            return Some(p.clamp(0.0, 100.0));
        }
        match (self.remaining, self.limit) {
            (Some(r), Some(l)) if l > 0.0 => Some(((l - r) / l * 100.0).clamp(0.0, 100.0)),
            _ => None,
        }
    }

    pub fn unknown() -> Quota {
        Quota {
            name: "usage".into(),
            kind: LimitKind::Unknown,
            window: Window::None,
            source: Source::Unavailable,
            ..Default::default()
        }
    }
}

/// An API credit balance in one currency (never merged across currencies).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Balance {
    pub currency: String,
    pub total: Option<f64>,
    pub used: Option<f64>,
    pub granted: Option<f64>,
    pub source: Source,
}

/// One model of a provider catalog (from live model-list APIs or local servers).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub provider: String,
    /// Provider-quoted context window (tokens), when stated.
    pub context: Option<u64>,
    /// Maximum output tokens, when stated.
    pub max_output: Option<u64>,
    /// USD per million tokens; `None` = not published/known.
    pub price_in: Option<f64>,
    pub price_out: Option<f64>,
    /// USD per million cached-read tokens, when priced separately.
    pub price_cached: Option<f64>,
    pub reasoning: bool,
    pub vision: bool,
    pub tools: bool,
    pub structured_output: bool,
    pub streaming: bool,
    /// Where the pricing came from (provider catalog / user file), empty = unknown.
    #[serde(default)]
    pub pricing_source: String,
}

impl ModelInfo {
    /// Cost ranking metric: blended per-1M cost (3:1 input:output), estimated.
    pub fn blended_cost(&self) -> Option<f64> {
        match (self.price_in, self.price_out) {
            (Some(i), Some(o)) => Some((i * 3.0 + o) / 4.0),
            (Some(i), None) => Some(i),
            (None, Some(o)) => Some(o),
            _ => None,
        }
    }
}

/// Cost of a usage in one currency, with its label (reported vs estimated vs subscription).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub amount: f64,
    pub currency: String,
    pub kind: CostKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum CostKind {
    /// Reported by the provider (billing/usage API).
    Reported,
    /// Calculated from token counts and published prices.
    Estimated,
    /// Flat subscription price (plan monthly fee entered by the user).
    Subscription,
}

/// Authentication / connection status of an account.
#[derive(Clone, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum AuthStatus {
    #[default]
    Unknown,
    /// Installed and configured on this machine (credentials detected).
    Detected,
    /// Confirmed working (the provider answered a read-only request).
    Authenticated,
    /// Installed but no credentials found.
    Unauthenticated,
    /// The provider rejected the credential (expired/revoked/scope).
    Rejected(String),
    /// Not installed / not reachable.
    Missing(String),
}

impl AuthStatus {
    pub fn short(&self) -> String {
        match self {
            AuthStatus::Unknown => "unknown".into(),
            AuthStatus::Detected => "detected".into(),
            AuthStatus::Authenticated => "connected".into(),
            AuthStatus::Unauthenticated => "no credentials".into(),
            AuthStatus::Rejected(m) => format!("rejected: {}", net::mask(m)),
            AuthStatus::Missing(m) => format!("missing: {}", net::mask(m)),
        }
    }

    pub fn ok(&self) -> bool {
        matches!(self, AuthStatus::Authenticated | AuthStatus::Detected)
    }
}

/// Subscription details parsed from provider config/API (never contains secrets).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Subscription {
    pub plan: String,
    pub expires_at: Option<u64>,
    pub active_since: Option<u64>,
    pub source: Source,
}

/// A user-configured account (persisted in ai-config.json; never holds secrets).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub provider: Provider,
    pub alias: String,
    pub enabled: bool,
    /// true = added by the user; false = created from automatic detection.
    pub manual: bool,
    /// Secret Service attribute of the stored credential; None = local-only account.
    #[serde(default)]
    pub secret_ref: Option<String>,
    /// Environment variable that holds the credential (name only, never the value;
    /// read at refresh time). Used for auto-detected keys.
    #[serde(default)]
    pub env_var: Option<String>,
    /// Credential kept only for this session (Secret Service unavailable); never saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// Custom/local base URL override.
    #[serde(default)]
    pub base_url: Option<String>,
    /// Preferred display currency for estimated costs of this account.
    #[serde(default = "default_currency")]
    pub currency: String,
    /// Monthly subscription price (user-entered, for expense totals), with currency.
    #[serde(default)]
    pub subscription_price: Option<(f64, String)>,
    #[serde(default)]
    pub created: u64,
}

fn default_currency() -> String {
    "USD".into()
}

impl Account {
    pub fn new(provider: Provider, alias: &str) -> Account {
        Account {
            id: format!("{}-{}", provider.id(), crate::linux::now_millis() as u32),
            provider,
            alias: alias.into(),
            enabled: true,
            manual: true,
            secret_ref: None,
            env_var: None,
            session_key: None,
            base_url: None,
            currency: default_currency(),
            subscription_price: None,
            created: crate::linux::now_secs(),
        }
    }

    /// Resolve the credential for this account (session key, env var, then keyring).
    /// Returns Ok(None) for local-only accounts without credentials.
    pub fn resolve_key(&self) -> Result<Option<String>, String> {
        if let Some(k) = &self.session_key {
            return Ok(Some(k.clone()));
        }
        if let Some(v) = &self.env_var {
            return Ok(std::env::var(v).ok().filter(|s| !s.is_empty()));
        }
        if self.secret_ref.is_some() {
            return store::secret_lookup(&self.id);
        }
        Ok(None)
    }
}

/// Live state of one account (in-memory; the latest snapshot is persisted for the CLI).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AccountState {
    pub auth: AuthStatus,
    pub subscription: Option<Subscription>,
    pub quotas: Vec<Quota>,
    pub balances: Vec<Balance>,
    pub model_count: Option<usize>,
    pub last_sync: Option<u64>,
    pub last_error: Option<String>,
    /// What produced the latest data for this account.
    pub data_source: Source,
    /// Latency of the last successful call, ms (observed, for model comparisons).
    pub latency_ms: Option<u64>,
}

impl AccountState {
    pub fn data_source_label(&self) -> String {
        match self.last_sync {
            None => "never synchronized".into(),
            Some(t) => format!(
                "{} ({} ago)",
                self.data_source.label(),
                crate::linux::human_duration(crate::linux::now_secs().saturating_sub(t))
            ),
        }
    }
}

/// A persisted daily usage aggregate for one (account, model) pair.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DailyUsage {
    pub account: String,
    pub provider: String,
    #[serde(default)]
    pub model: String,
    pub usage: Usage,
    /// Provider-reported costs by currency (official sources only).
    #[serde(default)]
    pub cost_reported: BTreeMap<String, f64>,
    /// Estimated cost in USD (from published prices), when computable.
    #[serde(default)]
    pub cost_estimated_usd: Option<f64>,
    pub source: Source,
}

/// One quota-utilization sample (for utilization trends and heatmaps).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QuotaSample {
    pub account: String,
    pub ts: u64,
    pub pct: f64,
    pub window: Window,
    pub resets_at: Option<u64>,
}

/// Compact number formatting shared by the GUI and CLI ("12.3M").
pub fn cli_num(v: u64) -> String {
    if v >= 1_000_000_000 {
        format!("{:.2}B", v as f64 / 1e9)
    } else if v >= 1_000_000 {
        format!("{:.2}M", v as f64 / 1e6)
    } else if v >= 1_000 {
        format!("{:.1}k", v as f64 / 1e3)
    } else {
        v.to_string()
    }
}

/// Quota color semantics shared by the GUI and CLI:
/// green healthy, yellow approaching, orange high, red critical/exhausted, gray unknown.
pub fn quota_kind(pct: Option<f64>) -> crate::linux::Kind {
    match pct {
        None => crate::linux::Kind::Inactive,
        Some(p) if p >= 90.0 => crate::linux::Kind::Error,
        Some(p) if p >= 75.0 => crate::linux::Kind::Warning,
        Some(_) => crate::linux::Kind::Success,
    }
}

/// Orange band start (75 %) and red band start (90 %) used for progress bars.
pub const QUOTA_ORANGE: f64 = 75.0;
pub const QUOTA_RED: f64 = 90.0;
