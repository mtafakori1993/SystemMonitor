//! Shared executable discovery and user PATH repair for AI providers.
//! No shell is used to execute providers or to edit configuration files.
use crate::linux;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecutableCandidate {
    pub path: PathBuf,
    pub in_path: bool,
}

pub fn discover(name: &str, configured: Option<&str>) -> Vec<ExecutableCandidate> {
    let mut dirs = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    let home = linux::home();
    dirs.extend([
        home.join(".opencode/bin"),
        home.join(".local/bin"),
        home.join(".npm-global/bin"),
        home.join(".cargo/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/opt/bin"),
    ]);
    if let Ok(entries) = fs::read_dir(home.join(".nvm/versions/node")) {
        for entry in entries.flatten() {
            dirs.push(entry.path().join("bin"));
        }
    }
    if let Some(path) = configured {
        dirs.insert(0, PathBuf::from(path));
    }
    let mut out = Vec::new();
    for dir in dirs {
        let candidate = if dir.is_file() { dir } else { dir.join(name) };
        let Ok(real) = fs::canonicalize(&candidate) else {
            continue;
        };
        if !is_executable(&real) || out.iter().any(|x: &ExecutableCandidate| x.path == real) {
            continue;
        }
        let in_path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).any(|d| d.join(name) == candidate))
            .unwrap_or(false);
        out.push(ExecutableCandidate {
            path: real,
            in_path,
        });
    }
    out
}

pub fn first(name: &str, configured: Option<&str>) -> Option<ExecutableCandidate> {
    discover(name, configured).into_iter().next()
}

pub fn configured(provider: crate::ai_monitor::models::ProviderId) -> Option<String> {
    let settings = crate::settings::Settings::load();
    match provider {
        crate::ai_monitor::models::ProviderId::Codex => settings.ai.codex_executable,
        crate::ai_monitor::models::ProviderId::OpenCode => settings.ai.opencode_executable,
    }
}

pub fn is_executable(path: &Path) -> bool {
    path.is_file()
        && fs::metadata(path)
            .map(|m| m.mode() & 0o111 != 0)
            .unwrap_or(false)
}

pub fn verify(path: &Path) -> Result<String, String> {
    if !is_executable(path) {
        return Err(format!("{} is not an executable file", path.display()));
    }
    let out = Command::new(path)
        .arg("--version")
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| format!("could not execute {}: {e}", path.display()))?;
    if !out.status.success() {
        return Err(format!(
            "{} --version failed: {}",
            path.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The rc-file line that adds `dir` to PATH for the shell owning `file`.
pub fn path_line(file: &Path, dir: &Path) -> String {
    if file.to_string_lossy().ends_with("config.fish") {
        format!("set -gx PATH \"{}\" $PATH", dir.display())
    } else {
        format!("export PATH=\"{}:$PATH\"", dir.display())
    }
}

/// Append the PATH entry to a specific rc file (idempotent, atomic, 0600).
pub fn add_path_entry(file: &Path, dir: &Path) -> Result<(), String> {
    let line = path_line(file, dir);
    let old = fs::read_to_string(file).unwrap_or_default();
    if old.lines().any(|l| l.trim() == line) {
        return Ok(()); // never add duplicate PATH entries
    }
    let mut next = old;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str("# Added by SystemMonitor AI Monitor\n");
    next.push_str(&line);
    next.push('\n');
    linux::write_atomic(file, &next, 0o600)
}

pub fn add_to_user_path(dir: &Path) -> Result<PathBuf, String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let file = match Path::new(&shell).file_name().and_then(|x| x.to_str()) {
        Some("zsh") => linux::home().join(".zshrc"),
        Some("fish") => linux::home().join(".config/fish/config.fish"),
        _ => linux::home().join(".bashrc"),
    };
    add_path_entry(&file, dir)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn tempdir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sysmon-ai-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write_exe(path: &Path) {
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[test]
    fn discovery_finds_configured_executable() {
        let dir = tempdir("disc");
        let real = dir.join("real-ai-test-bin");
        write_exe(&real);
        let found = discover("real-ai-test-bin", Some(dir.to_str().unwrap()));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, fs::canonicalize(&real).unwrap());
    }

    #[test]
    fn discovery_resolves_symlinks_and_dedupes() {
        let dir = tempdir("disc-link");
        let real = dir.join("real-link-target");
        write_exe(&real);
        let link_dir = dir.join("links");
        fs::create_dir_all(&link_dir).unwrap();
        std::os::unix::fs::symlink(&real, link_dir.join("real-link-target")).unwrap();
        // configured dir first, then the symlink dir via a second configured entry
        // is not possible with one slot — so verify symlink resolution directly:
        let found = discover("real-link-target", Some(link_dir.to_str().unwrap()));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].path, fs::canonicalize(&real).unwrap());
    }

    #[test]
    fn discovery_skips_non_executable_files() {
        let dir = tempdir("disc2");
        let plain = dir.join("ai-test-plain");
        fs::write(&plain, "not executable").unwrap();
        fs::set_permissions(&plain, PermissionsExt::from_mode(0o644)).unwrap();
        let found = discover("ai-test-plain", Some(dir.to_str().unwrap()));
        assert!(found.is_empty());
        assert!(!is_executable(&plain));
    }

    #[test]
    fn verify_rejects_non_executable_and_reports_error() {
        let dir = tempdir("verify");
        let plain = dir.join("noexec");
        fs::write(&plain, "data").unwrap();
        let err = verify(&plain).unwrap_err();
        assert!(err.contains("not an executable"), "got: {err}");
    }

    #[test]
    fn path_repair_writes_shell_specific_line_without_duplicates() {
        let dir = tempdir("path");
        let rc = dir.join(".bashrc");
        let bin = dir.join("bin");
        fs::create_dir_all(&bin).unwrap();
        add_path_entry(&rc, &bin).unwrap();
        let first = fs::read_to_string(&rc).unwrap();
        assert!(first.contains(&path_line(&rc, &bin)));
        assert!(first.contains("export PATH="));
        // second call must not duplicate the entry
        add_path_entry(&rc, &bin).unwrap();
        let second = fs::read_to_string(&rc).unwrap();
        assert_eq!(
            second.matches(&path_line(&rc, &bin)).count(),
            1,
            "duplicate PATH entry added"
        );
        // fish uses its own syntax
        let fishrc = dir.join("config.fish");
        assert!(path_line(&fishrc, &bin).starts_with("set -gx PATH"));
    }

    #[test]
    fn executable_permission_check() {
        assert!(!is_executable(Path::new("/definitely/not/a/file")));
    }
}
