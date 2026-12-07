//! Overview tab: summary cards, token-over-time chart and distributions.
use super::AiUi;
use crate::ai::{aggregate, timeutil, worker};
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(ui: &mut egui::Ui, snap: &worker::Snapshot, me: &mut AiUi) {
    let s = &snap.summary;
    let p = pal(ui);

    theme::card_grid(ui, 170.0, 4, |ui, i| {
        let (caption, value, note) = match i {
            0 => (
                "Connected providers",
                s.providers_connected.to_string(),
                "providers with a connected account",
            ),
            1 => (
                "Active accounts",
                format!("{} of {}", s.accounts_active, s.accounts_total),
                "enabled accounts",
            ),
            2 => (
                "Models known",
                if s.models_total > 0 {
                    s.models_total.to_string()
                } else {
                    "none yet".into()
                },
                "across the cached catalogs",
            ),
            _ => (
                "Tokens consumed (history)",
                crate::ai::cli_num(s.tokens.total()),
                "per-source labels on the Token Usage tab",
            ),
        };
        theme::container(ui, caption, |ui| {
            theme::big_value(ui, "", &value, None);
            ui.label(RichText::new(note).small().color(p.text_dim));
        });
    });
    ui.add_space(4.0);
    theme::card_grid(ui, 170.0, 4, |ui, i| {
        let p = pal(ui);
        let (caption, value, note, color) = match i {
            0 => (
                "API requests",
                crate::ai::cli_num(s.tokens.requests),
                "where reported or observed",
                None,
            ),
            1 => (
                "Reported spend",
                if s.cost_reported.is_empty() {
                    "unavailable".into()
                } else {
                    s.cost_reported
                        .iter()
                        .map(|(c, v)| format!("{v:.2} {c}"))
                        .collect::<Vec<_>>()
                        .join(" + ")
                },
                "official provider data",
                Some(p.success),
            ),
            2 => (
                "Estimated spend",
                s.cost_estimated_usd
                    .map(|c| format!("{c:.2} USD"))
                    .unwrap_or_else(|| "unavailable".into()),
                "calculated from published prices",
                Some(p.warning),
            ),
            _ => (
                "Subscriptions",
                if s.subscription_monthly.is_empty() {
                    "none configured".into()
                } else {
                    s.subscription_monthly
                        .iter()
                        .map(|(c, v)| format!("{v:.2} {c}"))
                        .collect::<Vec<_>>()
                        .join(" + ")
                },
                "per month, user-entered",
                None,
            ),
        };
        theme::container(ui, caption, |ui| {
            theme::big_value(ui, "", &value, color);
            ui.label(RichText::new(note).small().color(p.text_dim));
        });
    });
    ui.add_space(4.0);
    // credits / approaching / most-used row
    theme::card_grid(ui, 190.0, 3, |ui, i| {
        let p = pal(ui);
        match i {
            0 => theme::container(ui, "Credits remaining", |ui| {
                if s.credits.is_empty() {
                    ui.label(RichText::new("unavailable").color(p.text_dim));
                    ui.label(
                        RichText::new("official balances per currency (never merged)")
                            .small()
                            .color(p.text_dim),
                    );
                } else {
                    theme::big_value(
                        ui,
                        "",
                        &s.credits
                            .iter()
                            .map(|(c, v)| format!("{v:.2} {c}"))
                            .collect::<Vec<_>>()
                            .join(" + "),
                        None,
                    );
                }
            }),
            1 => theme::container(ui, "Approaching limits", |ui| {
                if s.approaching_limit.is_empty() {
                    ui.label("none ≥ 75 %");
                } else {
                    for a in s.approaching_limit.iter().take(4) {
                        ui.label(RichText::new(a).color(p.warning));
                    }
                }
            }),
            _ => theme::container(ui, "Most used", |ui| {
                theme::kv(
                    ui,
                    "Provider",
                    s.most_used_provider.clone().unwrap_or_else(|| "—".into()),
                );
                theme::kv(
                    ui,
                    "Model",
                    s.most_used_model.clone().unwrap_or_else(|| "—".into()),
                );
            }),
        };
    });

    ui.add_space(8.0);
    if !s.upcoming_resets.is_empty() {
        let now = crate::linux::now_secs();
        theme::container(ui, "Upcoming quota resets", |ui| {
            for (alias, t) in s.upcoming_resets.iter().take(6) {
                theme::kv(
                    ui,
                    alias,
                    format!("in {}", timeutil::human_until(now, Some(*t))),
                );
            }
        });
        ui.add_space(8.0);
    }

    // token usage over time
    theme::container(ui, "Token usage over time (UTC days)", |ui| {
        if snap.token_series.iter().all(|(_, v)| *v == 0.0) {
            theme::note(
                ui,
                theme::Kind::Inactive,
                "No token history yet. Local collection reads Claude Code / Codex / vLLM data; API usage needs a key with usage scope.",
            );
        } else {
            let data: std::collections::VecDeque<f32> =
                snap.token_series.iter().map(|(_, v)| *v).collect();
            let series = [crate::charts::Series {
                name: "tokens",
                color: p.accent,
                data: &data,
            }];
            crate::charts::line_chart(
                ui,
                140.0,
                snap.token_series.len().max(2),
                &series,
                None,
                &|v| crate::ai::cli_num(v as u64),
            );
            if let (Some(first), Some(last)) = (snap.token_series.front(), snap.token_series.back())
            {
                ui.label(
                    RichText::new(format!(
                        "{} … {} (UTC days)",
                        timeutil::fmt_day(first.0),
                        timeutil::fmt_day(last.0)
                    ))
                    .small()
                    .color(p.text_dim),
                );
            }
        }
    });
    ui.add_space(8.0);

    // distributions (honoring the filter)
    let usage = crate::ai::store::AiUsage::load();
    let filter = me.filter();
    theme::card_grid(ui, 320.0, 2, |ui, i| {
        match i {
            0 => theme::container(ui, "Provider usage distribution", |ui| {
                let d = aggregate::distribution(&usage, &filter, aggregate::By::Provider);
                dist_bar(ui, &d);
            }),
            _ => theme::container(ui, "Input vs output vs cache", |ui| {
                let d = aggregate::distribution(&usage, &filter, aggregate::By::TokenKind);
                dist_bar(ui, &d);
            }),
        };
    });
}

fn dist_bar(ui: &mut egui::Ui, d: &[(String, f64)]) {
    let p = pal(ui);
    if d.is_empty() {
        ui.label(RichText::new("no data in the current filter").color(p.text_dim));
        return;
    }
    let colors = p.series;
    let parts: Vec<(&str, eframe::egui::Color32, f64)> = d
        .iter()
        .enumerate()
        .map(|(i, (name, v))| (name.as_str(), colors[i % colors.len()], *v))
        .collect();
    crate::charts::stacked_bar(ui, 18.0, &parts, &|v| crate::ai::cli_num(v as u64));
}
