//! GitHub Copilot and install-detection helpers for other coding assistants.
//!
//! Copilot's local state (`~/.config/github-copilot/hosts.json` / `apps.json`) records
//! the logged-in GitHub user. The OAuth token in that file is **never read** — only the
//! presence of the files and the user name are used. GitHub does not document a per-seat
//! Copilot usage API, so no usage/quota data is claimed for it.
use crate::ai::AuthStatus;
use crate::ai::Provider::Copilot;
use crate::ai::detect::Detection;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn copilot_config_dir() -> Option<PathBuf> {
    // XDG first, then the plain home fallback
    let xdg = crate::linux::config_home().join("github-copilot");
    if xdg.is_dir() {
        return Some(xdg);
    }
    let home = crate::linux::home().join(".config/github-copilot");
    home.is_dir().then_some(home)
}

/// The GitHub login from hosts.json/apps.json content (never any token material).
pub fn parse_user(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    // hosts.json: {"github.com": {"user": "octocat", "oauth_token": …}}
    for (_, entry) in v.as_object()?.iter() {
        if let Some(u) = entry.get("user").and_then(Value::as_str) {
            return Some(u.to_string());
        }
    }
    None
}

/// Detection entries for Copilot and the assistants detected purely by config presence.
pub fn scan(home: &Path) -> Vec<Detection> {
    let mut out = vec![];
    if let Some(dir) = copilot_config_dir() {
        let mut ev = vec!["~/.config/github-copilot".into()];
        let user = ["hosts.json", "apps.json"].iter().find_map(|f| {
            std::fs::read_to_string(dir.join(f))
                .ok()
                .and_then(|c| parse_user(&c))
        });
        let status = if user.is_some() {
            AuthStatus::Detected
        } else {
            AuthStatus::Unauthenticated
        };
        if let Some(u) = user {
            ev.push(format!("GitHub user: {u}"));
        }
        out.push(Detection {
            provider: Copilot,
            status,
            evidence: ev,
            env_var: None,
            base_url: None,
        });
    }
    let _ = home;
    out
}
