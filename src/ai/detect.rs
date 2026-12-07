//! Automatic detection of installed AI tools, configuration directories and credentials
//! (by environment-variable *name* only — values are never copied or stored).
//!
//! Detection is strictly read-only: this module never modifies a provider's
//! configuration or authentication files. Every finding carries its evidence (which
//! file/binary/env name was seen) so the user can verify it.
use crate::ai::{Provider, Provider::*, copilot};
use crate::linux::Kind;
use std::path::PathBuf;

/// One detected tool/account candidate.
#[derive(Clone, Debug, PartialEq)]
pub struct Detection {
    pub provider: Provider,
    pub status: crate::ai::AuthStatus,
    pub evidence: Vec<String>,
    /// Environment variable (name only) that holds a credential.
    pub env_var: Option<String>,
    /// Base URL for custom/local setups discovered in configs (e.g. api.z.ai).
    pub base_url: Option<String>,
}

impl Detection {
    pub fn kind(&self) -> Kind {
        match self.status {
            crate::ai::AuthStatus::Detected | crate::ai::AuthStatus::Authenticated => Kind::Success,
            crate::ai::AuthStatus::Unauthenticated | crate::ai::AuthStatus::Unknown => {
                Kind::Warning
            }
            _ => Kind::Inactive,
        }
    }
}

fn dir_exists(p: PathBuf) -> bool {
    p.is_dir()
}

/// Scan the machine for every supported integration. Order is stable.
pub fn scan() -> Vec<Detection> {
    let mut out = vec![];
    let home = crate::linux::home();

    // ---- Claude Code (+ Z.AI plan detection via its settings) ----
    let claude_dir = home.join(".claude");
    if dir_exists(claude_dir.clone()) {
        let (status, email, org) = std::fs::read_to_string(home.join(".claude.json"))
            .map(|c| crate::ai::claude::parse_claude_json(&c))
            .unwrap_or((
                crate::ai::AuthStatus::Unauthenticated,
                String::new(),
                String::new(),
            ));
        let mut ev = vec!["~/.claude".into()];
        if !email.is_empty() {
            ev.push(format!(
                "logged in as {email}{}",
                if org.is_empty() {
                    String::new()
                } else {
                    format!(" ({org})")
                }
            ));
        }
        if let Ok(s) = std::fs::read_to_string(claude_dir.join("settings.json")) {
            let (base, has_token) = crate::ai::claude::parse_settings_env(&s);
            if let Some(b) = base {
                ev.push(format!(
                    "ANTHROPIC_BASE_URL -> {}",
                    crate::ai::net::mask(&b)
                ));
                if b.contains("z.ai") {
                    out.push(Detection {
                        provider: ZaiPlan,
                        status: crate::ai::AuthStatus::Detected,
                        evidence: vec![format!("Claude Code routes through {b}")],
                        env_var: None,
                        base_url: Some(b),
                    });
                }
            }
            if has_token {
                ev.push("settings env sets an auth token variable (value not read)".into());
            }
        }
        if claude_dir.join(".credentials.json").is_file() {
            ev.push("OAuth credentials file present (expiry only is read)".into());
        }
        out.push(Detection {
            provider: ClaudeCode,
            status,
            evidence: ev,
            env_var: None,
            base_url: None,
        });
    } else if crate::linux::which("claude").is_some() {
        out.push(Detection {
            provider: ClaudeCode,
            status: crate::ai::AuthStatus::Unauthenticated,
            evidence: vec!["claude binary on PATH".into()],
            env_var: None,
            base_url: None,
        });
    }

    // ---- Codex (+ Z.AI detection via its config) ----
    let codex_dir = crate::ai::codex::codex_dir();
    if dir_exists(codex_dir.clone()) {
        let mut ev = vec!["~/.codex".into()];
        let (status, sub) = std::fs::read_to_string(codex_dir.join("auth.json"))
            .map(|a| crate::ai::codex::parse_auth(&a))
            .unwrap_or((crate::ai::AuthStatus::Unauthenticated, None));
        if let Some(s) = sub {
            ev.push(if s.plan.is_empty() {
                "ChatGPT authentication".into()
            } else {
                format!("ChatGPT plan: {}", s.plan)
            });
        }
        out.push(Detection {
            provider: Codex,
            status,
            evidence: ev,
            env_var: None,
            base_url: None,
        });
        if let Ok(cfg) = std::fs::read_to_string(codex_dir.join("config.toml")) {
            if cfg.contains("api.z.ai") {
                out.push(Detection {
                    provider: ZaiPlan,
                    status: crate::ai::AuthStatus::Detected,
                    evidence: vec!["Codex config routes through api.z.ai".into()],
                    env_var: None,
                    base_url: None,
                });
            }
        }
    }

    out.extend(copilot::scan(&home));

    // ---- Gemini CLI ----
    let gem = home.join(".gemini");
    if dir_exists(gem.clone()) {
        let authed = gem.join("oauth_creds.json").is_file();
        out.push(Detection {
            provider: GeminiCli,
            status: if authed {
                crate::ai::AuthStatus::Detected
            } else {
                crate::ai::AuthStatus::Unauthenticated
            },
            evidence: vec!["~/.gemini".into()],
            env_var: None,
            base_url: None,
        });
    }

    // ---- install-only assistants ----
    let mut push_dir = |p: Provider, path: PathBuf, note: &str| {
        if path.exists() {
            out.push(Detection {
                provider: p,
                status: crate::ai::AuthStatus::Detected,
                evidence: vec![note.into()],
                env_var: None,
                base_url: None,
            });
        }
    };
    push_dir(Cursor, home.join(".cursor"), "~/.cursor");
    push_dir(Cursor, home.join(".config/Cursor"), "~/.config/Cursor");
    push_dir(
        Windsurf,
        home.join(".codeium/windsurf"),
        "~/.codeium/windsurf",
    );
    push_dir(QwenCode, home.join(".qwen"), "~/.qwen");
    push_dir(
        OpenCode,
        home.join(".config/opencode"),
        "~/.config/opencode",
    );
    if crate::linux::which("q").is_some() || home.join(".aws/amazonq").exists() {
        out.push(Detection {
            provider: AmazonQ,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["Amazon Q CLI / ~/.aws/amazonq".into()],
            env_var: None,
            base_url: None,
        });
    }
    if crate::linux::which("kimi").is_some() {
        out.push(Detection {
            provider: KimiPlan,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["kimi CLI on PATH".into()],
            env_var: None,
            base_url: None,
        });
    }

    // ---- API providers: environment-variable names only ----
    for p in Provider::ALL.iter().copied() {
        if let Some(sp) = crate::ai::api_providers::spec(p) {
            if let Some(var) = sp.key_env.iter().find(|v| {
                std::env::var(v)
                    .map(|x| !x.trim().is_empty())
                    .unwrap_or(false)
            }) {
                out.push(Detection {
                    provider: p,
                    status: crate::ai::AuthStatus::Detected,
                    evidence: vec![format!("{var} is set (value not read)")],
                    env_var: Some((*var).to_string()),
                    base_url: None,
                });
            }
        }
    }
    if std::env::var("OPENROUTER_API_KEY")
        .map(|x| !x.trim().is_empty())
        .unwrap_or(false)
    {
        out.push(Detection {
            provider: OpenRouter,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["OPENROUTER_API_KEY is set (value not read)".into()],
            env_var: Some("OPENROUTER_API_KEY".into()),
            base_url: None,
        });
    }

    // ---- local servers (binary/config presence; the worker probes the port) ----
    if crate::linux::which("ollama").is_some() || dir_exists(home.join(".ollama")) {
        out.push(Detection {
            provider: Ollama,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["ollama binary / ~/.ollama".into()],
            env_var: None,
            base_url: None,
        });
    }
    if dir_exists(home.join(".lmstudio")) {
        out.push(Detection {
            provider: LmStudio,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["~/.lmstudio".into()],
            env_var: None,
            base_url: None,
        });
    }
    if crate::linux::which("llama-server").is_some() || crate::linux::which("llama-cli").is_some() {
        out.push(Detection {
            provider: LlamaCpp,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["llama-server/llama-cli on PATH".into()],
            env_var: None,
            base_url: None,
        });
    }
    if crate::linux::which("vllm").is_some() {
        out.push(Detection {
            provider: Vllm,
            status: crate::ai::AuthStatus::Detected,
            evidence: vec!["vllm on PATH".into()],
            env_var: None,
            base_url: None,
        });
    }
    out
}

/// Create auto-detected account candidates from scan results. One account per provider,
/// skipping providers that already have an account. Accounts for env-var keys reference
/// the variable by name; nothing secret is copied.
pub fn auto_accounts(
    dets: &[Detection],
    cfg: &crate::ai::store::AiConfig,
) -> Vec<crate::ai::Account> {
    let mut seen: std::collections::BTreeSet<Provider> =
        cfg.accounts.iter().map(|a| a.provider).collect();
    let mut accounts = vec![];
    for d in dets {
        if seen.contains(&d.provider) || d.status != crate::ai::AuthStatus::Detected {
            continue;
        }
        seen.insert(d.provider);
        let mut a = crate::ai::Account::new(d.provider, crate::ai::provider_name(d.provider));
        a.manual = false;
        a.env_var = d.env_var.clone();
        a.base_url = d.base_url.clone().or_else(|| local_default(d.provider));
        // assistant CLIs keep their own auth; no base URL needed
        if matches!(
            d.provider,
            ClaudeCode | Codex | Copilot | GeminiCli | ZaiPlan
        ) {
            a.base_url = None;
        }
        accounts.push(a);
    }
    accounts
}

fn local_default(p: Provider) -> Option<String> {
    match p {
        Ollama | LmStudio | LlamaCpp | Vllm => Some(crate::ai::local::default_url(p).to_string()),
        _ => None,
    }
}
