//! Observability: structured event stream, tool invocations and execution traces.
use super::*;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Structured event stream", |ui| {
        ui.horizontal(|ui| {
            ui.label("Kind:");
            if ui
                .selectable_label(st.kind_filter.is_none(), "all")
                .clicked()
            {
                st.kind_filter = None;
            }
            for k in [
                EventKind::TaskStarted,
                EventKind::TaskCompleted,
                EventKind::ToolInvocation,
                EventKind::ToolResult,
                EventKind::Error,
                EventKind::Interruption,
                EventKind::RateLimit,
            ] {
                if ui
                    .selectable_label(st.kind_filter == Some(k), k.as_str())
                    .clicked()
                {
                    st.kind_filter = Some(k);
                }
            }
        });
        let evs: Vec<&AgentEvent> = snap
            .events
            .iter()
            .filter(|e| st.provider.map(|f| e.provider == f).unwrap_or(true))
            .filter(|e| st.kind_filter.map(|k| e.kind == k).unwrap_or(true))
            .collect();
        let start = evs.len().saturating_sub(150);
        let evs = &evs[start..];
        if evs.is_empty() {
            ui.label("No matching events.");
            return;
        }
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(280.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::remainder().at_least(160.0))
            .header(22.0, |mut r| {
                for l in ["Time", "Provider", "Kind", "Summary"] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, evs.len(), |mut row| {
                    let e = evs[row.index()];
                    row.col(|ui| {
                        ui.label(
                            RichText::new(e.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default())
                                .small(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(e.provider.as_str()).small().color(p.accent));
                    });
                    row.col(|ui| {
                        let color = match e.severity {
                            Severity::Info => p.text_dim,
                            Severity::Warning => p.warning,
                            Severity::Error => p.danger,
                        };
                        ui.label(RichText::new(e.kind.as_str()).small().color(color));
                    });
                    row.col(|ui| {
                        let text = match (&e.tool, e.session_id.as_deref()) {
                            (Some(t), Some(s)) => format!("{t} — {s} · {}", e.summary),
                            (Some(t), None) => format!("{t} · {}", e.summary),
                            (None, Some(s)) => format!("{s} · {}", e.summary),
                            (None, None) => e.summary.clone(),
                        };
                        ui.add(egui::Label::new(RichText::new(text).small()).truncate());
                    });
                });
            });
        ui.label(RichText::new("Event payloads (prompts, command output, tool results) are never read; the stream carries operational metadata only.").small().color(p.text_dim));
    });
    ui.add_space(8.0);
    tools_view(ui, st, snap);
    ui.add_space(8.0);
    traces_view(ui, st, snap);
}

fn tools_view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Tool invocations", |ui| {
        let tools: Vec<&ToolInvocation> = snap
            .tool_calls
            .iter()
            .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
            .collect();
        let start = tools.len().saturating_sub(40);
        let tools = &tools[start..];
        if tools.is_empty() {
            ui.label("No tool invocations observed (Codex rollout files and OpenCode tool parts supply these).");
            return;
        }
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(220.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::remainder().at_least(120.0))
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .header(22.0, |mut r| {
                for l in ["Time", "Tool", "Session", "Duration", "Status"] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, tools.len(), |mut row| {
                    let t = tools[row.index()];
                    row.col(|ui| {
                        ui.label(
                            RichText::new(t.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default())
                                .small(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(&t.name).small().color(p.accent));
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(t.session_id.clone().unwrap_or_else(|| "-".into()))
                                    .small(),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            t.duration_ms
                                .map(|d| format!("{d} ms"))
                                .unwrap_or_else(|| "?".into()),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(if t.failed {
                                "failed"
                            } else {
                                t.status.as_deref().unwrap_or("ok")
                            })
                            .small()
                            .color(if t.failed {
                                p.danger
                            } else {
                                p.text_dim
                            }),
                        );
                    });
                });
            });
    });
}

fn traces_view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Execution traces (per-turn spans)", |ui| {
        let traces: Vec<&ExecutionTrace> = snap
            .traces
            .iter()
            .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
            .take(30)
            .collect();
        if traces.is_empty() {
            ui.label("No traces. Codex exposes per-turn traces (task → tool spans); OpenCode span-level traces are unsupported in Phase 1.");
            return;
        }
        for t in traces {
            let title = format!(
                "{} · turn {} · {} span(s)",
                t.started_secs.map(crate::linux::fmt_ts).unwrap_or_default(),
                t.id.trim_start_matches("codex:turn:"),
                t.spans.len()
            );
            egui::CollapsingHeader::new(RichText::new(title).small()).show(ui, |ui| {
                for sp in &t.spans {
                    ui.horizontal(|ui| {
                        let color = if sp.failed { p.danger } else { p.text_dim };
                        ui.label(
                            RichText::new(format!("[{}]", sp.kind))
                                .small()
                                .color(p.accent),
                        );
                        ui.label(RichText::new(&sp.name).small());
                        ui.label(
                            RichText::new(format!(
                                "{} → {}",
                                sp.started_secs
                                    .map(crate::linux::fmt_ts)
                                    .unwrap_or_else(|| "?".into()),
                                sp.ended_secs
                                    .map(crate::linux::fmt_ts)
                                    .unwrap_or_else(|| "open".into())
                            ))
                            .small()
                            .color(color),
                        );
                    });
                }
            });
        }
    });
}
