//! Usage & Quota: token breakdowns, per-model splits, rate-limit windows with
//! reset countdowns, and the measured usage history trend.
use super::*;
use crate::charts::Series;
use std::collections::{BTreeMap, VecDeque};

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Token totals", |ui| {
        for t in snap
            .totals
            .iter()
            .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
        {
            ui.label(RichText::new(t.provider.as_str()).strong());
            let parts = [
                ("input", p.series[0], t.usage.input.unwrap_or(0) as f64),
                ("output", p.series[1], t.usage.output.unwrap_or(0) as f64),
                (
                    "reasoning",
                    p.series[3],
                    t.usage.reasoning.unwrap_or(0) as f64,
                ),
            ];
            crate::charts::stacked_bar(ui, 16.0, &parts, &|_| String::new());
            ui.label(format!(
                "input {} · output {} · cached input {} · cache write {} · reasoning {} · total {}",
                tokens(t.usage.input),
                tokens(t.usage.output),
                tokens(t.usage.cached_input),
                tokens(t.usage.cache_write),
                tokens(t.usage.reasoning),
                tokens(t.usage.total)
            ));
            ui.label(format!(
                "Sessions {} · tool calls {}",
                t.sessions, t.tool_calls
            ));
            match snap
                .provider(t.provider)
                .map(|q| q.capabilities.rate_limits)
            {
                Some(Support::Unsupported) => {
                    ui.label(RichText::new("Rate limits: unsupported by this provider's local data (no fabricated estimates).").small().color(p.text_dim));
                }
                Some(Support::Unavailable) => {
                    ui.label(
                        RichText::new("Rate limits: unavailable in this pass.")
                            .small()
                            .color(p.text_dim),
                    );
                }
                _ => {}
            }
            ui.add_space(6.0);
        }
    });
    ui.add_space(8.0);
    rate_limits(ui, st, snap);
    ui.add_space(8.0);
    history(ui, st, snap);
    ui.add_space(8.0);
    per_model(ui, st, snap);
}

fn rate_limits(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Rate-limit windows", |ui| {
        let rls: Vec<&RateLimitSnapshot> = snap
            .rate_limits
            .iter()
            .filter(|r| st.provider.map(|f| r.provider == f).unwrap_or(true))
            .collect();
        if rls.is_empty() {
            ui.label("No provider-reported rate-limit data. Subscription allowances are never estimated from token counts.");
            return;
        }
        for rl in rls {
            ui.label(RichText::new(rl.provider.as_str()).strong());
            let Some(pct) = rl.used_percent else {
                ui.label("Provider reported no window data this pass.");
                continue;
            };
            let frac = (pct / 100.0) as f32;
            ui.horizontal(|ui| {
                theme::meter(ui, frac, theme::usage_color(&p, frac * 100.0), 12.0);
                ui.label(format!("{pct:.0}% used"));
            });
            if let Some(w) = rl.window_minutes {
                ui.label(format!("Window: {}h", w / 60));
            }
            if let Some(reset) = rl.resets_at_secs {
                let now = crate::linux::now_secs();
                let txt = if reset > now {
                    let left = reset - now;
                    format!("{}h {}m", left / 3600, left % 3600 / 60)
                } else {
                    "pending next provider report".into()
                };
                ui.label(format!("Resets in {txt} ({})", crate::linux::fmt_ts(reset)));
            }
            if let Some(id) = &rl.limit_id {
                ui.label(
                    RichText::new(format!(
                        "limit id: {id} · captured {}",
                        crate::linux::fmt_ts(rl.captured_secs)
                    ))
                    .small()
                    .color(p.text_dim),
                );
            }
        }
    });
}

fn history(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::container(ui, "Usage history (measured)", |ui| {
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
            ui.label(format!("{} total tokens", t.provider.as_str()));
            crate::charts::line_chart(
                ui,
                120.0,
                data.len().max(30),
                &[Series {
                    name: "total tokens",
                    color: p.series[i % p.series.len()],
                    data: &data,
                }],
                None,
                &|v| tokens(Some(v as u64)),
            );
            let rate: VecDeque<f32> = snap
                .usage_points
                .iter()
                .filter(|u| u.provider == t.provider)
                .filter_map(|u| u.rate_used_percent.map(|v| v as f32))
                .collect();
            if rate.len() >= 2 {
                ui.label(format!("{} allowance used %", t.provider.as_str()));
                crate::charts::line_chart(
                    ui,
                    100.0,
                    rate.len().max(30),
                    &[Series {
                        name: "% used",
                        color: p.series[(i + 2) % p.series.len()],
                        data: &rate,
                    }],
                    Some(100.0),
                    &|v| format!("{v:.0}%"),
                );
            }
        }
        if !any {
            ui.label("The history chart appears after a few collection passes.");
        }
    });
}

fn per_model(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    // provider-reported per-tool aggregates (OpenCode v2 `stats`)
    for t in snap
        .totals
        .iter()
        .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
    {
        if t.tool_stats.is_empty() {
            continue;
        }
        theme::container(ui, "Tool reliability (provider-reported)", |ui| {
            for ts in t.tool_stats.iter().take(12) {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&ts.name).small());
                    ui.label(
                        RichText::new(format!("{} calls · {} failed", ts.calls, ts.failed))
                            .small()
                            .color(p.text_dim),
                    );
                });
            }
        });
        ui.add_space(8.0);
    }
    theme::container(ui, "Per model and upstream provider", |ui| {
        // provider-reported per-model aggregates win over session-derived sums
        let reported: Vec<&ModelUsage> = snap
            .totals
            .iter()
            .filter(|t| st.provider.map(|f| t.provider == f).unwrap_or(true))
            .flat_map(|t| t.model_usage.iter())
            .collect();
        if !reported.is_empty() {
            egui_extras::TableBuilder::new(ui)
                .striped(true)
                .min_scrolled_height(0.0)
                .max_scroll_height(220.0)
                .column(egui_extras::Column::auto())
                .column(egui_extras::Column::auto())
                .column(egui_extras::Column::auto())
                .column(egui_extras::Column::auto())
                .header(22.0, |mut r| {
                    for l in ["Provider", "Model", "Steps", "Tokens in / out"] {
                        r.col(|ui| {
                            ui.label(RichText::new(l).strong().color(p.text_dim));
                        });
                    }
                })
                .body(|body| {
                    body.rows(22.0, reported.len(), |mut row| {
                        let m = reported[row.index()];
                        row.col(|ui| {
                            ui.label(RichText::new(m.upstream.as_str()).small().color(p.accent));
                        });
                        row.col(|ui| {
                            ui.label(&m.model);
                        });
                        row.col(|ui| {
                            ui.label(m.steps.map(|v| v.to_string()).unwrap_or_else(|| "-".into()));
                        });
                        row.col(|ui| {
                            ui.label(format!("{} / {}", tokens(m.input), tokens(m.output)));
                        });
                    });
                });
            ui.label(
                RichText::new("Provider-reported per-model aggregates across all projects.")
                    .small()
                    .color(p.text_dim),
            );
            return;
        }
        let mut acc: BTreeMap<(ProviderId, String, String), (u64, u64)> = BTreeMap::new();
        for s in snap
            .sessions
            .iter()
            .filter(|s| st.provider.map(|f| s.provider == f).unwrap_or(true))
        {
            let key = (
                s.provider,
                s.model.clone().unwrap_or_else(|| "unknown".into()),
                s.upstream_provider.clone().unwrap_or_else(|| "-".into()),
            );
            let e = acc.entry(key).or_default();
            e.0 += s.usage.total.unwrap_or(0);
            e.1 += 1;
        }
        if acc.is_empty() {
            ui.label("No model data yet.");
            return;
        }
        let keys: Vec<_> = acc.keys().cloned().collect();
        egui_extras::TableBuilder::new(ui)
            .striped(true)
            .min_scrolled_height(0.0)
            .max_scroll_height(200.0)
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .column(egui_extras::Column::auto())
            .header(22.0, |mut r| {
                for l in ["Provider", "Model", "Upstream", "Tokens / sessions"] {
                    r.col(|ui| {
                        ui.label(RichText::new(l).strong().color(p.text_dim));
                    });
                }
            })
            .body(|body| {
                body.rows(22.0, keys.len(), |mut row| {
                    let key = &keys[row.index()];
                    let (toks, n) = acc[key];
                    row.col(|ui| {
                        ui.label(key.0.as_str());
                    });
                    row.col(|ui| {
                        ui.label(&key.1);
                    });
                    row.col(|ui| {
                        ui.label(&key.2);
                    });
                    row.col(|ui| {
                        ui.label(format!("{} / {}", tokens(Some(toks)), n));
                    });
                });
            });
        ui.label(
            RichText::new("Derived from collected sessions; the upstream model provider is distinct from the agent provider.")
                .small()
                .color(p.text_dim),
        );
    });
}
