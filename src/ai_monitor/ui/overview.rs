//! Overview: at-a-glance provider availability, activity, usage and recent failures.
use super::*;
use crate::charts::{self, Series};
use std::collections::VecDeque;

pub fn view(
    ui: &mut Ui,
    st: &mut AiUi,
    snap: &AiSnapshot,
    worker: Option<&AiWorker>,
    settings: &mut crate::settings::Settings,
) {
    let p = pal(ui);
    let card = |ui: &mut Ui, title: &str, add: &mut dyn FnMut(&mut Ui)| {
        theme::container(ui, title, |ui| add(ui));
        ui.add_space(8.0);
    };

    // provider availability
    card(ui, "Provider availability", &mut |ui| {
        if snap.providers.is_empty() {
            ui.label("No providers configured.");
            return;
        }
        theme::card_grid(ui, 320.0, snap.providers.len(), |ui, i| {
            let Some(pv) = snap.providers.get(i) else {
                return;
            };
            theme::container(ui, pv.name, |ui| {
                avail_badge(ui, &pv.availability);
                provider_actions(ui, st, pv, worker, settings);
                theme::kv(
                    ui,
                    "Version",
                    pv.version.clone().unwrap_or_else(|| "unknown".into()),
                );
                if let Some(a) = &pv.auth {
                    theme::kv(ui, "Auth", a.clone());
                }
                if let Some(t) = snap.totals_for(pv.id) {
                    theme::kv(
                        ui,
                        "Sessions",
                        format!("{} ({} active)", t.sessions, t.active_sessions),
                    );
                }
                let procs = snap
                    .processes
                    .iter()
                    .filter(|q| q.provider == pv.id)
                    .count();
                theme::kv(
                    ui,
                    "Processes",
                    if procs > 0 {
                        format!("{procs} running")
                    } else {
                        "none".into()
                    },
                );
            });
        });
    });

    // current consumption + allowance
    card(ui, "Consumption now", &mut |ui| {
        for t in snap.totals_filtered(st.provider) {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t.provider.as_str()).strong());
                ui.label(format!(
                    "tokens {} in · {} out · {} cached",
                    tokens(t.usage.input),
                    tokens(t.usage.output),
                    tokens(t.usage.cached_input)
                ));
                ui.label(format!("· tools {} · errors {}", t.tool_calls, t.errors));
            });
            if let Some(rl) = snap.rate_limit(t.provider) {
                if let Some(pct) = rl.used_percent {
                    ui.horizontal(|ui| {
                        ui.label("Allowance used:");
                        let frac = (pct / 100.0) as f32;
                        theme::meter(ui, frac, theme::usage_color(&p, frac * 100.0), 10.0);
                        ui.label(format!("{pct:.0}%"));
                    });
                    if let Some(reset) = rl.resets_at_secs {
                        let now = crate::linux::now_secs();
                        if reset > now {
                            ui.label(format!(
                                "Resets in {} ({})",
                                crate::linux::human_duration(reset - now),
                                crate::linux::fmt_ts(reset)
                            ));
                        } else {
                            ui.label("Window reset pending next provider report.");
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "Rate-limit allowance: unsupported by this provider's local data.",
                        )
                        .small()
                        .color(p.text_dim),
                    );
                }
            }
            if let Some(r) = snap.resources.iter().find(|r| r.provider == t.provider) {
                ui.label(format!(
                    "Resources: cpu {:.1}% · mem {} · {} process(es)",
                    r.cpu_pct,
                    crate::linux::human_bytes(r.mem_bytes),
                    r.processes
                ));
            }
        }
    });

    // usage trend (measured totals per pass)
    card(ui, "Token consumption trend", &mut |ui| {
        let mut series: Vec<Series> = vec![];
        // keep the buffers alive for the lifetime of the chart call
        let mut buffers: Vec<VecDeque<f32>> = vec![];
        let colors = p.series;
        let filtered = snap.totals_filtered(st.provider);
        for t in &filtered {
            let data: VecDeque<f32> = snap
                .usage_points
                .iter()
                .filter(|u| u.provider == t.provider)
                .map(|u| u.usage.total.unwrap_or(0) as f32)
                .collect();
            if data.len() >= 2 {
                buffers.push(data);
            }
        }
        for (i, b) in buffers.iter().enumerate() {
            series.push(Series {
                name: filtered.get(i).map(|t| t.provider.as_str()).unwrap_or("?"),
                color: colors[i % colors.len()],
                data: b,
            });
        }
        if series.is_empty() {
            ui.label("Not enough history yet — the chart appears after a few collection passes (usage is measured, not estimated).");
            return;
        }
        let cap = snap.usage_points.len().max(30);
        charts::line_chart(ui, 160.0, cap, &series, None, &|v| tokens(Some(v as u64)));
    });

    // recent failures
    card(ui, "Recent failures", &mut |ui| {
        let rows: Vec<_> = snap
            .failures
            .iter()
            .filter(|f| st.provider.map(|s| f.provider == s).unwrap_or(true))
            .take(6)
            .collect();
        if rows.is_empty() {
            ui.label("No failures observed (observed evidence only; a completed session is not automatically a successful task).");
            return;
        }
        for f in rows {
            ui.horizontal(|ui| {
                let color = if f.suspected { p.warning } else { p.danger };
                ui.label(
                    RichText::new(f.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default())
                        .small()
                        .color(p.text_dim),
                );
                ui.label(RichText::new(f.category.as_str()).small().color(color));
                ui.add(egui::Label::new(RichText::new(&f.detail).small()).truncate());
            });
        }
    });

    // recent activity
    card(ui, "Recent activity", &mut |ui| {
        let mut rows: Vec<_> = snap
            .events
            .iter()
            .filter(|e| st.provider.map(|s| e.provider == s).unwrap_or(true))
            .collect();
        if rows.len() > 10 {
            rows = rows.split_off(rows.len() - 10);
        }
        if rows.is_empty() {
            ui.label("No events collected yet.");
            return;
        }
        for e in rows {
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
                ui.label(RichText::new(e.provider.as_str()).small().color(p.accent));
                ui.label(RichText::new(e.kind.as_str()).small().color(color));
                ui.add(egui::Label::new(RichText::new(&e.summary).small()).truncate());
            });
        }
    });
}
