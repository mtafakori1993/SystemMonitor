//! Small helpers shared by the AI Monitor providers: bounded process execution,
//! minimal TOML/JSONC reading and sensitive-data redaction.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Run a program with a hard timeout (poll + kill). Never runs through a shell.
pub fn run_with_timeout(
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    run_with_timeout_in(None, prog, args, timeout)
}

/// Like [`run_with_timeout`] but with a working directory (project-scoped CLIs).
pub fn run_with_timeout_in(
    dir: Option<&str>,
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(prog);
    cmd.args(args).env("LC_ALL", "C").stdin(Stdio::null());
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    // Own process group: on timeout the whole tree dies, so helper daemons cannot
    // inherit our stdout/stderr pipes and block `wait_with_output` forever.
    use std::os::unix::process::CommandExt;
    let mut child = cmd
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{prog}: {e}"))?;
    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(_) => break,
            None if Instant::now() >= deadline => {
                kill_process_group(child.id());
                timed_out = true;
                break;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let mut out = child.wait_with_output().map_err(|e| e.to_string())?;
    if timed_out {
        // The buffers may be partial; mark the run so callers treat it as a failure.
        out.stdout.clear();
        out.stderr.clear();
        return Err(format!(
            "{prog} did not finish within {}",
            timeout.as_secs_f64()
        ));
    }
    Ok(out)
}

/// stdout of a bounded run, trimmed; Err on non-zero exit or failure.
pub fn run_trim(prog: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let out = run_with_timeout(prog, args, timeout)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("{prog} exited with {}", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Combined stdout+stderr of a bounded run (some CLIs print status to stderr).
pub fn run_trim_combined(prog: &str, args: &[&str], timeout: Duration) -> Result<String, String> {
    let out = run_with_timeout(prog, args, timeout)?;
    if !out.status.success() {
        return Err(format!("{prog} exited with {}", out.status));
    }
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if text.is_empty() {
        text = err;
    }
    Ok(text)
}

/// stdout of a bounded run in a specific directory; Err on non-zero exit.
pub fn run_trim_in(
    dir: &str,
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let out = run_with_timeout_in(Some(dir), prog, args, timeout)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            format!("{prog} exited with {}", out.status)
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Combined output of a bounded run in a specific directory.
pub fn run_trim_combined_in(
    dir: &str,
    prog: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let out = run_with_timeout_in(Some(dir), prog, args, timeout)?;
    if !out.status.success() {
        return Err(format!("{prog} exited with {}", out.status));
    }
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if text.is_empty() {
        text = err;
    }
    Ok(text)
}

/// Read the first double-quoted (or bare) value for `key` in a minimal TOML document.
/// Understands `key = "value"` lines; ignores sections and everything else. Good
/// enough for Codex's config.toml without adding a TOML dependency.
pub fn toml_get(text: &str, key: &str) -> Option<String> {
    let want = format!("{key} =");
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with(&want) {
            let v = t[want.len()..].trim();
            return Some(v.trim_matches('"').to_string());
        }
    }
    None
}

/// Quoted names of `[section."name"]` tables whose `key` equals `value`
/// (e.g. Codex trusted projects).
pub fn toml_sections_with(text: &str, section: &str, key: &str, value: &str) -> Vec<String> {
    let mut out = vec![];
    let mut current: Option<String> = None;
    let prefix = format!("{section}.");
    let want = format!("{key} = \"{value}\"");
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            let inner = &t[1..t.len() - 1];
            current = inner
                .strip_prefix(&prefix)
                .map(|n| n.trim_matches('"').to_string());
            continue;
        }
        if let Some(name) = &current
            && !name.is_empty()
            && t == want
            && !out.contains(name)
        {
            out.push(name.clone());
        }
    }
    out
}

/// Strip `//` line comments and `/* */` block comments from JSONC so plain JSON parsing works.
/// String literals are respected.
pub fn strip_jsonc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        if c == '"' {
            in_string = true;
            out.push(c);
            continue;
        }
        if c == '/' {
            match chars.peek() {
                Some('/') => {
                    for n in chars.by_ref() {
                        if n == '\n' {
                            out.push('\n');
                            break;
                        }
                    }
                    continue;
                }
                Some('*') => {
                    chars.next();
                    let mut prev = ' ';
                    for n in chars.by_ref() {
                        if prev == '*' && n == '/' {
                            break;
                        }
                        prev = n;
                    }
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

/// True when the path looks like a secret store that must never be read. Referenced by
/// the privacy model documentation; kept as a guard helper for future sources.
#[allow(dead_code)]
pub fn is_secret_path(p: &Path) -> bool {
    let n = p
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    n == "auth.json"
        || n.ends_with(".key")
        || n.ends_with(".pem")
        || n.contains("token")
        || n.contains("credential")
}

/// Codex home (`$CODEX_HOME`, default `~/.codex`).
pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::linux::home().join(".codex"))
}

/// OpenCode data root (`$XDG_DATA_HOME/opencode`, default `~/.local/share/opencode`).
pub fn opencode_data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::linux::home().join(".local/share"))
        .join("opencode")
}

/// SIGKILL a whole process group (negative pid); used for provider CLIs that spawn
/// helper daemons which would otherwise hold our pipes open after a timeout kill.
fn kill_process_group(pid: u32) {
    unsafe {
        libc::kill(-(pid as i32), libc::SIGKILL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_minimal_reader() {
        let doc = "model = \"gpt-6-luna\"\nmodel_reasoning_effort = \"medium\"\n[tui]\nx = 1\n\n[projects.\"/home/u/proj\"]\ntrust_level = \"trusted\"\n\n[projects.\"/other\"]\ntrust_level = \"untrusted\"\n";
        assert_eq!(toml_get(doc, "model"), Some("gpt-6-luna".into()));
        assert_eq!(toml_get(doc, "missing"), None);
        let trusted = toml_sections_with(doc, "projects", "trust_level", "trusted");
        assert_eq!(trusted, vec!["/home/u/proj".to_string()]);
    }

    #[test]
    fn jsonc_stripping_keeps_strings() {
        let j = "{\"a\": 1, // comment with \"// inside\"\n  \"b\": \"url://x/*y*\", /* block\n   comment */ \"c\": [1, 2]}";
        let v: serde_json::Value = serde_json::from_str(&strip_jsonc(j)).unwrap();
        assert_eq!(v["b"], "url://x/*y*");
        assert_eq!(v["c"][1], 2);
    }

    #[test]
    fn secret_paths_are_recognized() {
        assert!(is_secret_path(Path::new("/home/u/.codex/auth.json")));
        assert!(is_secret_path(Path::new("/x/my.token")));
        assert!(!is_secret_path(Path::new("/home/u/.codex/config.toml")));
    }

    #[test]
    fn timeout_kills_hanging_process() {
        let t = Instant::now();
        let r = run_trim("sleep", &["30"], Duration::from_millis(400));
        assert!(r.is_err());
        assert!(t.elapsed() < Duration::from_secs(5));
    }
}
