//! Model Comparison tab: searchable, sortable catalog + rankings + benchmark recording.
use super::AiUi;
use crate::ai::{bench, worker};
use crate::theme::{self};
use eframe::egui::{self, RichText};

const COLS: [&str; 8] = [
    "Model",
    "Provider",
    "Context",
    "Max out",
    "In $/M",
    "Out $/M",
    "Blended $/M",
    "Caps",
];

pub fn tab(ui: &mut egui::Ui, snap: &worker::Snapshot, me: &mut AiUi) {
    let benches = bench::Benchmarks::load();
    let mut models: Vec<crate::ai::ModelInfo> = snap
        .models
        .iter()
        .filter(|m| me.filter_provider.is_none() || m.provider == me.filter_provider.unwrap().id())
        .filter(|m| {
            me.search.is_empty()
                || m.id.to_lowercase().contains(&me.search.to_lowercase())
                || m.name.to_lowercase().contains(&me.search.to_lowercase())
        })
        .cloned()
        .collect();

    theme::container(ui, "Search & sort", |ui| {
        ui.horizontal(|ui| {
            ui.label("Search:");
            ui.add(
                egui::TextEdit::singleline(&mut me.search)
                    .hint_text("model id or name")
                    .desired_width(200.0),
            );
            ui.label("Sort by:");
            egui::ComboBox::from_id_salt("ai-sort")
                .selected_text(sort_name(me.sort_key))
                .show_ui(ui, |ui| {
                    for (i, name) in [
                        "Blended cost (low→high)",
                        "Context (large→small)",
                        "Output price",
                        "Model name",
                    ]
                    .iter()
                    .enumerate()
                    {
                        ui.selectable_value(&mut me.sort_key, i, *name);
                    }
                });
            ui.label(format!("{} models", models.len()));
        });
        ui.label(RichText::new("Prices come live from the provider catalogs (per million tokens); ? = not published. Rankings use the blended cost (3:1 input:output).").small());
    });
    ui.add_space(4.0);

    match me.sort_key {
        1 => models.sort_by_key(|m| std::cmp::Reverse(m.context.unwrap_or(0))),
        2 => models.sort_by(|a, b| {
            a.price_out
                .unwrap_or(f64::INFINITY)
                .partial_cmp(&b.price_out.unwrap_or(f64::INFINITY))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
        3 => models.sort_by(|a, b| a.id.cmp(&b.id)),
        _ => models.sort_by(|a, b| {
            a.blended_cost()
                .unwrap_or(f64::INFINITY)
                .partial_cmp(&b.blended_cost().unwrap_or(f64::INFINITY))
                .unwrap_or(std::cmp::Ordering::Equal)
        }),
    }

    theme::container(ui, "Models", |ui| {
        if models.is_empty() {
            theme::note(
                ui,
                theme::Kind::Inactive,
                "No model catalog cached yet. Model discovery refreshes automatically when accounts are online; force it with `--cli ai models --refresh`.",
            );
            return;
        }
        egui::ScrollArea::vertical()
            .max_height(320.0)
            .show(ui, |ui| {
                egui::Grid::new("ai-compare-grid")
                    .striped(true)
                    .min_col_width(60.0)
                    .show(ui, |ui| {
                        for h in COLS {
                            ui.label(RichText::new(h).strong());
                        }
                        ui.label(RichText::new("Benchmarks").strong());
                        ui.end_row();
                        for m in models.iter().take(300) {
                            let btxt = bench::KNOWN_BENCHMARKS
                                .iter()
                                .filter_map(|b| {
                                    benches
                                        .score_of(&m.id, b)
                                        .map(|e| format!("{} {:.1}", short_bench(b), e.score))
                                })
                                .collect::<Vec<_>>()
                                .join(" · ");
                            ui.label(&m.id).on_hover_text(&m.name);
                            ui.label(&m.provider);
                            ui.label(
                                m.context
                                    .map(crate::ai::cli_num)
                                    .unwrap_or_else(|| "?".into()),
                            );
                            ui.label(
                                m.max_output
                                    .map(crate::ai::cli_num)
                                    .unwrap_or_else(|| "?".into()),
                            );
                            ui.label(
                                m.price_in
                                    .map(|v| format!("{v:.2}"))
                                    .unwrap_or_else(|| "?".into()),
                            );
                            ui.label(
                                m.price_out
                                    .map(|v| format!("{v:.2}"))
                                    .unwrap_or_else(|| "?".into()),
                            );
                            ui.label(
                                m.blended_cost()
                                    .map(|v| format!("{v:.2}"))
                                    .unwrap_or_else(|| "?".into()),
                            );
                            let caps = [
                                m.reasoning.then_some("R"),
                                m.vision.then_some("V"),
                                m.tools.then_some("T"),
                                m.structured_output.then_some("S"),
                                m.streaming.then_some("~"),
                            ]
                            .into_iter()
                            .flatten()
                            .collect::<String>();
                            ui.label(caps);
                            ui.label(RichText::new(btxt).small());
                            ui.end_row();
                        }
                    });
            });
        ui.label(RichText::new("Caps: R = reasoning, V = vision, T = tool calling, S = structured output, ~ = streaming (provider-declared).").small());
    });
    ui.add_space(4.0);

    // rankings
    theme::container(ui, "Rankings", |ui| {
        let priced: Vec<&crate::ai::ModelInfo> = models
            .iter()
            .filter(|m| m.blended_cost().is_some())
            .collect();
        if let Some(m) = priced.iter().min_by(|a, b| {
            a.blended_cost()
                .unwrap_or(0.0)
                .partial_cmp(&b.blended_cost().unwrap_or(0.0))
                .unwrap()
        }) {
            theme::kv(
                ui,
                "Lowest blended cost",
                format!("{} ({:.2} $/M)", m.id, m.blended_cost().unwrap_or(0.0)),
            );
        }
        if let Some(m) = models
            .iter()
            .filter(|m| m.context.is_some())
            .max_by_key(|m| m.context.unwrap_or(0))
        {
            theme::kv(
                ui,
                "Largest context",
                format!("{} ({})", m.id, crate::ai::cli_num(m.context.unwrap_or(0))),
            );
        }
        let free: Vec<&str> = models
            .iter()
            .filter(|m| m.price_in == Some(0.0) && m.price_out == Some(0.0))
            .map(|m| m.id.as_str())
            .take(4)
            .collect();
        if !free.is_empty() {
            theme::kv(ui, "Free (catalog 0 $/M)", free.join(", "));
        }
        for b in benches.names() {
            if let Some(e) = benches.ranking(&b).first() {
                theme::kv(
                    ui,
                    &format!("Best {b} (recorded)"),
                    format!(
                        "{} = {:.1} — source: {}, {}",
                        e.model, e.score, e.source, e.date
                    ),
                );
            }
        }
    });
    ui.add_space(4.0);

    bench_recorder(ui, me);
}

/// Form to record one benchmark entry (user-supplied with source+date; never bundled).
fn bench_recorder(ui: &mut egui::Ui, me: &mut AiUi) {
    theme::container(ui, "Record a benchmark result", |ui| {
        ui.label(RichText::new("Benchmarks are user-recorded with source and date (nothing is bundled or invented). The date must be YYYY-MM-DD.").small());
        let d = &mut me.benchmark_draft;
        let mut record = false;
        ui.horizontal(|ui| {
            ui.label("Model id:");
            ui.add(egui::TextEdit::singleline(&mut d.model).desired_width(190.0));
            ui.label("Benchmark:");
            egui::ComboBox::from_id_salt("ai-bench-name")
                .selected_text(bench_name(d))
                .show_ui(ui, |ui| {
                    for (i, b) in bench::KNOWN_BENCHMARKS.iter().enumerate() {
                        ui.selectable_value(&mut d.benchmark, i, *b);
                    }
                    ui.selectable_value(&mut d.benchmark, bench::KNOWN_BENCHMARKS.len(), "Other…");
                });
            if d.benchmark >= bench::KNOWN_BENCHMARKS.len() {
                ui.add(
                    egui::TextEdit::singleline(&mut d.custom)
                        .hint_text("name")
                        .desired_width(90.0),
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label("Score:");
            ui.add(egui::TextEdit::singleline(&mut d.score).desired_width(70.0));
            ui.label("Source (URL/leaderboard):");
            ui.add(egui::TextEdit::singleline(&mut d.source).desired_width(180.0));
            ui.label("Date:");
            ui.add(
                egui::TextEdit::singleline(&mut d.date)
                    .hint_text("YYYY-MM-DD")
                    .desired_width(90.0),
            );
        });
        ui.horizontal(|ui| {
            ui.label("Version / conditions (optional):");
            ui.add(
                egui::TextEdit::singleline(&mut d.version)
                    .hint_text("model version")
                    .desired_width(120.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut d.conditions)
                    .hint_text("harness / scaffold")
                    .desired_width(160.0),
            );
            record = theme::primary_button(ui, "Record").clicked();
        });
        if record {
            record_benchmark(me);
        }
    });
}

fn sort_name(k: usize) -> &'static str {
    match k {
        1 => "Context (large→small)",
        2 => "Output price",
        3 => "Model name",
        _ => "Blended cost (low→high)",
    }
}

fn bench_name(d: &super::BenchDraft) -> String {
    if d.benchmark < bench::KNOWN_BENCHMARKS.len() {
        bench::KNOWN_BENCHMARKS[d.benchmark].to_string()
    } else if d.custom.is_empty() {
        "Other…".into()
    } else {
        d.custom.clone()
    }
}

fn short_bench(b: &str) -> String {
    b.split_whitespace()
        .map(|w| w.chars().next().unwrap_or('?').to_string())
        .collect()
}

fn record_benchmark(me: &mut AiUi) {
    let d = &me.benchmark_draft;
    let score = match d.score.trim().parse::<f64>() {
        Ok(s) if s.is_finite() => s,
        _ => {
            me.save_msg = Some((false, "Score must be a number".into()));
            return;
        }
    };
    if crate::ai::timeutil::parse_day(&d.date).is_none()
        || d.source.trim().is_empty()
        || d.model.trim().is_empty()
    {
        me.save_msg = Some((
            false,
            "Model, source and a YYYY-MM-DD date are required".into(),
        ));
        return;
    }
    let benchmark = bench_name(d);
    let mut b = bench::Benchmarks::load();
    b.entries.push(bench::Entry {
        model: d.model.trim().to_string(),
        benchmark,
        score,
        source: d.source.trim().to_string(),
        date: d.date.trim().to_string(),
        version: d.version.trim().to_string(),
        conditions: d.conditions.trim().to_string(),
    });
    me.save_msg = Some(match b.save() {
        Ok(()) => (
            true,
            "Benchmark result recorded with its source and date".into(),
        ),
        Err(e) => (false, e),
    });
    me.benchmark_draft = Default::default();
}
