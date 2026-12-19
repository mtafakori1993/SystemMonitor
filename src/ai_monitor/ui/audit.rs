//! Audit & Evidence: storage statistics, retention, provenance, export and deletion.
use super::*;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let _ = st;
    let p = pal(ui);
    theme::container(ui, "Local evidence store", |ui| {
        let s = &snap.storage;
        theme::kv(ui, "Location", s.dir.clone());
        theme::kv(ui, "Total size", crate::linux::human_bytes(s.total_bytes));
        theme::kv(
            ui,
            "Retention",
            format!("{} days (enforced on every pass)", s.retention_days),
        );
        theme::kv(ui, "Byte budget", crate::linux::human_bytes(s.max_bytes));
        theme::kv(
            ui,
            "Oldest record",
            s.oldest_secs
                .map(crate::linux::fmt_ts)
                .unwrap_or_else(|| "none yet".into()),
        );
        if s.files.is_empty() {
            ui.label("No history files yet.");
        }
        for (name, size) in &s.files {
            theme::kv(ui, name, crate::linux::human_bytes(*size));
        }
        ui.label(RichText::new("Records are JSONL with schema_version; files are 0600 in a 0700 directory. Compaction deduplicates by record id and drops expired entries atomically.").small().color(p.text_dim));
    });
    ui.add_space(8.0);

    theme::container(ui, "In-memory evidence (this session)", |ui| {
        theme::kv(ui, "Events", snap.events.len().to_string());
        theme::kv(ui, "Sessions", snap.sessions.len().to_string());
        theme::kv(ui, "Tool invocations", snap.tool_calls.len().to_string());
        theme::kv(ui, "Traces", snap.traces.len().to_string());
        theme::kv(ui, "Failures", snap.failures.len().to_string());
        theme::kv(ui, "Resource samples", snap.resources.len().to_string());
        theme::kv(ui, "Usage points", snap.usage_points.len().to_string());
    });
    ui.add_space(8.0);

    theme::container(ui, "Data provenance", |ui| {
        for pv in &snap.providers {
            ui.label(RichText::new(pv.name).strong());
            let src = match pv.id {
                ProviderId::Codex => {
                    "Codex rollout JSONL (~/.codex/sessions), session_index.jsonl, config.toml, codex --version / login status, /proc. auth.json and history.jsonl (raw prompts) are never read."
                }
                ProviderId::OpenCode => {
                    "OpenCode's supported `opencode db` CLI (session/message/part metadata), opencode --version, opencode.json(c), /proc. auth.json is never opened; message and tool payload content is never extracted."
                }
            };
            ui.label(RichText::new(src).small().color(p.text_dim));
        }
    });
    ui.add_space(8.0);

    theme::container(ui, "Export and deletion", |ui| {
        ui.label("Export writes one pretty JSON document (schema_version + all record kinds) into the history directory with 0600 permissions. Deletion is explicit and immediate.");
        ui.label("Headless equivalent: SystemMonitor --cli ai export [path] / SystemMonitor --cli ai delete-history");
        ui.label("Privacy: nothing is transmitted anywhere; collection is local-only and read-only with respect to the monitored providers.");
    });
}
