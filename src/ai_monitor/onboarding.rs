//! Provider onboarding: installation detection helpers and terminal-based,
//! user-confirmed installation (Sections 22/23.4). Nothing here ever installs
//! automatically, escalates privileges, or runs a command the user has not seen
//! and confirmed in the GUI modal (or copy-pasted in the CLI).
use crate::linux::which;
use std::process::{Command, Stdio};

/// A detected terminal emulator; it knows how it must receive the command.
#[derive(Clone, Debug)]
pub struct Terminal {
    pub program: String,
}

impl Terminal {
    /// argv that opens a new window running `script` in bash.
    pub fn argv_for(&self, script: &str) -> Vec<String> {
        let p = self.program.as_str();
        // Each emulator has its own argument convention; `bash -c` keeps quoting in one place.
        match p {
            "gnome-terminal" => vec![
                p.into(),
                "--".into(),
                "bash".into(),
                "-c".into(),
                script.into(),
            ],
            "konsole" | "tilix" => vec![
                p.into(),
                "-e".into(),
                "bash".into(),
                "-c".into(),
                script.into(),
            ],
            "kitty" | "foot" => vec![p.into(), "bash".into(), "-c".into(), script.into()],
            "alacritty" => vec![
                p.into(),
                "-e".into(),
                "bash".into(),
                "-c".into(),
                script.into(),
            ],
            "xfce4-terminal" => vec![
                p.into(),
                "-x".into(),
                "bash".into(),
                "-c".into(),
                script.into(),
            ],
            _ => vec![
                p.into(),
                "-e".into(),
                "bash".into(),
                "-c".into(),
                script.into(),
            ],
        }
    }
}

/// Probe the user's environment for the best available terminal emulator.
/// `$TERMINAL` wins, then the desktop's default, then a known-emulator survey.
pub fn detect() -> Option<Terminal> {
    if let Ok(t) = std::env::var("TERMINAL") {
        let name = t.split('/').next_back().unwrap_or("").to_string();
        if !name.is_empty() && (which(&t).is_some() || which(&name).is_some()) {
            return Some(Terminal {
                program: if which(&t).is_some() { t } else { name },
            });
        }
    }
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_uppercase();
    let preferred: &[&str] =
        if desktop.contains("GNOME") || desktop.contains("UNITY") || desktop.contains("CINNAMON") {
            &["gnome-terminal", "konsole", "foot", "x-terminal-emulator"]
        } else if desktop.contains("KDE") {
            &["konsole", "gnome-terminal", "foot", "x-terminal-emulator"]
        } else {
            &["x-terminal-emulator", "gnome-terminal", "konsole", "foot"]
        };
    for n in preferred {
        if which(n).is_some() {
            return Some(Terminal {
                program: (*n).into(),
            });
        }
    }
    for n in [
        "gnome-terminal",
        "konsole",
        "kitty",
        "alacritty",
        "xfce4-terminal",
        "foot",
        "tilix",
        "xterm",
        "x-terminal-emulator",
    ] {
        if which(n).is_some() {
            return Some(Terminal { program: n.into() });
        }
    }
    None
}

/// Build the visible, confirmable shell script for one installation method.
pub fn install_script(method_label: &str, command: &str, verify_command: &str) -> String {
    format!(
        concat!(
            "echo 'SystemMonitor — provider installation';\n",
            "echo;\n",
            "echo 'Method : {label}';\n",
            "echo 'Command: {cmd}';\n",
            "echo;\n",
            "printf 'Proceed with installation? [y/N] ';\n",
            "read -r reply;\n",
            "case \"$reply\" in\n",
            "  y|Y|yes|YES)\n",
            "    echo '--- installation output ---------------------------';\n",
            "    {cmd} && echo '✔ Installation finished.' || echo '✘ Installation failed (see the output above).';\n",
            "    echo '----------------------------------------------------';\n",
            "    echo 'Verifying…';\n",
            "    {verify} && echo '✔ Verified: the executable is available.' || echo '✘ Not found on PATH yet — open a new terminal or check the notes.';\n",
            "    ;;\n",
            "  *) echo 'Cancelled — nothing was installed.';;\n",
            "esac;\n",
            "echo;\n",
            "printf 'Press Enter to close this window…';\n",
            "read -r _\n"
        ),
        label = method_label.replace('\'', ""),
        cmd = command,
        verify = verify_command
    )
}

/// Build the script for an interactive authentication command (official flow only).
pub fn auth_script(command: &str) -> String {
    format!(
        concat!(
            "echo 'SystemMonitor — provider authentication';\n",
            "echo 'This runs the provider\\'s own sign-in flow: {cmd}';\n",
            "echo 'SystemMonitor never sees or stores your credentials.';\n",
            "echo;\n",
            "{cmd};\n",
            "echo;\n",
            "printf 'Press Enter to close this window…';\n",
            "read -r _\n"
        ),
        cmd = command
    )
}

/// Launch a script in a new terminal window (non-blocking). Returns Err when no
/// compatible emulator exists or the spawn failed — the caller then shows the
/// command with a Copy button instead.
pub fn launch_script(term: &Terminal, script: &str) -> Result<(), String> {
    let argv = term.argv_for(script);
    let (prog, args) = argv.split_first().ok_or("empty command")?;
    Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("could not open {}: {e}", term.program))
}

/// Open a documentation URL with the system opener (detached; never blocks).
pub fn open_docs(url: &str) -> Result<(), String> {
    // url comes from our own provider constants; still guarded to a plain https URL
    if !url.starts_with("https://") {
        return Err("refusing to open a non-https URL".into());
    }
    let opener = which("xdg-open").ok_or("no xdg-open available")?;
    Command::new(opener)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_conventions_per_terminal() {
        let t = |p: &str| Terminal { program: p.into() };
        assert_eq!(
            t("gnome-terminal").argv_for("X"),
            vec!["gnome-terminal", "--", "bash", "-c", "X"]
        );
        assert_eq!(
            t("konsole").argv_for("X"),
            vec!["konsole", "-e", "bash", "-c", "X"]
        );
        assert_eq!(t("kitty").argv_for("X"), vec!["kitty", "bash", "-c", "X"]);
        assert_eq!(
            t("alacritty").argv_for("X"),
            vec!["alacritty", "-e", "bash", "-c", "X"]
        );
        assert_eq!(
            t("xfce4-terminal").argv_for("X"),
            vec!["xfce4-terminal", "-x", "bash", "-c", "X"]
        );
        assert_eq!(t("foot").argv_for("X"), vec!["foot", "bash", "-c", "X"]);
        assert_eq!(
            t("xterm").argv_for("X"),
            vec!["xterm", "-e", "bash", "-c", "X"]
        );
        assert_eq!(
            t("tilix").argv_for("X"),
            vec!["tilix", "-e", "bash", "-c", "X"]
        );
    }

    #[test]
    fn install_script_shows_command_and_asks_for_confirmation() {
        let s = install_script(
            "npm (official)",
            "npm install -g @openai/codex",
            "codex --version",
        );
        assert!(s.contains("npm install -g @openai/codex"));
        assert!(s.contains("Proceed with installation? [y/N]"));
        assert!(s.contains("Cancelled"));
        assert!(
            s.contains("codex --version"),
            "verification step is part of the script"
        );
        assert!(!s.contains("sudo"), "never escalates privileges");
    }

    #[test]
    fn auth_script_never_embeds_secrets() {
        let s = auth_script("codex login");
        assert!(s.contains("codex login"));
        assert!(s.contains("never sees or stores"));
    }

    #[test]
    fn docs_urls_must_be_https() {
        assert!(open_docs("http://example.com").is_err());
        assert!(open_docs("file:///etc/passwd").is_err());
    }
}
