//! Usage History tab: heatmap, daily table, exports.
use super::AiUi;
use crate::ai::{aggregate, store, timeutil, worker};
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(ui: &mut egui::Ui, _snap: &worker::Snapshot, me: &mut AiUi) {
    let usage = store::AiUsage::load();
    let mut filter = me.filter();
    filter.since_day = Some(
        timeutil::day_index(timeutil::day_start(crate::linux::now_secs()))
            .saturating_sub(me.days as u64 - 1),
    );
    let p = pal(ui);

    // heatmap: accounts × days
    theme::container(ui, "Utilization heatmap (quota samples, 90 days)", |ui| {
        let today = timeutil::day_index(crate::linux::now_secs());
        let start = today.saturating_sub(89);
        let accounts: Vec<String> = usage
            .quota_samples
            .iter()
            .map(|s| s.account.clone())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if accounts.is_empty() {
            ui.label(RichText::new("No quota samples yet — they are recorded when a provider reports a quota window (Codex, OpenRouter, …).").color(p.text_dim));
        } else {
            let cell = 12.0;
            let alias = |id: &str| {
                store::AiConfig::load()
                    .account(id)
                    .map(|a| a.alias.clone())
                    .unwrap_or_else(|| id.to_string())
            };
            for acct in &accounts {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(alias(acct)).small());
                    let per_day: std::collections::BTreeMap<u64, f64> = usage
                        .quota_samples
                        .iter()
                        .filter(|s| &s.account == acct)
                        .map(|s| (timeutil::day_index(s.ts), s.pct))
                        .collect();
                    for d in start..=today {
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(cell, cell), egui::Sense::hover());
                        let color = match per_day.get(&d) {
                            None => p.border.gamma_multiply(0.35),
                            Some(v) => {
                                let k = crate::ai::quota_kind(Some(*v));
                                theme::kind_color(&p, k)
                            }
                        };
                        ui.painter().rect_filled(rect, 2, color);
                        if let Some(v) = per_day.get(&d) {
                            ui.response().on_hover_text(format!(
                                "{} · {} — {:.0}%",
                                timeutil::fmt_day(d),
                                alias(acct),
                                v
                            ));
                        }
                    }
                });
            }
            ui.label(
                RichText::new("Gray = no sample · green < 75 % · orange ≥ 75 % · red ≥ 90 %")
                    .small()
                    .color(p.text_dim),
            );
        }
    });
    ui.add_space(8.0);

    // daily table
    theme::container(ui, &format!("Daily usage (last {} days)", me.days), |ui| {
        egui::ScrollArea::vertical()
            .max_height(260.0)
            .show(ui, |ui| {
                egui::Grid::new("ai-history-grid")
                    .striped(true)
                    .show(ui, |ui| {
                        for h in [
                            "Date",
                            "Provider",
                            "Model",
                            "Total tokens",
                            "Requests",
                            "Source",
                        ] {
                            ui.label(RichText::new(h).strong());
                        }
                        ui.end_row();
                        let mut shown = 0;
                        for (day, r) in usage.rows().into_iter().rev() {
                            if !filter.matches(day, &r) || r.usage.total() == 0 {
                                continue;
                            }
                            ui.label(timeutil::fmt_day(day));
                            ui.label(&r.provider);
                            ui.label(if r.model.is_empty() {
                                "(no model recorded)".into()
                            } else {
                                r.model.clone()
                            });
                            ui.label(crate::ai::cli_num(r.usage.total()));
                            ui.label(r.usage.requests.to_string());
                            ui.label(r.source.label());
                            ui.end_row();
                            shown += 1;
                            if shown >= 200 {
                                break;
                            }
                        }
                    });
            });
    });
    ui.add_space(4.0);
    theme::container(ui, "Exports", |ui| {
        ui.label("Exports contain usage statistics only — never credentials, prompts or conversation content.");
        ui.horizontal(|ui| {
            let day = timeutil::fmt_day(timeutil::day_index(crate::linux::now_secs()));
            if ui.button("Export CSV").clicked() {
                match store::write_export(
                    &format!("ai-usage-export-{day}.csv"),
                    &store::export_csv(&usage, &|_| true),
                ) {
                    Ok(pth) => ui.label(format!("written: {}", pth.display())),
                    Err(e) => ui.label(format!("error: {e}")),
                };
            }
            if ui.button("Export JSON").clicked() {
                match store::write_export(
                    &format!("ai-export-{day}.json"),
                    &store::export_json(&store::AiConfig::load(), &usage),
                ) {
                    Ok(pth) => ui.label(format!("written: {}", pth.display())),
                    Err(e) => ui.label(format!("error: {e}")),
                };
            }
        });
        let _ = aggregate::Filter::default();
    });
}
