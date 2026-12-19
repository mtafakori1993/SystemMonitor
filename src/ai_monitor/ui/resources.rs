//! Resources: per-agent CPU/memory, process hierarchy, disk I/O. Network activity
//! per agent is not reliably attributable and is reported as unsupported.
use super::*;
use crate::charts::Series;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Aggregate consumption", |ui| {
        let res: Vec<&ResourceSample> = snap
            .resources
            .iter()
            .filter(|r| st.provider.map(|f| r.provider == f).unwrap_or(true))
            .collect();
        if res.is_empty() {
            ui.label("No samples yet. CPU attribution needs two collection passes; sampling is passive and lightweight.");
            return;
        }
        for r in res {
            ui.horizontal(|ui| {
                ui.label(RichText::new(r.provider.as_str()).strong());
                ui.label(format!(
                    "cpu {:.1}% · mem {} · {} process(es) · disk r/s {} w/s {}",
                    r.cpu_pct,
                    crate::linux::human_bytes(r.mem_bytes),
                    r.processes,
                    crate::linux::human_bytes(r.read_bps.max(0.0) as u64),
                    crate::linux::human_bytes(r.write_bps.max(0.0) as u64)
                ));
            });
        }
        ui.label(
            RichText::new(format!(
                "Last sample {}",
                snap.resources
                    .last()
                    .map(|r| crate::linux::fmt_ts(r.ts_secs))
                    .unwrap_or_default()
            ))
            .small()
            .color(p.text_dim),
        );
    });
    ui.add_space(8.0);

    theme::container(ui, "Resource history", |ui| {
        let mut any = false;
        for (i, t) in snap.totals_filtered(st.provider).into_iter().enumerate() {
            let data: std::collections::VecDeque<f32> = snap
                .resources
                .iter()
                .filter(|r| r.provider == t.provider)
                .map(|r| r.cpu_pct)
                .collect();
            if data.len() < 2 {
                continue;
            }
            any = true;
            ui.label(format!("{} CPU %", t.provider.as_str()));
            crate::charts::line_chart(
                ui,
                110.0,
                data.len().max(30),
                &[Series {
                    name: "cpu %",
                    color: p.series[i % p.series.len()],
                    data: &data,
                }],
                Some(100.0),
                &|v| format!("{v:.0}%"),
            );
            let mem: std::collections::VecDeque<f32> = snap
                .resources
                .iter()
                .filter(|r| r.provider == t.provider)
                .map(|r| r.mem_bytes as f32)
                .collect();
            ui.label(format!("{} memory", t.provider.as_str()));
            crate::charts::line_chart(
                ui,
                110.0,
                mem.len().max(30),
                &[Series {
                    name: "mem",
                    color: p.series[(i + 1) % p.series.len()],
                    data: &mem,
                }],
                None,
                &|v| crate::linux::human_bytes(v as u64),
            );
        }
        if !any {
            ui.label("Charts appear after two passes.");
        }
    });
    ui.add_space(8.0);

    theme::container(ui, "Process hierarchy", |ui| {
        let procs: Vec<&AgentProcess> = snap
            .processes
            .iter()
            .filter(|q| st.provider.map(|f| q.provider == f).unwrap_or(true))
            .collect();
        if procs.is_empty() {
            ui.label("No agent processes are running.");
            return;
        }
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(260.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .header(22.0, |mut r| {
                for l in [
                    "Provider", "PID", "Name", "Role", "CPU %", "Memory", "Threads",
                ] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, procs.len(), |mut row| {
                    let q = procs[row.index()];
                    row.col(|ui| {
                        ui.label(q.provider.as_str());
                    });
                    row.col(|ui| {
                        ui.label(q.pid.to_string());
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(&q.name).small()).truncate());
                    });
                    row.col(|ui| {
                        let role = q.role.clone().unwrap_or_else(|| {
                            if q.direct {
                                "agent".into()
                            } else {
                                format!("child of {}", q.ppid)
                            }
                        });
                        ui.label(RichText::new(role).small().color(if q.direct {
                            p.accent
                        } else {
                            p.text_dim
                        }));
                    });
                    row.col(|ui| {
                        ui.label(
                            RichText::new(format!("{:.1}", q.cpu_pct))
                                .color(theme::usage_color(&p, q.cpu_pct)),
                        );
                    });
                    row.col(|ui| {
                        ui.label(crate::linux::human_bytes(q.mem_bytes));
                    });
                    row.col(|ui| {
                        ui.label(q.threads.to_string());
                    });
                });
            });
        ui.label(RichText::new("Children are attributed only through the parent-process tree; unrelated system activity is never claimed as agent work. Network activity per agent is not reliably attributable and is not reported.").small().color(p.text_dim));
    });
}
