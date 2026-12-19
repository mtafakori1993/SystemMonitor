//! Economics: measured consumption trends, provider-reported cost where verified,
//! execution efficiency, and explicit statements where cost estimation is unsupported.
use super::*;
use crate::charts::Series;
use std::collections::VecDeque;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Measured consumption vs. monetary cost", |ui| {
        ui.label("Measured consumption (tokens, time, resources) and monetary cost are different quantities. Subscription allowance usage is never treated as API expenditure, and costs are only shown where the provider itself reports them.");
        ui.add_space(4.0);
        for t in snap
            .totals
            .iter()
            .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
        {
            ui.label(RichText::new(t.provider.as_str()).strong());
            let costs = snap.provider(t.provider).map(|q| q.capabilities.costs);
            if costs == Some(Support::Available) {
                ui.label(format!(
                    "Cost: ${:.4} — measured by the provider itself (per-session cost sums).",
                    t.cost.unwrap_or(0.0)
                ));
            } else if costs == Some(Support::Unsupported) {
                ui.label("Cost: unsupported — no verified pricing source exists. Token counts are shown as measured consumption only; they are not converted to money.");
            } else {
                ui.label("Cost: unavailable in this pass.");
            }
            ui.label(format!(
                "Execution: {} sessions · {} tool calls · tokens {}",
                t.sessions,
                t.tool_calls,
                tokens(t.usage.total)
            ));
            ui.add_space(4.0);
        }
    });
    ui.add_space(8.0);

    theme::container(ui, "Consumption trend", |ui| {
        let mut any = false;
        for (i, t) in snap.totals_filtered(st.provider).into_iter().enumerate() {
            let data: VecDeque<f32> = snap
                .usage_points
                .iter()
                .filter(|u| u.provider == t.provider)
                .map(|u| u.usage.total.unwrap_or(0) as f32)
                .collect();
            if data.len() < 2 {
                continue;
            }
            any = true;
            crate::charts::line_chart(
                ui,
                130.0,
                data.len().max(30),
                &[Series {
                    name: "tokens",
                    color: p.series[i % p.series.len()],
                    data: &data,
                }],
                None,
                &|v| tokens(Some(v as u64)),
            );
        }
        if !any {
            ui.label("The trend appears after a few collection passes.");
        }
    });
    ui.add_space(8.0);

    theme::container(ui, "Execution efficiency (measured)", |ui| {
        let rows: Vec<&AgentSession> = snap
            .sessions
            .iter()
            .filter(|s| st.provider.map(|f| s.provider == f).unwrap_or(true))
            .filter(|s| s.duration_secs().is_some())
            .take(12)
            .collect();
        if rows.is_empty() {
            ui.label("Duration data appears once sessions have start/end evidence.");
            return;
        }
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(240.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .header(22.0, |mut r| {
                for l in ["Session", "Duration", "Tokens", "Tool calls", "Errors"] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, rows.len(), |mut row| {
                    let s = rows[row.index()];
                    row.col(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(s.title.clone().unwrap_or_else(|| s.id.clone()))
                                    .small(),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.label(
                            s.duration_secs()
                                .map(crate::linux::human_duration)
                                .unwrap_or_else(|| "?".into()),
                        );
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
                        ui.label(RichText::new(s.errors.to_string()).color(if s.errors > 0 {
                            p.danger
                        } else {
                            p.text_dim
                        }));
                    });
                });
            });
    });
    ui.add_space(8.0);

    theme::container(ui, "Future AgentOps economic metrics", |ui| {
        ui.label("Cost per Successful Task (CPST), Total Cost per Success (TCPS), failure-recovery cost, retry overhead and quality-cost trade-offs are Phase 3+ AgentOps metrics. They require independently supported task-success evidence, which no provider exposes locally today; computing them from session completion would fabricate success data, so they are intentionally not calculated in Phase 1.");
    });
}
