//! Sessions: active and historical sessions with search, filters, details and the
//! per-session execution timeline.
use super::*;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut st.search)
                .hint_text("Search by id, title, project or model")
                .desired_width(280.0),
        );
        if !st.search.is_empty() && ui.button("Clear").clicked() {
            st.search.clear();
        }
    });
    ui.add_space(4.0);
    let q = st.search.to_lowercase();
    let rows: Vec<&AgentSession> = snap
        .sessions
        .iter()
        .filter(|s| st.provider.map(|f| s.provider == f).unwrap_or(true))
        .filter(|s| {
            q.is_empty()
                || s.id.to_lowercase().contains(&q)
                || s.title
                    .as_deref()
                    .map(|t| t.to_lowercase().contains(&q))
                    .unwrap_or(false)
                || s.cwd
                    .as_deref()
                    .map(|c| c.to_lowercase().contains(&q))
                    .unwrap_or(false)
                || s.model
                    .as_deref()
                    .map(|m| m.to_lowercase().contains(&q))
                    .unwrap_or(false)
        })
        .collect();
    if rows.is_empty() {
        theme::note(
            ui,
            Kind::Inactive,
            "No sessions found. Sessions appear once a usable provider has recorded any (Codex rollout files / OpenCode sessions).",
        );
        return;
    }
    let h = (ui.available_height() * 0.45).max(160.0);
    egui_extras::TableBuilder::new(ui)
        .striped(true)
        .sense(egui::Sense::click())
        .min_scrolled_height(0.0)
        .max_scroll_height(h)
        .column(egui_extras::Column::auto())
        .column(egui_extras::Column::remainder().at_least(120.0))
        .column(egui_extras::Column::auto())
        .column(egui_extras::Column::auto())
        .column(egui_extras::Column::auto())
        .column(egui_extras::Column::auto())
        .column(egui_extras::Column::auto())
        .header(24.0, |mut r| {
            for l in [
                "Provider",
                "Session",
                "State",
                "Model",
                "Tokens",
                "Tools",
                "Last activity",
            ] {
                r.col(|ui| {
                    ui.label(RichText::new(l).strong().color(p.text_dim));
                });
            }
        })
        .body(|body| {
            body.rows(24.0, rows.len(), |mut row| {
                let s = rows[row.index()];
                row.col(|ui| {
                    ui.label(s.provider.as_str());
                });
                row.col(|ui| {
                    ui.add(
                        egui::Label::new(
                            RichText::new(s.title.clone().unwrap_or_else(|| s.id.clone())).small(),
                        )
                        .truncate(),
                    );
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(session_state_text(s))
                            .small()
                            .color(session_state_color(&p, s)),
                    );
                });
                row.col(|ui| {
                    ui.label(RichText::new(s.model.clone().unwrap_or_else(|| "?".into())).small());
                });
                row.col(|ui| {
                    ui.label(tokens(s.usage.total));
                });
                row.col(|ui| {
                    ui.label(
                        s.tool_calls
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "?".into()),
                    );
                });
                row.col(|ui| {
                    ui.label(
                        RichText::new(
                            s.updated_secs
                                .map(crate::linux::fmt_ts)
                                .unwrap_or_else(|| "?".into()),
                        )
                        .small()
                        .color(p.text_dim),
                    );
                });
                if row.response().clicked() {
                    st.selected_session = Some(s.id.clone());
                }
            });
        });
    ui.label(RichText::new("(*) after a state means it was inferred from activity, not confirmed by the provider. A session is not a task: several tasks can share one session.").small().color(p.text_dim));
    ui.add_space(8.0);
    details(ui, st, snap, &rows);
}

/// Selected-session details: normalized metadata (never content) + timeline.
fn details(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot, rows: &[&AgentSession]) {
    let p = pal(ui);
    let Some(sel) = &st.selected_session else {
        return;
    };
    let Some(s) = rows.iter().find(|s| &s.id == sel) else {
        st.selected_session = None;
        return;
    };
    theme::container(ui, "Session details", |ui| {
        theme::kv(ui, "Provider", s.provider.as_str());
        theme::kv(ui, "Session id", s.id.clone());
        theme::kv(
            ui,
            "Title",
            s.title.clone().unwrap_or_else(|| "unnamed".into()),
        );
        theme::kv(
            ui,
            "Workspace",
            s.cwd.clone().unwrap_or_else(|| "unknown".into()),
        );
        if let Some(prj) = &s.project_id {
            theme::kv(ui, "Project", prj.clone());
        }
        theme::kv(
            ui,
            "Model",
            s.model.clone().unwrap_or_else(|| "unknown".into()),
        );
        if let Some(up) = &s.upstream_provider {
            theme::kv(ui, "Upstream provider", up.clone());
        }
        if let Some(ag) = &s.agent {
            theme::kv(ui, "Agent", ag.clone());
        }
        theme::kv(
            ui,
            "CLI version",
            s.cli_version.clone().unwrap_or_else(|| "unknown".into()),
        );
        if let Some(src) = &s.source {
            theme::kv(ui, "Source", src.clone());
        }
        theme::kv(
            ui,
            "State",
            format!(
                "{} ({})",
                session_state_text(s),
                if s.state_confirmed {
                    "provider-confirmed"
                } else {
                    "inferred"
                }
            ),
        );
        theme::kv(
            ui,
            "Started",
            s.started_secs
                .map(crate::linux::fmt_ts)
                .unwrap_or_else(|| "unknown".into()),
        );
        theme::kv(
            ui,
            "Ended",
            s.ended_secs
                .map(crate::linux::fmt_ts)
                .unwrap_or_else(|| "still open / unknown".into()),
        );
        theme::kv(
            ui,
            "Duration",
            s.duration_secs()
                .map(crate::linux::human_duration)
                .unwrap_or_else(|| "unknown".into()),
        );
        theme::kv(
            ui,
            "Tokens",
            format!(
                "in {} · out {} · cached {} · reasoning {} · total {}",
                tokens(s.usage.input),
                tokens(s.usage.output),
                tokens(s.usage.cached_input),
                tokens(s.usage.reasoning),
                tokens(s.usage.total)
            ),
        );
        if let Some(w) = s.context_window {
            theme::kv(ui, "Context window", w.to_string());
        }
        theme::kv(
            ui,
            "Tool calls",
            s.tool_calls
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into()),
        );
        theme::kv(ui, "Observable errors", s.errors.to_string());
        if let Some(o) = &s.outcome {
            theme::kv(ui, "Outcome (provider-reported)", o.clone());
        }
        match s.cost {
            Some(c) => theme::kv(ui, "Cost (provider-measured)", format!("${c:.4}")),
            None => theme::kv(ui, "Cost", "unsupported / not measured"),
        }
        ui.add_space(6.0);
        ui.label(RichText::new("Execution timeline").strong());
        let evs: Vec<&AgentEvent> = snap
            .events
            .iter()
            .filter(|e| e.session_id.as_deref() == Some(s.id.as_str()))
            .collect();
        if evs.is_empty() {
            ui.label("No events for this session (older than the ingestion window, or the provider does not expose them).");
        }
        for e in evs.iter().take(200) {
            ui.horizontal(|ui| {
                let color = match e.severity {
                    Severity::Info => p.text_dim,
                    Severity::Warning => p.warning,
                    Severity::Error => p.danger,
                };
                ui.label(
                    RichText::new(e.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default())
                        .small()
                        .color(p.text_dim),
                );
                ui.label(RichText::new(e.kind.as_str()).small().color(color));
                if let Some(t) = &e.tool {
                    ui.label(RichText::new(t).small().color(p.accent));
                }
                ui.label(RichText::new(&e.summary).small());
            });
        }
    });
}
