//! Quotas & Limits tab: utilization bars, reset countdowns, per-source labels.
use super::AiUi;
use crate::ai::worker;
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(ui: &mut egui::Ui, snap: &worker::Snapshot, me: &mut AiUi) {
    let filter = me.filter();
    let mut any = false;
    for av in &snap.accounts {
        if !filter.matches_account(&av.account.id, av.account.provider) {
            continue;
        }
        if av.state.quotas.is_empty() {
            continue;
        }
        any = true;
        let a = &av.account;
        theme::container(ui, &format!("{} ({})", a.alias, a.provider.id()), |ui| {
            let now = crate::linux::now_secs();
            for q in &av.state.quotas {
                let pct = q.pct();
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&q.name).strong());
                    ui.label(RichText::new(q.window.label()).small());
                    match pct {
                        Some(p) => {
                            let kind = crate::ai::quota_kind(Some(p));
                            let _color = theme::kind_color(&pal(ui), kind);
                            // green healthy, yellow approaching, orange high, red critical
                            let color = if p >= crate::ai::QUOTA_RED {
                                pal(ui).danger
                            } else if p >= crate::ai::QUOTA_ORANGE {
                                rgb_orange(ui)
                            } else if p >= 50.0 {
                                pal(ui).warning
                            } else {
                                pal(ui).success
                            };
                            theme::meter(ui, (p / 100.0) as f32, color, 10.0);
                            ui.label(RichText::new(format!("{:.0}%", p)).color(color));
                        }
                        None => {
                            theme::meter(ui, 0.0, pal(ui).border, 10.0);
                            ui.label(RichText::new("unavailable").color(pal(ui).text_dim));
                        }
                    }
                });
                ui.horizontal(|ui| {
                    let p = pal(ui);
                    if let (Some(r), Some(l)) = (q.remaining, q.limit) {
                        ui.label(format!("{:.0} of {:.0} {} remaining", r, l, q.kind.unit()));
                    } else if let Some(l) = q.limit {
                        ui.label(format!("limit: {:.0} {}", l, q.kind.unit()));
                    }
                    match q.resets_at {
                        Some(r) => ui.label(format!(
                            "resets in {}",
                            crate::ai::timeutil::human_until(now, Some(r))
                        )),
                        None => ui.label(RichText::new("no reset time reported").color(p.text_dim)),
                    };
                    ui.label(
                        RichText::new(format!("source: {}", q.source.label()))
                            .small()
                            .color(p.text_dim),
                    );
                });
                ui.add_space(2.0);
            }
        });
        ui.add_space(4.0);
    }
    if !any {
        theme::note(
            ui,
            theme::Kind::Inactive,
            "No quota data. Quota windows come from: Codex session logs (primary/secondary windows), OpenRouter credits and key limits, and locally observed vLLM counters. Providers without a documented quota interface are Unsupported — see Providers.",
        );
    }
    // note about account utilization history
    theme::container(ui, "Utilization history", |ui| {
        ui.label("Daily quota-utilization samples are stored (90 days) and rendered on the Usage History tab as a heatmap.");
    });
}

fn rgb_orange(ui: &egui::Ui) -> eframe::egui::Color32 {
    // orange band (75–90 %): blend of warning and danger
    let p = pal(ui);
    p.warning.gamma_multiply(0.8)
}
