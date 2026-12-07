//! AI Usage Settings tab: refresh, offline, collection, alerts, retention, currencies.
use super::AiUi;
use crate::ai::store;
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(ui: &mut egui::Ui, _me: &mut AiUi, cfg: &mut store::AiConfig) {
    let mut changed = false;
    let mut msg = None;
    let p = pal(ui);

    theme::container(ui, "Data collection", |ui| {
        changed |= ui
            .checkbox(
                &mut cfg.settings.offline,
                "Offline mode (no provider network calls; cached and local data only)",
            )
            .changed();
        changed |= ui
            .checkbox(
                &mut cfg.settings.local_collection,
                "Collect local usage from the providers' own files (Claude Code, Codex, vLLM)",
            )
            .changed();
        ui.label(RichText::new("Collection is read-only. Monitoring never sends inference requests and never uploads prompts, code or conversations.").small().color(p.text_dim));
    });
    ui.add_space(4.0);
    theme::container(ui, "Refresh", |ui| {
        ui.horizontal(|ui| {
            ui.label("API refresh interval");
            if ui
                .add(egui::Slider::new(&mut cfg.settings.refresh_secs, 60..=3600).suffix(" s"))
                .changed()
            {
                changed = true;
            }
        });
        ui.label(RichText::new("Local-file providers and local servers refresh at most once a minute regardless of this setting.").small().color(p.text_dim));
    });
    ui.add_space(4.0);
    theme::container(ui, "Alerts", |ui| {
        ui.label("Quota thresholds (%):");
        ui.horizontal(|ui| {
            let mut t = cfg.settings.thresholds.clone();
            for label in [50u64, 75, 90, 100] {
                let mut on = t.contains(&label);
                if ui.checkbox(&mut on, format!("{label}%")).changed() {
                    if on {
                        t.push(label);
                    } else {
                        t.retain(|x| *x != label);
                    }
                    changed = true;
                }
            }
            t.sort_unstable();
            t.dedup();
            cfg.settings.thresholds = t;
        });
        ui.horizontal(|ui| {
            ui.label("Notification cooldown");
            if ui
                .add(
                    egui::Slider::new(&mut cfg.settings.alert_cooldown_secs, 300..=86400)
                        .suffix(" s"),
                )
                .changed()
            {
                changed = true;
            }
        });
        changed |= ui
            .checkbox(
                &mut cfg.settings.desktop_notifications,
                "Desktop notifications (notify-send) in addition to in-app alerts",
            )
            .changed();
        ui.horizontal(|ui| {
            ui.label("Monthly budget (USD, estimated spend, empty = off):");
            let mut budget = fmt_budget(cfg.settings.monthly_budget_usd);
            if ui
                .add(egui::TextEdit::singleline(&mut budget).desired_width(90.0))
                .changed()
            {
                cfg.settings.monthly_budget_usd = parse_budget(&budget);
                changed = true;
            }
        });
        ui.label(RichText::new("Duplicate notifications are suppressed per (kind, level, account) by the cooldown; a higher level re-fires immediately.").small().color(p.text_dim));
    });
    ui.add_space(4.0);
    theme::container(ui, "Storage & currencies", |ui| {
        ui.horizontal(|ui| {
            ui.label("History retention");
            if ui
                .add(egui::Slider::new(&mut cfg.settings.retention_days, 30..=3650).suffix(" days"))
                .changed()
            {
                changed = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Display currency (explicit rates only):");
            let mut disp = cfg.settings.display_currency.clone();
            egui::ComboBox::from_id_salt("ai-cur")
                .selected_text(disp.clone())
                .show_ui(ui, |ui| {
                    for c in ["USD", "EUR", "CNY", "GBP", "JPY"] {
                        ui.selectable_value(&mut disp, c.to_string(), c);
                    }
                });
            if disp != cfg.settings.display_currency {
                cfg.settings.display_currency = disp;
                changed = true;
            }
        });
        let rates: Vec<String> = cfg
            .settings
            .exchange_rates
            .iter()
            .map(|(c, r)| format!("1 USD = {r} {c}"))
            .collect();
        let rate_note = if rates.is_empty() {
            "No exchange rates configured: estimated costs stay in USD and provider-reported costs stay in their own currency.".to_string()
        } else {
            format!("Configured rates: {}", rates.join(", "))
        };
        theme::note(ui, theme::Kind::Info, &rate_note);
        ui.horizontal(|ui| {
            ui.label("Add rate:");
            ui.label(RichText::new("exchange_rates in ai-config.json (JSON), e.g. \"EUR\": 0.92 — used only for display").small().color(p.text_dim));
        });
    });
    ui.add_space(4.0);
    theme::container(ui, "Storage locations", |ui| {
        theme::kv(
            ui,
            "Config (accounts, settings)",
            crate::ai::store::ai_dir()
                .join("ai-config.json")
                .display()
                .to_string(),
        );
        theme::kv(
            ui,
            "Usage history",
            crate::ai::store::ai_dir()
                .join("ai-usage.json")
                .display()
                .to_string(),
        );
        theme::kv(
            ui,
            "Model catalogs (cache)",
            crate::ai::store::ai_dir()
                .join("ai-models.json")
                .display()
                .to_string(),
        );
        theme::kv(
            ui,
            "Benchmarks (user-recorded)",
            crate::ai::store::ai_dir()
                .join("ai-benchmarks.json")
                .display()
                .to_string(),
        );
        ui.label(RichText::new("Files are 0600 in a 0700 directory; credentials live only in the Secret Service (or session memory).").small().color(p.text_dim));
    });

    if changed {
        if let Err(e) = cfg.save() {
            msg = Some((false, e));
        } else {
            msg = Some((true, "AI settings saved".into()));
        }
    }
    if let Some((ok, m)) = msg {
        theme::note(
            ui,
            if ok {
                theme::Kind::Success
            } else {
                theme::Kind::Error
            },
            &m,
        );
    }
}

fn fmt_budget(v: f64) -> String {
    if v == 0.0 {
        String::new()
    } else {
        format!("{v:.2}")
    }
}

fn parse_budget(s: &str) -> f64 {
    s.trim().parse::<f64>().unwrap_or(0.0)
}

fn parse_rate(s: &str) -> Option<(String, f64)> {
    let (cur, val) = s.split_once('=')?;
    let cur = cur.trim().to_uppercase();
    let val = val.trim().parse::<f64>().ok()?;
    (cur.len() == 3 && val > 0.0).then_some((cur, val))
}
