//! Shared /proc scanning for AI agent processes. One walk per collection pass is
//! shared by every provider; classification (which process belongs to which agent)
//! stays in the provider adapters. Child processes are attributed only through the
//! ppid tree — unrelated system activity is never claimed as agent work.
use super::models::{AgentProcess, ProviderId};
use std::collections::HashMap;
use std::fs;

/// Raw per-process facts read from /proc (metadata only; no environment, no cmdline payload).
#[derive(Clone, Debug, Default)]
pub struct RawProc {
    pub pid: i32,
    pub ppid: i32,
    pub name: String,
    /// Reduced argv: only the short subcommand token (e.g. "app-server"), never full arguments.
    pub subcommand: Option<String>,
    pub exe: String,
    pub ticks: u64,
    pub mem_bytes: u64,
    pub threads: u32,
    pub start_ticks: u64,
    pub read_bytes: Option<u64>,
    pub write_bytes: Option<u64>,
}

#[derive(Default, Debug)]
pub struct ProcScan {
    pub list: Vec<RawProc>,
    pub uptime_secs: u64,
}

/// One /proc walk. Returns None when /proc is unreadable (should not happen on Linux).
pub fn scan() -> Option<ProcScan> {
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(1) as u64;
    let uptime = crate::linux::read_trim("/proc/uptime")
        .and_then(|s| s.split('.').next()?.parse().ok())
        .unwrap_or(0);
    let mut list = Vec::with_capacity(128);
    for e in fs::read_dir("/proc").ok()?.flatten() {
        let fname = e.file_name();
        let Some(pid) = fname.to_str().and_then(|s| s.parse::<i32>().ok()) else {
            continue;
        };
        let dir = e.path();
        let Ok(stat) = fs::read_to_string(dir.join("stat")) else {
            continue;
        };
        // comm may contain spaces/parens: split on the last ')'
        let (Some(lp), Some(rp)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let name = stat[lp + 1..rp].to_string();
        let f: Vec<&str> = stat[rp + 2..].split_whitespace().collect();
        if f.len() < 22 {
            continue;
        }
        let g = |i: usize| f[i].parse::<u64>().unwrap_or(0);
        // cmdline: keep only a short first token as a role hint (argv[1]) when it is plain
        let subcommand = fs::read_to_string(dir.join("cmdline")).ok().and_then(|c| {
            let mut it = c.split('\0').filter(|s| !s.is_empty());
            it.next(); // argv[0]
            let a1 = it.next()?;
            (a1.len() <= 24
                && a1
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)))
            .then(|| a1.to_string())
        });
        let exe = fs::read_link(dir.join("exe"))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (mut read, mut write) = (None, None);
        if let Ok(io) = fs::read_to_string(dir.join("io")) {
            let get = |k: &str| {
                io.lines()
                    .find(|l| l.starts_with(k))
                    .and_then(|l| l.split(':').nth(1))
                    .and_then(|v| v.trim().parse::<u64>().ok())
            };
            read = get("read_bytes");
            write = get("write_bytes");
        }
        list.push(RawProc {
            pid,
            ppid: g(1) as i32,
            name,
            subcommand,
            exe,
            ticks: g(11) + g(12),
            mem_bytes: g(21) * page,
            threads: g(17) as u32,
            start_ticks: g(19),
            read_bytes: read,
            write_bytes: write,
        });
    }
    let _ = hz;
    Some(ProcScan {
        list,
        uptime_secs: uptime,
    })
}

/// Tracks per-pid CPU ticks between passes to compute CPU% (same approach as the
/// system-wide process sampler in `crate::processes`).
#[derive(Default)]
pub struct ProcTracker {
    prev: HashMap<i32, (u64, f64)>, // pid -> (ticks, wall secs at sample)
}

impl ProcTracker {
    /// Build AgentProcess records for processes matched by `direct` (provider binaries)
    /// plus their descendants. `match_fn` returns Some(role_override) for direct agent
    /// processes; children are attributed through the ppid tree only.
    pub fn sample(
        &mut self,
        scan: &ProcScan,
        provider: ProviderId,
        now: u64,
        direct: impl Fn(&RawProc) -> Option<Option<String>>,
    ) -> Vec<AgentProcess> {
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
        let direct_pids: std::collections::HashSet<i32> = scan
            .list
            .iter()
            .filter(|p| direct(p).is_some())
            .map(|p| p.pid)
            .collect();
        let mut child_of: HashMap<i32, Vec<i32>> = HashMap::new();
        for p in &scan.list {
            child_of.entry(p.ppid).or_default().push(p.pid);
        }
        let mut relevant: std::collections::HashSet<i32> = direct_pids.clone();
        let mut queue: Vec<i32> = direct_pids.iter().copied().collect();
        while let Some(pid) = queue.pop() {
            if let Some(ch) = child_of.get(&pid) {
                for c in ch {
                    if relevant.insert(*c) {
                        queue.push(*c);
                    }
                }
            }
        }
        let mut out = Vec::new();
        for p in &scan.list {
            if !relevant.contains(&p.pid) {
                continue;
            }
            let nowf = now as f64;
            let cpu = match self.prev.get(&p.pid) {
                Some(&(prev_ticks, prev_t)) if nowf - prev_t > 0.05 => {
                    ((p.ticks.saturating_sub(prev_ticks) as f64 / hz) / (nowf - prev_t) * 100.0)
                        as f32
                }
                _ => 0.0,
            };
            self.prev.insert(p.pid, (p.ticks, nowf));
            let started = if p.start_ticks > 0 && scan.uptime_secs > 0 {
                Some(now.saturating_sub((p.start_ticks as f64 / hz) as u64))
            } else {
                None
            };
            let is_direct = direct_pids.contains(&p.pid);
            out.push(AgentProcess {
                provider,
                pid: p.pid,
                ppid: p.ppid,
                name: p.name.clone(),
                direct: is_direct,
                role: if is_direct {
                    direct(p)
                        .unwrap_or_default()
                        .or_else(|| p.subcommand.clone())
                } else {
                    None
                },
                cpu_pct: cpu,
                mem_bytes: p.mem_bytes,
                threads: p.threads,
                started_secs: started,
                read_bytes: p.read_bytes,
                write_bytes: p.write_bytes,
                ts_secs: now,
            });
        }
        // forget dead pids so their counters do not leak
        let alive: std::collections::HashSet<i32> = scan.list.iter().map(|p| p.pid).collect();
        self.prev.retain(|k, _| alive.contains(k));
        out.sort_by(|a, b| {
            b.direct
                .cmp(&a.direct)
                .then(b.cpu_pct.total_cmp(&a.cpu_pct))
        });
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: i32, ppid: i32) -> RawProc {
        RawProc {
            pid,
            ppid,
            name: "proc".into(),
            subcommand: None,
            exe: String::new(),
            ticks: 10,
            mem_bytes: 1000,
            threads: 1,
            start_ticks: 0,
            read_bytes: None,
            write_bytes: None,
        }
    }

    #[test]
    fn descendants_only_via_ppid_tree() {
        let mut t = ProcTracker::default();
        let scan = ProcScan {
            list: vec![p(1, 0), p(10, 1), p(11, 10), p(20, 1), p(99, 20)],
            uptime_secs: 100,
        };
        let matched = t.sample(&scan, ProviderId::Codex, 1000, |p| {
            (p.pid == 10).then_some(None)
        });
        let pids: Vec<i32> = matched.iter().map(|a| a.pid).collect();
        assert!(
            pids.contains(&10) && pids.contains(&11),
            "direct + child: {pids:?}"
        );
        assert!(
            !pids.contains(&20) && !pids.contains(&99),
            "unrelated branches are not attributed"
        );
        assert_eq!(
            matched
                .iter()
                .filter(|a| a.pid == 10)
                .map(|a| a.direct)
                .collect::<Vec<_>>(),
            vec![true]
        );
    }

    #[test]
    fn cpu_needs_two_samples() {
        let mut t = ProcTracker::default();
        let mut scan = ProcScan {
            list: vec![p(10, 1)],
            uptime_secs: 100,
        };
        let first = t.sample(&scan, ProviderId::Codex, 1000, |p| {
            (p.pid == 10).then_some(None)
        });
        assert_eq!(first[0].cpu_pct, 0.0, "no rate on the first sample");
        scan.list[0].ticks = 100;
        let second = t.sample(&scan, ProviderId::Codex, 1010, |p| {
            (p.pid == 10).then_some(None)
        });
        assert!(second[0].cpu_pct > 0.0, "ticks advanced over 10 s");
    }
}
