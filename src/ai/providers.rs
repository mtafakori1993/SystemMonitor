//! Provider capability matrix: what each integration can honestly provide.
//!
//! The flags below are the single source of truth for the Providers tab, the CLI
//! `ai providers` report and the documentation table. A flag is `true` only when the
//! provider offers the feature through a documented interface (API endpoint, config
//! file, or its own local usage logs). Everything else is shown as Unsupported.
use super::{Provider, Provider::*};

/// What an integration supports. All flags default to false.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub detect: bool,
    pub auth_status: bool,
    pub token_usage: bool,
    pub remaining_quota: bool,
    pub reset_time: bool,
    pub billing: bool,
    pub model_discovery: bool,
    pub history: bool,
    pub multiple_accounts: bool,
    pub local_only: bool,
}

impl Capabilities {
    pub fn supports(self) -> Vec<&'static str> {
        let mut v = vec![];
        for (f, name) in [
            (self.detect, "detection"),
            (self.auth_status, "authentication"),
            (self.token_usage, "token usage"),
            (self.remaining_quota, "remaining quota"),
            (self.reset_time, "reset timestamps"),
            (self.billing, "billing"),
            (self.model_discovery, "model discovery"),
            (self.history, "historical usage"),
            (self.multiple_accounts, "multiple accounts"),
        ] {
            if f {
                v.push(name);
            }
        }
        v
    }
}

pub fn capabilities(p: Provider) -> Capabilities {
    let c = Capabilities {
        detect: true,
        ..Default::default()
    };
    match p {
        // ---- coding assistants ----
        ClaudeCode => Capabilities {
            auth_status: true,
            token_usage: true,
            history: true,
            multiple_accounts: true,
            local_only: true,
            ..c
        },
        Codex => Capabilities {
            auth_status: true,
            token_usage: true,
            remaining_quota: true,
            reset_time: true,
            history: true,
            multiple_accounts: true,
            local_only: true,
            ..c
        },
        ZaiPlan => Capabilities {
            auth_status: true,
            local_only: true,
            ..c
        },
        Copilot => Capabilities {
            auth_status: true,
            ..c
        },
        GeminiCli => Capabilities {
            auth_status: true,
            ..c
        },
        Cursor | Windsurf | AmazonQ | KimiPlan | MiniMaxPlan | QwenCode | OpenCode => {
            Capabilities {
                auth_status: false,
                ..c
            }
        }
        // ---- API providers ----
        OpenRouter => Capabilities {
            auth_status: true,
            remaining_quota: true,
            reset_time: true,
            billing: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        OpenaiApi => Capabilities {
            auth_status: true,
            token_usage: true,
            billing: true,
            model_discovery: true,
            history: true,
            multiple_accounts: true,
            ..c
        },
        AnthropicApi => Capabilities {
            auth_status: true,
            token_usage: true,
            billing: true,
            model_discovery: true,
            history: true,
            multiple_accounts: true,
            ..c
        },
        GeminiApi => Capabilities {
            auth_status: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        ZaiApi => Capabilities {
            auth_status: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        DeepSeek => Capabilities {
            auth_status: true,
            billing: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        Xai | Mistral | Groq | Fireworks | Cerebras | NvidiaNim | Moonshot | MiniMaxApi => {
            Capabilities {
                auth_status: true,
                model_discovery: true,
                multiple_accounts: true,
                ..c
            }
        }
        Together => Capabilities {
            auth_status: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        HuggingFace => Capabilities {
            auth_status: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        Custom => Capabilities {
            auth_status: true,
            model_discovery: true,
            multiple_accounts: true,
            ..c
        },
        // ---- local servers ----
        Ollama => Capabilities {
            auth_status: true,
            model_discovery: true,
            local_only: true,
            ..c
        },
        LmStudio => Capabilities {
            auth_status: true,
            model_discovery: true,
            local_only: true,
            ..c
        },
        LlamaCpp => Capabilities {
            auth_status: true,
            model_discovery: true,
            local_only: true,
            ..c
        },
        Vllm => Capabilities {
            auth_status: true,
            token_usage: true,
            model_discovery: true,
            local_only: true,
            ..c
        },
        LocalCustom => Capabilities {
            auth_status: true,
            model_discovery: true,
            local_only: true,
            ..c
        },
    }
}

/// One row of the capability matrix (Providers tab / CLI / docs).
pub struct MatrixRow {
    pub provider: Provider,
    pub capabilities: Capabilities,
    /// Provider-specific notes shown in the UI and docs.
    pub notes: &'static str,
}

pub fn matrix() -> Vec<MatrixRow> {
    Provider::ALL
        .iter()
        .copied()
        .map(|p| MatrixRow {
            provider: p,
            capabilities: capabilities(p),
            notes: notes(p),
        })
        .collect()
}

pub fn notes(p: Provider) -> &'static str {
    match p {
        ClaudeCode => {
            "Usage from the CLI's own local session logs (~/.claude/projects). Plan/rate-limit windows are not exposed by any documented interface."
        }
        Codex => {
            "Usage and rate-limit windows from the CLI's own local session logs (~/.codex/sessions); plan and subscription dates from the CLI's auth file (claims only)."
        }
        ZaiPlan => {
            "Coding-plan quota is managed in the Z.AI console; no documented public usage API. Detected via Claude/Codex configuration pointing at api.z.ai."
        }
        Copilot => {
            "Copilot does not offer a documented per-seat usage API; install and authentication status only."
        }
        GeminiCli => {
            "Gemini CLI has no documented local usage database; install and authentication status, plus model discovery when an API key is configured."
        }
        Cursor => {
            "No documented usage API (their backend requires the app's own session); installation detection only."
        }
        Windsurf => "No documented usage API; installation detection only.",
        AmazonQ => "No documented personal usage API; installation detection only.",
        KimiPlan => {
            "Coding-plan quota is managed in the Moonshot console; model discovery works with an API key (OpenAI-compatible)."
        }
        MiniMaxPlan => {
            "Coding-plan quota is managed in the MiniMax console; model discovery works with an API key (OpenAI-compatible)."
        }
        QwenCode => "No documented personal usage API; installation detection only.",
        OpenCode => "No documented personal usage API; installation detection only.",
        OpenRouter => {
            "Key info, credits and rate limits from the official /api/v1/key and /api/v1/credits endpoints; full model catalog with live pricing."
        }
        OpenaiApi => {
            "Model list for every key; the documented Usage API needs a project key with usage scope. Without it, tokens are Unavailable, not zero."
        }
        AnthropicApi => {
            "Model list with an API key; the documented Admin usage report needs an Admin API key (sk-ant-admin…), added as a separate manual account."
        }
        GeminiApi => "Model list with an API key; Google does not document a per-key usage API.",
        ZaiApi => "OpenAI-compatible endpoint; Z.AI does not document a usage API for API keys.",
        DeepSeek => "Official /user/balance endpoint for credit balances; no token usage API.",
        Xai => "Model list only; xAI does not document a per-key usage API.",
        Mistral => "Model list only; no documented per-key usage API.",
        Groq => {
            "Model list only; rate limits are per-model and returned on inference calls (never sent during monitoring)."
        }
        Together => "Public model catalog (no key needed); no documented per-key usage API.",
        Fireworks => "Model list only; no documented per-key usage API.",
        Cerebras => "Model list only; no documented per-key usage API.",
        HuggingFace => {
            "whoami-v2 for account status; Inference Providers catalog via the public router."
        }
        NvidiaNim => "Model list only; no documented per-key usage API.",
        Moonshot => {
            "Model list only; organization billing needs an Admin API key (not implemented: requires organization admin credentials)."
        }
        MiniMaxApi => "Model list only; no documented per-key usage API.",
        Custom => {
            "OpenAI-compatible /v1/models and (if present) /v1/usage endpoints of a custom base URL."
        }
        Ollama => {
            "Local server: /api/tags, /api/ps, /api/version. Ollama does not track historical usage."
        }
        LmStudio => "Local server: /v1/models (OpenAI-compatible) and /api/v1/models.",
        LlamaCpp => "Local server: /v1/models and /health.",
        Vllm => {
            "Local server: /v1/models plus Prometheus /metrics token counters (observed totals since server start)."
        }
        LocalCustom => "Any local OpenAI-compatible server; /v1/models discovery.",
    }
}
