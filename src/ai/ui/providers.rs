//! Providers tab: the capability matrix with live detection status.
use crate::ai::{detect, worker};
use crate::theme::{self, pal};
use eframe::egui::{self, RichText};

pub fn tab(ui: &mut egui::Ui, _snap: &worker::Snapshot) {
    let dets = detect::scan();
    theme::container(ui, "Provider capability matrix", |ui| {
        ui.label(RichText::new("Supported = offered through a documented interface (API endpoint, config file or the provider's own local logs). Everything else is shown as Unsupported rather than guessed.").small());
        ui.add_space(4.0);
        let header = ["Provider", "Detected", "Supported", "Notes"];
        let rows = crate::ai::providers::matrix();
        egui::Grid::new("ai-providers-grid")
            .striped(true)
            .min_col_width(60.0)
            .show(ui, |ui| {
                for h in header {
                    ui.label(RichText::new(h).strong());
                }
                ui.end_row();
                for row in &rows {
                    let p = pal(ui);
                    let det = dets.iter().find(|d| d.provider == row.provider);
                    ui.label(row.provider.id());
                    match det {
                        Some(d) => {
                            theme::status(ui, d.kind(), &d.status.short());
                        }
                        None => {
                            ui.label(RichText::new("-").color(p.text_dim));
                        }
                    }
                    ui.label(row.capabilities.supports().join(", "));
                    ui.label(RichText::new(row.notes).small());
                    ui.end_row();
                }
            });
    });
    ui.add_space(8.0);
    if !dets.is_empty() {
        theme::container(ui, "Detected on this machine", |ui| {
            for d in &dets {
                ui.horizontal(|ui| {
                    theme::status(ui, d.kind(), crate::ai::provider_name(d.provider));
                    ui.label(RichText::new(d.evidence.join(" · ")).small());
                });
            }
        });
    }
}
