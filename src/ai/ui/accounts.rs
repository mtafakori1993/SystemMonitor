//! Accounts tab: add / edit / enable / disable / refresh / remove accounts.
use super::AiUi;
use crate::ai::{Provider, store, worker};
use crate::app::Notices;
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(
    ui: &mut egui::Ui,
    snap: &worker::Snapshot,
    me: &mut AiUi,
    cfg: &mut store::AiConfig,
    notices: &mut Notices,
) {
    let p = pal(ui);

    // add-account dialog
    theme::container(ui, "Add account", |ui| {
        ui.horizontal(|ui| {
            ui.label("Provider:");
            egui::ComboBox::from_id_salt("ai-add-provider")
                .selected_text(
                    me.add_provider
                        .map(|i| Provider::ALL[i].id().to_string())
                        .unwrap_or_else(|| "choose…".into()),
                )
                .show_ui(ui, |ui| {
                    for (i, pr) in Provider::ALL.iter().enumerate() {
                        ui.selectable_value(&mut me.add_provider, Some(i), pr.id());
                    }
                });
            ui.label("Alias:");
            ui.add(
                egui::TextEdit::singleline(&mut me.add_alias)
                    .hint_text("optional")
                    .desired_width(110.0),
            );
            ui.label("API key:");
            ui.add(
                egui::TextEdit::singleline(&mut me.add_key)
                    .password(true)
                    .hint_text("stored in the Secret Service")
                    .desired_width(170.0),
            );
            ui.label("Base URL (custom/local):");
            ui.add(
                egui::TextEdit::singleline(&mut me.add_url)
                    .hint_text("https://host/v1 or http://127.0.0.1:11434")
                    .desired_width(190.0),
            );
            if theme::primary_button(ui, "Add").clicked() {
                add_account(me, cfg, notices);
            }
        });
        ui.label(RichText::new("Keys are stored in the desktop Secret Service when available; without one the key is kept for this session only and never written to disk. Environment keys (OPENROUTER_API_KEY …) are picked up automatically by name.").small().color(p.text_dim));
    });
    ui.add_space(8.0);

    if snap.accounts.is_empty() {
        theme::note(
            ui,
            theme::Kind::Inactive,
            "No accounts yet. Detected tools (Claude Code, Codex, …) are adopted automatically on the first refresh; add API accounts above.",
        );
        return;
    }

    for av in &snap.accounts {
        account_card(ui, me, cfg, notices, av);
        ui.add_space(4.0);
    }
}

fn account_card(
    ui: &mut egui::Ui,
    me: &mut AiUi,
    _cfg: &mut store::AiConfig,
    notices: &mut Notices,
    av: &worker::AccountView,
) {
    let a = &av.account;
    let st = &av.state;
    let p = pal(ui);
    theme::container_with(
        ui,
        &a.alias,
        |_| {},
        |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(a.provider.id()).small());
                ui.label(
                    RichText::new(st.data_source_label())
                        .small()
                        .color(p.text_dim),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Refresh").clicked() {
                        me.refresh_account(&a.id);
                        notices.push(theme::Kind::Info, format!("Refreshing {}…", a.alias));
                    }
                    if ui
                        .button(if a.enabled { "Disable" } else { "Enable" })
                        .clicked()
                    {
                        let id = a.id.clone();
                        let _ = store::AiConfig::update(|c| {
                            if let Some(x) = c.accounts.iter_mut().find(|x| x.id == id) {
                                x.enabled = !x.enabled;
                            }
                        });
                    }
                    if ui.button("Remove").clicked() {
                        me.confirm_remove = Some(a.id.clone());
                    }
                });
            });
            ui.horizontal(|ui| {
                theme::status(
                    ui,
                    if st.auth.ok() {
                        theme::Kind::Success
                    } else if st.last_sync.is_some() {
                        theme::Kind::Warning
                    } else {
                        theme::Kind::Inactive
                    },
                    &st.auth.short(),
                );
                if let Some(sub) = &st.subscription {
                    if !sub.plan.is_empty() {
                        ui.label(RichText::new(format!("plan: {}", sub.plan)).small());
                    }
                    if let Some(exp) = sub.expires_at {
                        ui.label(
                            RichText::new(format!(
                                "expires {}",
                                crate::ai::timeutil::human_until(
                                    crate::linux::now_secs(),
                                    Some(exp)
                                )
                            ))
                            .small(),
                        );
                    }
                }
                if let Some(n) = st.model_count {
                    ui.label(RichText::new(format!("{} models", n)).small());
                }
                if let Some(l) = st.latency_ms {
                    ui.label(RichText::new(format!("{} ms", l)).small().color(p.text_dim));
                }
                for b in &st.balances {
                    if let Some(t) = b.total {
                        ui.label(
                            RichText::new(format!("{:.2} {} remaining", t, b.currency)).small(),
                        );
                    }
                }
            });
            if let Some(e) = &st.last_error {
                ui.label(RichText::new(format!("error: {e}")).small().color(p.danger));
            }
            // expandable details
            ui.collapsing(RichText::new("Details").small(), |ui| {
                theme::kv(ui, "Account id", a.id.clone());
                theme::kv(ui, "Source", st.data_source_label());
                theme::kv(
                    ui,
                    "Credential",
                    match (a.env_var.as_deref(), a.secret_ref.as_deref()) {
                        (Some(v), _) => format!("environment variable {v} (name only)"),
                        (_, Some(_)) => "Secret Service entry (keyring)".into(),
                        _ => "none (local tool auth or public endpoint)".into(),
                    },
                );
                if let Some(u) = &a.base_url {
                    theme::kv(ui, "Base URL", u.clone());
                }
                ui.horizontal(|ui| {
                    ui.label("Monthly subscription price:");
                    if ui.button("Edit").clicked() {
                        me.edit_account = Some(a.id.clone());
                        me.edit_price = a
                            .subscription_price
                            .as_ref()
                            .map(|(v, _)| v.to_string())
                            .unwrap_or_default();
                        me.edit_currency = a
                            .subscription_price
                            .as_ref()
                            .map(|(_, c)| c.clone())
                            .unwrap_or_else(|| a.currency.clone());
                    }
                });
                if me.edit_account.as_deref() == Some(a.id.as_str()) {
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut me.edit_price).desired_width(80.0));
                        egui::ComboBox::from_id_salt("ai-edit-cur")
                            .selected_text(me.edit_currency.clone())
                            .show_ui(ui, |ui| {
                                for c in ["USD", "EUR", "CNY", "GBP", "JPY"] {
                                    ui.selectable_value(&mut me.edit_currency, c.to_string(), c);
                                }
                            });
                        if ui.button("Save").clicked() {
                            let price = me
                                .edit_price
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .filter(|v| *v >= 0.0);
                            let cur = me.edit_currency.clone();
                            let id = a.id.clone();
                            let r = store::AiConfig::update(|c| {
                                if let Some(x) = c.accounts.iter_mut().find(|x| x.id == id) {
                                    x.subscription_price = price.map(|v| (v, cur.clone()));
                                }
                            });
                            me.edit_account = None;
                            me.save_msg = Some(match r {
                                Ok(()) => (true, "Subscription price saved".into()),
                                Err(e) => (false, e),
                            });
                        }
                    });
                }
            });
            // remove confirmation
            if me.confirm_remove.as_deref() == Some(a.id.as_str()) {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(
                            "Remove this account (a stored keyring credential is deleted)?",
                        )
                        .color(p.danger),
                    );
                    if theme::danger_button(ui, "Remove").clicked() {
                        let id = a.id.clone();
                        let has_secret = a.secret_ref.is_some();
                        let r = store::AiConfig::update(|c| c.accounts.retain(|x| x.id != id));
                        let r = r.and_then(|()| {
                            if has_secret {
                                store::secret_delete(&id)
                            } else {
                                Ok(())
                            }
                        });
                        me.confirm_remove = None;
                        me.save_msg = Some(match r {
                            Ok(()) => (true, format!("Removed {}", a.alias)),
                            Err(e) => (false, e),
                        });
                    }
                    if ui.button("Cancel").clicked() {
                        me.confirm_remove = None;
                    }
                });
            }
        },
    );
}

fn add_account(me: &mut AiUi, cfg: &mut store::AiConfig, notices: &mut Notices) {
    let Some(idx) = me.add_provider else {
        me.save_msg = Some((false, "Choose a provider first".into()));
        return;
    };
    let provider = Provider::ALL[idx];
    let key = me.add_key.trim().to_string();
    let mut a = crate::ai::Account::new(
        provider,
        &if me.add_alias.trim().is_empty() {
            crate::ai::provider_name(provider).to_string()
        } else {
            me.add_alias.trim().to_string()
        },
    );
    a.base_url = if me.add_url.trim().is_empty() {
        None
    } else {
        Some(me.add_url.trim().trim_end_matches('/').to_string())
    };
    if !key.is_empty() {
        match store::secret_store(&a.id, &key) {
            Ok(()) => {
                a.secret_ref = Some(a.id.clone());
                notices.push(theme::Kind::Success, "Key stored in the Secret Service");
            }
            Err(e) => {
                a.session_key = Some(key);
                notices.push(theme::Kind::Warning, format!("No Secret Service available ({e}); the key is kept for this session only and is NOT saved to disk"));
            }
        }
    }
    cfg.accounts.push(a.clone());
    let r = cfg.save();
    me.add_key.clear();
    me.add_alias.clear();
    me.add_url.clear();
    me.save_msg = Some(match r {
        Ok(()) => {
            me.refresh_account(&a.id);
            (true, format!("Added {} — refreshing…", a.alias))
        }
        Err(e) => (false, e),
    });
}
