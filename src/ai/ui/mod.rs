//! AI Usage GUI (Cloudscape-inspired, same visual language as the other pages).
pub mod accounts;
pub mod compare;
pub mod costs;
pub mod history;
pub mod overview;
pub mod providers;
pub mod quotas;
pub mod settings_tab;
pub mod tokens;

use crate::ai::{aggregate, store, worker};
use eframe::egui;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Overview,
    Providers,
    Accounts,
    Tokens,
    Quotas,
    Compare,
    Costs,
    History,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 9] = [
        Tab::Overview,
        Tab::Providers,
        Tab::Accounts,
        Tab::Tokens,
        Tab::Quotas,
        Tab::Compare,
        Tab::Costs,
        Tab::History,
        Tab::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Tab::Overview => "Overview",
            Tab::Providers => "Providers",
            Tab::Accounts => "Accounts",
            Tab::Tokens => "Token Usage",
            Tab::Quotas => "Quotas & Limits",
            Tab::Compare => "Model Comparison",
            Tab::Costs => "Cost Analytics",
            Tab::History => "Usage History",
            Tab::Settings => "Settings",
        }
    }
}

/// Draft row for recording a benchmark result in the Comparison tab.
#[derive(Default, Clone)]
pub struct BenchDraft {
    pub model: String,
    pub benchmark: usize,
    pub custom: String,
    pub score: String,
    pub source: String,
    pub date: String,
    pub version: String,
    pub conditions: String,
}

/// GUI state of the AI Usage page.
pub struct AiUi {
    pub worker: Option<worker::Worker>,
    pub tab: Tab,
    /// Filters shared by Overview/Tokens/Quotas/Costs/History.
    pub filter_provider: Option<crate::ai::Provider>,
    pub filter_account: Option<String>,
    pub filter_model: String,
    pub search: String,
    pub sort_key: usize,
    pub sort_desc: bool,
    pub days: usize,
    pub add_provider: Option<usize>,
    pub add_key: String,
    pub add_alias: String,
    pub add_url: String,
    pub confirm_remove: Option<String>,
    pub edit_account: Option<String>,
    pub edit_price: String,
    pub edit_currency: String,
    pub benchmark_draft: BenchDraft,
    pub save_msg: Option<(bool, String)>,
}

impl Default for AiUi {
    fn default() -> Self {
        AiUi {
            worker: None,
            tab: Tab::Overview,
            filter_provider: None,
            filter_account: None,
            filter_model: String::new(),
            search: String::new(),
            sort_key: 0,
            sort_desc: true,
            days: 30,
            add_provider: None,
            add_key: String::new(),
            add_alias: String::new(),
            add_url: String::new(),
            confirm_remove: None,
            edit_account: None,
            edit_price: String::new(),
            edit_currency: "USD".into(),
            benchmark_draft: Default::default(),
            save_msg: None,
        }
    }
}

impl AiUi {
    /// Start the background worker on first visit of the page.
    pub fn ensure_worker(&mut self, ctx: &egui::Context) {
        if self.worker.is_none() {
            let ctx = ctx.clone();
            self.worker = Some(worker::Worker::start(move || ctx.request_repaint()));
        }
    }

    pub fn snapshot(&self) -> Option<Arc<worker::Snapshot>> {
        self.worker.as_ref().map(|w| w.snapshot())
    }

    pub fn refresh_all(&self) {
        if let Some(w) = &self.worker {
            w.request_refresh(None);
        }
    }

    pub fn refresh_account(&self, id: &str) {
        if let Some(w) = &self.worker {
            w.request_refresh(Some(id));
        }
    }

    /// The aggregate filter matching the current filter widgets.
    pub fn filter(&self) -> aggregate::Filter {
        aggregate::Filter {
            provider: self.filter_provider,
            account: self.filter_account.clone(),
            model: if self.filter_model.trim().is_empty() {
                None
            } else {
                Some(self.filter_model.trim().to_string())
            },
            since_day: None,
            until_day: None,
        }
    }

    pub fn page(&mut self, ui: &mut egui::Ui, notices: &mut crate::app::Notices) {
        self.ensure_worker(ui.ctx());
        let snap = self.snapshot();
        let p = crate::theme::pal(ui);
        crate::theme::page_title(
            ui,
            "AI Usage",
            "Providers, accounts, tokens, quotas, models and costs — labeled official / local / estimated / unavailable, never invented",
        );

        // tab bar
        ui.horizontal(|ui| {
            for t in Tab::ALL {
                let sel = self.tab == t;
                if ui.selectable_label(sel, t.label()).clicked() {
                    self.tab = t;
                }
                ui.separator();
            }
            if ui.button("Refresh all").clicked() {
                self.refresh_all();
                notices.push(crate::theme::Kind::Info, "Refreshing AI accounts…");
            }
        });
        ui.add_space(6.0);

        let Some(snap) = snap else {
            ui.centered_and_justified(|ui| ui.spinner());
            return;
        };
        // filter bar (not on Providers / Settings)
        if matches!(
            self.tab,
            Tab::Overview
                | Tab::Tokens
                | Tab::Quotas
                | Tab::Costs
                | Tab::History
                | Tab::Compare
                | Tab::Accounts
        ) {
            filter_bar(ui, self, &snap);
            ui.add_space(4.0);
        }
        if let Some((ok, msg)) = self.save_msg.take() {
            notices.push(
                if ok {
                    crate::theme::Kind::Success
                } else {
                    crate::theme::Kind::Error
                },
                msg,
            );
        }
        let mut cfg = store::AiConfig::load();
        match self.tab {
            Tab::Overview => overview::tab(ui, &snap, self),
            Tab::Providers => providers::tab(ui, &snap),
            Tab::Accounts => accounts::tab(ui, &snap, self, &mut cfg, notices),
            Tab::Tokens => tokens::tab(ui, &snap, self),
            Tab::Quotas => quotas::tab(ui, &snap, self),
            Tab::Compare => compare::tab(ui, &snap, self),
            Tab::Costs => costs::tab(ui, &snap, self),
            Tab::History => history::tab(ui, &snap, self),
            Tab::Settings => settings_tab::tab(ui, self, &mut cfg),
        }
        let _ = p;
    }
}

/// Provider/account/model filter row + freshness label.
fn filter_bar(ui: &mut egui::Ui, me: &mut AiUi, snap: &worker::Snapshot) {
    ui.horizontal(|ui| {
        ui.label("Provider:");
        egui::ComboBox::from_id_salt("ai-filter-provider")
            .selected_text(
                me.filter_provider
                    .map(|p| p.id().to_string())
                    .unwrap_or_else(|| "all".into()),
            )
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(me.filter_provider.is_none(), "all")
                    .clicked()
                {
                    me.filter_provider = None;
                }
                for p in crate::ai::Provider::ALL {
                    if ui
                        .selectable_label(me.filter_provider == Some(*p), p.id())
                        .clicked()
                    {
                        me.filter_provider = Some(*p);
                    }
                }
            });
        ui.label("Account:");
        egui::ComboBox::from_id_salt("ai-filter-account")
            .selected_text(me.filter_account.clone().unwrap_or_else(|| "all".into()))
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(me.filter_account.is_none(), "all")
                    .clicked()
                {
                    me.filter_account = None;
                }
                for a in &snap.accounts {
                    if ui
                        .selectable_label(
                            me.filter_account.as_deref() == Some(a.account.id.as_str()),
                            &a.account.alias,
                        )
                        .clicked()
                    {
                        me.filter_account = Some(a.account.id.clone());
                    }
                }
            });
        ui.label("Model:");
        ui.add(
            egui::TextEdit::singleline(&mut me.filter_model)
                .hint_text("substring")
                .desired_width(140.0),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "updated {} ago",
                    crate::linux::human_duration(
                        crate::linux::now_secs().saturating_sub(snap.updated)
                    )
                ))
                .small()
                .color(crate::theme::pal(ui).text_dim),
            );
        });
    });
}
