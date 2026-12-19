//! Query client for OpenCode's local SQLite store.
//!
//! Phase 1 deliberately does **not** embed SQLite: the project avoids C dependencies
//! (static builds, docs/ARCHITECTURE.md) and OpenCode itself ships a supported,
//! documented read interface — `opencode db '<sql>' --format json`. Queries are
//! read-only SELECTs against that CLI; the database file is never opened directly.
use crate::ai_monitor::util;
use serde_json::Value;
use std::path::PathBuf;
use std::time::Duration;

/// Database file path (existence check only — the file is never read here).
pub fn db_path() -> PathBuf {
    util::opencode_data_home().join("opencode.db")
}

/// Run one read-only query through OpenCode's own CLI and parse the JSON array.
pub fn query(exe: &str, sql: &str) -> Result<Vec<Value>, String> {
    let out = util::run_trim(exe, &[sql, "--format", "json"], Duration::from_secs(90))?;
    if out.trim().is_empty() {
        return Ok(vec![]);
    }
    let v: Value = serde_json::from_str(&out).map_err(|e| format!("opencode db output: {e}"))?;
    match v {
        Value::Array(a) => Ok(a),
        other => Err(format!("unexpected opencode db output: {other}")),
    }
}

/// JSON value → f64 that also accepts numeric strings (SQLite text columns).
pub fn f64_of(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// JSON value → u64 that also accepts numeric strings.
pub fn u64_of(v: Option<&Value>) -> Option<u64> {
    f64_of(v).map(|f| f.max(0.0) as u64)
}

/// JSON value → string that also renders numbers (SQLite TEXT/INTEGER mix).
pub fn str_of(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_string_coercion() {
        let j = json!({"a": 12, "b": "34.5", "c": "not-a-number", "d": null, "e": "-2"});
        assert_eq!(u64_of(Some(&j["a"])), Some(12));
        assert_eq!(f64_of(Some(&j["b"])), Some(34.5));
        assert_eq!(u64_of(Some(&j["c"])), None);
        assert_eq!(u64_of(Some(&j["d"])), None);
        assert_eq!(u64_of(Some(&j["e"])), Some(0), "negative clamps to 0");
        assert_eq!(str_of(Some(&j["a"])), Some("12".into()));
    }

    #[test]
    fn db_path_under_data_home() {
        // no env manipulation: just the shape
        assert!(db_path().to_string_lossy().contains("opencode"));
    }
}
