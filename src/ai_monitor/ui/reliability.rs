//! Reliability: observed failures, categories, suspected conditions, provider
//! diagnostics. Heuristic detections are always labelled as suspected.
use super::*;
use std::collections::BTreeMap;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Failure summary", |ui| {
        let rows: Vec<&FailureRecord> = snap
            .failures
            .iter()
            .filter(|f| st.provider.map(|f2| f.provider == f2).unwrap_or(true))
            .collect();
        if rows.is_empty() {
            ui.label("No failures observed.");
        } else {
            let mut by_cat: BTreeMap<&str, u64> = BTreeMap::new();
            for f in &rows {
                *by_cat.entry(f.category.as_str()).or_default() += f.count;
            }
            ui.horizontal_wrapped(|ui| {
                for (cat, n) in &by_cat {
                    ui.label(
                        RichText::new(format!("{cat}: {n}"))
                            .small()
                            .color(p.warning),
                    );
                }
            });
            ui.label(RichText::new(format!("{} distinct failure record(s); infrastructure and agent-execution failures are classified separately below.", rows.len())).small().color(p.text_dim));
        }
        ui.label(RichText::new("A completed session is never automatically classified as a successful task — this view only reports observed failure evidence.").small().color(p.text_dim));
    });
    ui.add_space(8.0);

    theme::container(ui, "Observed failures", |ui| {
        let rows: Vec<&FailureRecord> = snap
            .failures
            .iter()
            .filter(|f| st.provider.map(|f2| f.provider == f2).unwrap_or(true))
            .take(60)
            .collect();
        if rows.is_empty() {
            ui.label("Nothing to show.");
            return;
        }
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(300.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::remainder().at_least(180.0))
            .header(22.0, |mut r| {
                for l in ["Time", "Provider", "Category", "Class", "Detail"] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, rows.len(), |mut row| {
                    let f = rows[row.index()];
                    row.col(|ui| {
                        ui.label(
                            RichText::new(f.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default())
                                .small(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(RichText::new(f.provider.as_str()).small().color(p.accent));
                    });
                    row.col(|ui| {
                        let color = if f.suspected { p.warning } else { p.danger };
                        ui.label(
                            RichText::new(if f.suspected {
                                format!("{} (suspected)", f.category.as_str())
                            } else {
                                f.category.as_str().to_string()
                            })
                            .small()
                            .color(color),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(match f.class {
                                FailureClass::Infrastructure => "infrastructure",
                                FailureClass::AgentExecution => "agent execution",
                                FailureClass::SuspectedBehavioral => "suspected behavioral",
                            })
                            .small()
                            .color(p.text_dim),
                        );
                    });
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!("{} ×{}", f.detail, f.count)).small(),
                            )
                            .truncate(),
                        );
                    });
                });
            });
        ui.label(RichText::new("Suspected conditions are heuristic detections (e.g. repeated failing tool calls) and are never presented as confirmed behavioral failures.").small().color(p.text_dim));
    });
    ui.add_space(8.0);

    theme::container(ui, "Provider collection diagnostics", |ui| {
        let mut any = false;
        for pv in snap
            .providers
            .iter()
            .filter(|q| st.provider.map(|f| q.id == f).unwrap_or(true))
        {
            if let Some(e) = &pv.last_error {
                any = true;
                ui.label(
                    RichText::new(format!("{}: last collection error: {e}", pv.id.as_str()))
                        .small()
                        .color(p.danger),
                );
            }
            for d in pv.diagnostics.iter().filter(|d| !d.ok) {
                any = true;
                ui.label(
                    RichText::new(format!("{} [{}] {}", pv.id.as_str(), d.source, d.message))
                        .small()
                        .color(p.warning),
                );
            }
        }
        if !any {
            ui.label("All provider data sources are healthy (or no provider is enabled).");
        }
        ui.label(
            RichText::new(
                "Collection failures never affect other providers or the rest of SystemMonitor.",
            )
            .small()
            .color(p.text_dim),
        );
    });
}
