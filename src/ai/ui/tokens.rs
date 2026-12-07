//! Token Usage tab: per account/model token metrics with per-source labels.
use super::AiUi;
use crate::ai::{Usage, store, timeutil, worker};
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};
use std::collections::BTreeMap;

pub fn tab(ui: &mut egui::Ui, _snap: &worker::Snapshot, me: &mut AiUi) {
    let usage = store::AiUsage::load();
    let mut filter = me.filter();
    filter.since_day =
        Some(timeutil::day_index(crate::linux::now_secs()).saturating_sub(me.days as u64 - 1));
    let p = pal(ui);

    // per (account, model) totals in the window
    let mut rows: BTreeMap<(String, String), (Usage, crate::ai::Source)> = BTreeMap::new();
    for (day, r) in usage.rows() {
        if filter.matches(day, &r) {
            let e = rows
                .entry((r.account.clone(), r.model.clone()))
                .or_default();
            e.0.add(&r.usage);
            e.1 = r.source;
        }
    }
    let alias_of = |id: &str| {
        crate::ai::store::AiConfig::load()
            .account(id)
            .map(|a| a.alias.clone())
            .unwrap_or_else(|| id.to_string())
    };

    theme::container(
        ui,
        &format!("Token metrics (last {} days, UTC)", me.days),
        |ui| {
            if rows.is_empty() {
                theme::note(
                    ui,
                    theme::Kind::Inactive,
                    "No token data in this window. Sources: local provider logs (Claude Code, Codex, vLLM), the OpenAI Usage API, or the Anthropic admin usage report. Unsupported providers are listed as such under Providers.",
                );
                return;
            }
            egui::Grid::new("ai-tokens-grid")
                .striped(true)
                .min_col_width(60.0)
                .show(ui, |ui| {
                    for h in [
                        "Account",
                        "Model",
                        "Input",
                        "Cached read",
                        "Cache write",
                        "Output",
                        "Reasoning",
                        "Total",
                        "Requests",
                        "Source",
                    ] {
                        ui.label(RichText::new(h).strong());
                    }
                    ui.end_row();
                    let mut total = Usage::default();
                    for ((acc, model), (u, src)) in &rows {
                        total.add(u);
                        ui.label(alias_of(acc));
                        ui.label(if model.is_empty() {
                            "(no model recorded)"
                        } else {
                            model
                        });
                        ui.label(crate::ai::cli_num(u.input));
                        ui.label(crate::ai::cli_num(u.cached_read));
                        ui.label(crate::ai::cli_num(u.cache_write));
                        ui.label(crate::ai::cli_num(u.output));
                        ui.label(crate::ai::cli_num(u.reasoning));
                        ui.label(RichText::new(crate::ai::cli_num(u.total())).strong());
                        ui.label(u.requests.to_string());
                        ui.label(RichText::new(src.label()).small().color(match src {
                            crate::ai::Source::Official => p.success,
                            crate::ai::Source::Local => p.accent,
                            crate::ai::Source::Estimated | crate::ai::Source::Cached => p.warning,
                            _ => p.text_dim,
                        }));
                        ui.end_row();
                    }
                    ui.label(RichText::new("Total").strong());
                    ui.label("");
                    for v in [
                        total.input,
                        total.cached_read,
                        total.cache_write,
                        total.output,
                        total.reasoning,
                        total.total(),
                    ] {
                        ui.label(RichText::new(crate::ai::cli_num(v)).strong());
                    }
                    ui.label(total.requests.to_string());
                    ui.label("");
                    ui.end_row();
                });
            ui.label(RichText::new("Cached reads, cache writes and reasoning tokens are separate buckets; nothing is double-counted and nothing unavailable is shown as zero.").small().color(p.text_dim));
        },
    );
    ui.add_space(8.0);

    // daily / weekly / monthly buckets
    theme::container(ui, "Daily / weekly / monthly consumption", |ui| {
        let today = timeutil::day_index(crate::linux::now_secs());
        for (label, days) in [
            ("Today", 1usize),
            ("This week (Mon-based)", 7),
            ("This month", 31),
        ] {
            let mut u = Usage::default();
            let start = today + 1 - days as u64;
            for (day, r) in usage.rows() {
                if day >= start && filter.matches(day, &r) {
                    u.add(&r.usage);
                }
            }
            theme::kv(
                ui,
                label,
                format!(
                    "{} tokens · {} requests",
                    crate::ai::cli_num(u.total()),
                    u.requests
                ),
            );
        }
    });
}
