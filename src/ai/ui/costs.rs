//! Cost Analytics tab: reported vs estimated spend, per provider/model, forecast.
use super::AiUi;
use crate::ai::{aggregate, store, timeutil, worker};
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};
use std::collections::BTreeMap;

pub fn tab(ui: &mut egui::Ui, _snap: &worker::Snapshot, me: &mut AiUi) {
    let cfg = store::AiConfig::load();
    let usage = store::AiUsage::load();
    let mut filter = me.filter();
    filter.since_day = Some(
        timeutil::day_index(timeutil::day_start(crate::linux::now_secs()))
            .saturating_sub(me.days as u64 - 1),
    );
    let p = pal(ui);

    let mut by_provider: BTreeMap<String, (f64, f64, bool)> = BTreeMap::new(); // reported, estimated, has_est
    let mut by_model: BTreeMap<String, (f64, Option<f64>)> = BTreeMap::new();
    let mut reported: BTreeMap<String, f64> = BTreeMap::new();
    for (day, r) in usage.rows() {
        if !filter.matches(day, &r) {
            continue;
        }
        let e = by_provider.entry(r.provider.clone()).or_default();
        for (cur, v) in &r.cost_reported {
            e.0 += v;
            *reported.entry(cur.clone()).or_default() += v;
        }
        if let Some(c) = r.cost_estimated_usd {
            e.1 += c;
            e.2 = true;
            let m = by_model
                .entry(if r.model.is_empty() {
                    "(unknown model)".into()
                } else {
                    r.model.clone()
                })
                .or_default();
            m.1 = Some(m.1.unwrap_or(0.0) + c);
        }
        if !r.model.is_empty() {
            by_model.entry(r.model.clone()).or_default().0 += r.cost_reported.values().sum::<f64>();
        }
    }

    theme::container(ui, &format!("Spending (last {} days)", me.days), |ui| {
        if reported.is_empty() && by_provider.values().all(|(_, _, h)| !h) {
            theme::note(
                ui,
                theme::Kind::Inactive,
                "No cost data yet. Reported costs come from provider billing/usage APIs (OpenRouter credits, Anthropic admin report, OpenAI usage scope); estimates need published per-token prices matched to your models.",
            );
            return;
        }
        if reported.is_empty() {
            ui.label(RichText::new("Reported (official): unavailable").color(p.text_dim));
        } else {
            let parts: Vec<String> = reported
                .iter()
                .map(|(c, v)| format!("{v:.2} {c}"))
                .collect();
            ui.label(
                RichText::new(format!("Reported (official): {}", parts.join(" + ")))
                    .color(p.success),
            );
        }
        let est_total: f64 = by_provider.values().map(|(_, e, _)| e).sum();
        if est_total > 0.0 {
            ui.label(RichText::new(format!("Estimated (calculated from token counts × published prices): {est_total:.2} USD")).color(p.warning));
        } else {
            ui.label(
                RichText::new(
                    "Estimated: unavailable (no published prices matched the used models)",
                )
                .color(p.text_dim),
            );
        }
        ui.label(RichText::new("Reported and estimated costs are never merged; currencies are never mixed without an explicit rate.").small().color(p.text_dim));
    });
    ui.add_space(4.0);

    theme::container(ui, "Per provider", |ui| {
        egui::Grid::new("ai-cost-provider")
            .striped(true)
            .show(ui, |ui| {
                ui.label(RichText::new("Provider").strong());
                ui.label(RichText::new("Reported").strong());
                ui.label(RichText::new("Estimated (USD)").strong());
                ui.end_row();
                for (prov, (rep, est, has)) in &by_provider {
                    ui.label(prov);
                    ui.label(if *rep > 0.0 {
                        format!("{rep:.2}")
                    } else {
                        "—".into()
                    });
                    ui.label(if *has {
                        format!("{est:.2}")
                    } else {
                        "unavailable".into()
                    });
                    ui.end_row();
                }
            });
    });
    ui.add_space(4.0);

    theme::container(ui, "Per model", |ui| {
        let mut rows: Vec<_> = by_model.iter().collect();
        rows.sort_by(|a, b| {
            b.1.1
                .unwrap_or(0.0)
                .partial_cmp(&a.1.1.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        egui::Grid::new("ai-cost-model")
            .striped(true)
            .show(ui, |ui| {
                ui.label(RichText::new("Model").strong());
                ui.label(RichText::new("Reported").strong());
                ui.label(RichText::new("Estimated (USD)").strong());
                ui.end_row();
                for (m, (rep, est)) in rows.iter().take(15) {
                    ui.label(*m);
                    ui.label(if *rep > 0.0 {
                        format!("{rep:.2}")
                    } else {
                        "—".into()
                    });
                    ui.label(
                        est.map(|c| format!("{c:.2}"))
                            .unwrap_or_else(|| "unavailable".into()),
                    );
                    ui.end_row();
                }
            });
    });
    ui.add_space(4.0);

    let series = aggregate::daily_estimated_cost(&usage, &filter, me.days);
    theme::container(ui, "Forecast", |ui| {
        match aggregate::forecast(&series, cfg.settings.monthly_budget_usd) {
            Some(f) => {
                theme::kv(
                    ui,
                    "Rate",
                    format!("{:.2} USD/day (from {} days)", f.per_day_usd, f.basis_days),
                );
                theme::kv(
                    ui,
                    "Projected 30-day spend",
                    format!("{:.2} USD", f.projected_30d_usd),
                );
                if let Some(d) = f.days_until_budget {
                    theme::kv(ui, "Days until budget exhausted", format!("{:.1}", d));
                }
                ui.label(
                    RichText::new(format!("Assumptions: {}", f.assumptions))
                        .small()
                        .color(p.text_dim),
                );
            }
            None => {
                ui.label("No estimated spend in the window yet — a forecast needs estimated (or reported) daily costs.");
            }
        }
        if !cfg.settings.exchange_rates.is_empty() {
            let est_total: f64 = by_provider.values().map(|(_, e, _)| e).sum();
            let (v, cur) = aggregate::convert_usd(
                est_total,
                &cfg.settings.display_currency,
                &cfg.settings.exchange_rates,
            );
            ui.label(format!(
                "Display conversion (explicit rate only): {v:.2} {cur}"
            ));
        }
        let credits: Vec<String> = cfg
            .accounts
            .iter()
            .filter_map(|a| usage.latest.get(&a.id))
            .flat_map(|st| st.balances.iter())
            .filter_map(|b| b.total.map(|t| format!("{:.2} {}", t, b.currency)))
            .collect();
        if !credits.is_empty() {
            theme::kv(ui, "Remaining credits", credits.join(" · "));
        }
        if cfg.settings.monthly_budget_usd > 0.0 {
            let month = aggregate::daily_estimated_cost(
                &usage,
                &aggregate::Filter {
                    since_day: Some(timeutil::day_index(timeutil::month_start(
                        crate::linux::now_secs(),
                    ))),
                    ..Default::default()
                },
                31,
            )
            .iter()
            .map(|(_, v)| *v)
            .sum::<f64>();
            theme::kv(
                ui,
                "Month-to-date (estimated)",
                format!(
                    "{month:.2} USD of {:.2} USD budget",
                    cfg.settings.monthly_budget_usd
                ),
            );
        }
    });
}
