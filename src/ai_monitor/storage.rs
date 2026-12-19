//! Local history for normalized AI Monitor records: append-only JSONL files with
//! bounded growth, schema-versioned records, dedup on compaction, JSON export and
//! explicit deletion. Files live in a 0700 directory with 0600 permissions
//! (same policy as `store.rs`); no external database is introduced.
//!
//! * Append: one JSON record per line.
//! * Read: newest-first windowed read for UI/CLI (chunked backwards scan).
//! * Retention: when a file exceeds the byte budget or holds records older than the
//!   retention window, it is compacted atomically (dedup by id, newest wins).
//! * Recovery: malformed lines are skipped and counted; a truncated last line is
//!   ignored (the writer appends whole lines, so only a torn tail can occur).
use crate::ai_monitor::models::StorageStats;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const EVENTS: &str = "events.jsonl";
pub const SESSIONS: &str = "sessions.jsonl";
pub const USAGE: &str = "usage.jsonl";
pub const RESOURCES: &str = "resources.jsonl";
pub const FAILURES: &str = "failures.jsonl";
pub const DIAGNOSTICS: &str = "diagnostics.jsonl";

pub const ALL_FILES: [&str; 6] = [EVENTS, SESSIONS, USAGE, RESOURCES, FAILURES, DIAGNOSTICS];

/// Bounded history store for one directory.
pub struct Store {
    dir: PathBuf,
}

impl Store {
    /// Create/ensure the store directory (0700). Never panics.
    pub fn new(dir: PathBuf) -> Store {
        let _ = fs::create_dir_all(&dir);
        let _ = fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
        Store { dir }
    }

    /// Store directory (used by tests to clean up).
    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.join(file)
    }

    /// Append records as JSONL lines. Returns the number of lines written.
    pub fn append<T: Serialize>(&self, file: &str, records: &[T]) -> usize {
        if records.is_empty() {
            return 0;
        }
        let mut out = String::new();
        for r in records {
            if let Ok(line) = serde_json::to_string(r) {
                out.push_str(&line);
                out.push('\n');
            }
        }
        self.append_raw(file, out.as_bytes())
    }

    /// Raw append (`O_APPEND`), files created 0600. Monitoring history is re-derivable
    /// from providers, so no fsync-per-line; durability follows the sampler's trade-off.
    pub fn append_raw(&self, file: &str, bytes: &[u8]) -> usize {
        use std::os::unix::fs::OpenOptionsExt;
        let p = self.path(file);
        let res = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&p)
            .and_then(|mut f| f.write_all(bytes));
        match res {
            Ok(()) => bytes.iter().filter(|b| **b == b'\n').count(),
            Err(_) => 0,
        }
    }

    /// Newest-first read of up to `limit` records; malformed lines are skipped.
    pub fn read_recent<T: DeserializeOwned>(&self, file: &str, limit: usize) -> Vec<T> {
        use std::io::{Read, Seek, SeekFrom};
        let p = self.path(file);
        let Ok(mut f) = fs::File::open(&p) else {
            return vec![];
        };
        let Ok(len) = f.metadata().map(|m| m.len()) else {
            return vec![];
        };
        let mut lines_rev: Vec<String> = Vec::new();
        let chunk = 64 * 1024;
        let mut pos = len;
        // Bytes of the not-yet-complete line at the boundary between this chunk and
        // the next (earlier) chunk; they belong to the line completed there.
        let mut pending: Vec<u8> = Vec::new();
        let emit = |data: &[u8], lines_rev: &mut Vec<String>| {
            for part in data.split(|b| *b == b'\n').rev() {
                if !part.is_empty() {
                    lines_rev.push(String::from_utf8_lossy(part).into_owned());
                }
            }
        };
        while pos > 0 && lines_rev.len() <= limit + 4096 {
            let start = pos.saturating_sub(chunk);
            let n = (pos - start) as usize;
            let mut buf = vec![0u8; n];
            if f.seek(SeekFrom::Start(start)).is_err() || f.read_exact(&mut buf).is_err() {
                break;
            }
            if start == 0 {
                // file start: the first bytes complete the pending line and everything is emitted
                let mut data = buf;
                data.extend_from_slice(&pending);
                emit(&data, &mut lines_rev);
                break;
            }
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    // lines after the first newline are complete once the pending bytes follow
                    let mut data = buf[i + 1..].to_vec();
                    data.extend_from_slice(&pending);
                    emit(&data, &mut lines_rev);
                    pending = buf[..=i].to_vec();
                }
                None => {
                    // the whole chunk is inside one line; carry it
                    let mut data = buf;
                    data.extend_from_slice(&pending);
                    pending = data;
                }
            }
            pos = start;
            if lines_rev.len() > limit {
                break;
            }
        }
        let mut out = Vec::with_capacity(limit);
        for line in lines_rev.into_iter().take(limit) {
            if out.len() >= limit {
                break;
            }
            if let Ok(v) = serde_json::from_str::<T>(&line) {
                out.push(v);
            }
        }
        out
    }

    /// File sizes and totals for the Audit view.
    pub fn stats(&self, retention_days: u32, max_bytes: u64) -> StorageStats {
        let mut files = vec![];
        let mut total = 0u64;
        let mut oldest = None;
        for f in ALL_FILES {
            let p = self.path(f);
            let size = fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
            if size > 0 {
                files.push((f.to_string(), size));
                total += size;
            }
        }
        // oldest record time from the events file's first (oldest) line, best effort
        if let Ok(first) = fs::read_to_string(self.path(EVENTS))
            && let Some(line) = first.lines().next()
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(line)
        {
            oldest = v.get("ts_secs").and_then(|t| t.as_u64());
        }
        StorageStats {
            dir: self.dir.display().to_string(),
            files,
            total_bytes: total,
            oldest_secs: oldest,
            retention_days,
            max_bytes,
        }
    }

    /// Enforce retention: drop records older than `retention_days`, compact files that
    /// exceed `max_bytes` (dedup by id, newest wins), and cap total lines per file.
    /// Returns human notes about what was removed (for diagnostics).
    pub fn enforce_retention(&self, retention_days: u32, max_bytes: u64, now: u64) -> Vec<String> {
        let mut notes = vec![];
        let cutoff = now.saturating_sub(retention_days as u64 * 86400);
        for f in ALL_FILES {
            let p = self.path(f);
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            let original_bytes = text.len() as u64;
            let ts_of = |line: &str| {
                serde_json::from_str::<serde_json::Value>(line)
                    .ok()
                    .and_then(|v| {
                        v.get("ts_secs")
                            .and_then(|t| t.as_u64())
                            .or_else(|| v.get("captured_secs").and_then(|t| t.as_u64()))
                            .or_else(|| v.get("updated_secs").and_then(|t| t.as_u64()))
                            .or_else(|| v.get("generated_secs").and_then(|t| t.as_u64()))
                    })
            };
            let mut kept: Vec<&str> = vec![];
            let mut dropped_old = 0usize;
            for line in &lines {
                match ts_of(line) {
                    Some(t) if t < cutoff => dropped_old += 1,
                    _ => kept.push(line),
                }
            }
            // byte-budget compaction with id dedup (newest wins: keep later occurrences)
            let mut compacted = false;
            if original_bytes > max_bytes.max(1) && !kept.is_empty() {
                let mut seen: HashSet<String> = HashSet::new();
                let mut fresh: Vec<&str> = vec![];
                for line in kept.iter().rev() {
                    let id = serde_json::from_str::<serde_json::Value>(line)
                        .ok()
                        .and_then(|v| v.get("id").and_then(|i| i.as_str()).map(|s| s.to_string()));
                    match id {
                        Some(ref id) if !seen.insert(id.clone()) => compacted = true, // older duplicate
                        _ => fresh.push(line),
                    }
                }
                fresh.reverse();
                kept = fresh;
            }
            // hard line cap keeps a runaway file bounded even when ids are unique
            const MAX_LINES: usize = 20_000;
            if kept.len() > MAX_LINES {
                kept = kept[kept.len() - MAX_LINES..].to_vec();
                compacted = true;
            }
            if dropped_old > 0 || compacted {
                let new_text = if kept.is_empty() {
                    String::new()
                } else {
                    format!("{}\n", kept.join("\n"))
                };
                if crate::linux::write_atomic(&p, &new_text, 0o600).is_ok() {
                    notes.push(format!(
                        "{f}: removed {dropped_old} expired, compacted to {} records",
                        kept.len()
                    ));
                } else {
                    notes.push(format!("{f}: compaction failed; keeping the file as-is"));
                }
            }
        }
        notes
    }

    /// Export every record as one pretty JSON document (Audit view / CLI export).
    pub fn export_all(&self, out: &Path, generated_secs: u64) -> Result<String, String> {
        let mut doc = serde_json::Map::new();
        doc.insert(
            "schema_version".into(),
            serde_json::Value::from(crate::ai_monitor::models::SCHEMA_VERSION),
        );
        doc.insert(
            "generated_secs".into(),
            serde_json::Value::from(generated_secs),
        );
        for f in ALL_FILES {
            let v: Vec<serde_json::Value> = self.read_recent(f, 50_000);
            doc.insert(
                f.trim_end_matches(".jsonl").to_string(),
                serde_json::Value::Array(v),
            );
        }
        let text = serde_json::to_string_pretty(&serde_json::Value::Object(doc))
            .map_err(|e| e.to_string())?;
        crate::linux::write_atomic(out, &text, 0o600)?;
        Ok(out.display().to_string())
    }

    /// Explicit user-initiated deletion of all history.
    pub fn delete_all(&self) -> Result<usize, String> {
        let mut n = 0;
        for f in ALL_FILES {
            if fs::remove_file(self.path(f)).is_ok() {
                n += 1;
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
    struct Rec {
        id: String,
        ts_secs: u64,
        value: String,
    }

    fn tmp(tag: &str) -> Store {
        let d = std::env::temp_dir().join(format!("sysmon-aistore-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        Store::new(d)
    }

    fn rec(id: &str, ts: u64) -> Rec {
        Rec {
            id: id.into(),
            ts_secs: ts,
            value: format!("v-{id}"),
        }
    }

    #[test]
    fn append_and_read_recent_order() {
        let s = tmp("basic");
        let recs: Vec<Rec> = (0..5).map(|i| rec(&format!("r{i}"), 1000 + i)).collect();
        assert_eq!(s.append(EVENTS, &recs), 5);
        let got: Vec<Rec> = s.read_recent(EVENTS, 3);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].id, "r4", "newest first");
        assert_eq!(got[2].id, "r2");
        let all: Vec<Rec> = s.read_recent(EVENTS, 100);
        assert_eq!(all.len(), 5);
        let _ = fs::remove_dir_all(s.dir());
    }

    #[test]
    fn malformed_and_torn_lines_are_skipped() {
        let s = tmp("bad");
        s.append(EVENTS, &[rec("a", 1)]);
        s.append_raw(EVENTS, b"{broken\n");
        s.append(EVENTS, &[rec("b", 2)]);
        s.append_raw(EVENTS, b"{\"id\":\"torn\""); // no trailing newline
        let got: Vec<Rec> = s.read_recent(EVENTS, 10);
        assert_eq!(
            got,
            vec![rec("b", 2), rec("a", 1)],
            "bad lines dropped, good ones kept"
        );
        let _ = fs::remove_dir_all(s.dir());
    }

    #[test]
    fn retention_drops_expired_and_compacts_duplicates() {
        let s = tmp("ret");
        let now = 100_000_000u64;
        let recs = vec![
            rec("old", now - 30 * 86400),
            rec("fresh", now - 61),
            rec("fresh", now - 60),
        ];
        s.append(EVENTS, &recs);
        // oversize: many unique records push the file past the byte budget
        let many: Vec<Rec> = (0..2000).map(|i| rec(&format!("m{i}"), now - i)).collect();
        s.append(EVENTS, &many);
        let notes = s.enforce_retention(7, 40_000, now);
        assert!(!notes.is_empty(), "notes reported: {notes:?}");
        let got: Vec<Rec> = s.read_recent(EVENTS, 10_000);
        assert!(!got.iter().any(|r| r.id == "old"), "expired record removed");
        let fresh: Vec<_> = got.iter().filter(|r| r.id == "fresh").collect();
        assert_eq!(
            fresh.len(),
            1,
            "duplicate id deduplicated to the newest copy"
        );
        assert_eq!(fresh[0].ts_secs, now - 60, "newest copy wins");
        assert!(got.iter().any(|r| r.id == "m0"));
        let _ = fs::remove_dir_all(s.dir());
    }

    #[test]
    fn read_recent_spans_chunks_newest_first() {
        let s = tmp("chunks");
        // > 64 KiB so the backwards read must seek across chunk boundaries
        let recs: Vec<Rec> = (0..3000).map(|i| rec(&format!("c{i}"), 5000 + i)).collect();
        s.append(EVENTS, &recs);
        let got: Vec<Rec> = s.read_recent(EVENTS, 3000);
        assert_eq!(got.len(), 3000);
        assert_eq!(got[0].id, "c2999", "newest record is first");
        assert_eq!(got[2999].id, "c0", "oldest record is last");
        let first10: Vec<Rec> = s.read_recent(EVENTS, 10);
        assert_eq!(
            first10[0].id, "c2999",
            "limited window still starts at the newest"
        );
        let _ = fs::remove_dir_all(s.dir());
    }

    #[test]
    fn export_and_delete_all() {
        let s = tmp("exp");
        s.append(EVENTS, &[rec("a", 1)]);
        s.append(USAGE, &[rec("u", 2)]);
        let out = s.dir().join("export.json");
        let p = s.export_all(&out, 5).unwrap();
        assert!(p.ends_with("export.json"));
        let text = fs::read_to_string(&out).unwrap();
        assert!(text.contains("\"events\"") && text.contains("\"usage\""));
        assert!(text.contains("\"schema_version\""));
        let n = s.delete_all().unwrap();
        assert_eq!(n, 2);
        let got: Vec<Rec> = s.read_recent(EVENTS, 10);
        assert!(got.is_empty());
        let _ = fs::remove_dir_all(s.dir());
    }

    #[test]
    fn perms_are_restrictive() {
        use std::os::unix::fs::PermissionsExt;
        let s = tmp("perm");
        s.append(EVENTS, &[rec("a", 1)]);
        let mode = fs::metadata(s.dir()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "store directory is private");
        let fmode = fs::metadata(s.dir().join(EVENTS))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(fmode, 0o600, "record files are private");
        let _ = fs::remove_dir_all(s.dir());
    }
}
