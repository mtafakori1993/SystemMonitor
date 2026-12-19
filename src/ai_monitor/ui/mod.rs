//! AI Monitor GUI (behind the `gui` feature). Ten capability-driven views sharing
//! one provider selector; views render only what the selected providers actually
//! support — unsupported capabilities are stated, never faked.
mod agents;
mod audit;
mod economics;
mod observability;
mod overview;
mod reliability;
mod resources;
mod security;
mod sessions;
mod usage;

use super::collector::AiWorker;
use super::models::*;
use crate::linux::Kind;
use crate::settings::AiSettings;
use crate::theme::{self, pal};
use eframe::egui::{self, RichText, Ui};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Overview,
    Agents,
    Sessions,
    Observability,
    Resources,
    Usage,
    Reliability,
    Security,
    Economics,
    Audit,
}

const TABS: [(Tab, &str); 10] = [
    (Tab::Overview, "Overview"),
    (Tab::Agents, "Agents"),
    (Tab::Sessions, "Sessions"),
    (Tab::Observability, "Observability"),
    (Tab::Resources, "Resources"),
    (Tab::Usage, "Usage & Quota"),
    (Tab::Reliability, "Reliability"),
    (Tab::Security, "Security"),
    (Tab::Economics, "Economics"),
    (Tab::Audit, "Audit & Evidence"),
];

/// GUI-side state for the AI Monitor page.
#[derive(Default)]
pub struct AiUi {
    pub tab: Tab,
    pub provider: Option<ProviderId>,
    pub search: String,
    pub kind_filter: Option<EventKind>,
    pub selected_session: Option<String>,
    /// (provider, method index) awaiting user confirmation.
    pub confirm_install: Option<(ProviderId, usize)>,
    /// Last action result shown as a toast on the Agents view.
    pub last_error: Option<(bool, String)>,
    pub manual_executable: Option<ProviderId>,
    /// Notification bookkeeping (dedup + rate limit).
    seen_failures: HashSet<String>,
    last_rl_bucket: Option<(ProviderId, u64)>,
    last_notice_at: Option<std::time::Instant>,
}

impl AiUi {
    /// Deduplicated, rate-limited notifications from supported signals only.
    pub fn poll_notifications(
        &mut self,
        snap: &AiSnapshot,
        ai: &AiSettings,
        notices: &mut crate::app::Notices,
    ) {
        let now = std::time::Instant::now();
        if self
            .last_notice_at
            .map(|t| now.duration_since(t) < std::time::Duration::from_secs(45))
            .unwrap_or(false)
        {
            return; // global rate limit
        }
        if ai.notify_failures {
            let fresh: Vec<&FailureRecord> = snap
                .failures
                .iter()
                .filter(|f| !f.suspected && !self.seen_failures.contains(&f.id))
                .take(3)
                .collect();
            if let Some(f) = fresh.into_iter().next() {
                self.seen_failures.insert(f.id.clone());
                let sev = match f.class {
                    FailureClass::Infrastructure => Kind::Warning,
                    _ => Kind::Error,
                };
                notices.push(sev, format!("AI {}: {}", f.provider.as_str(), f.detail));
                self.last_notice_at = Some(now);
                return; // one toast per poll window
            }
        }
        if self.seen_failures.len() > 2000 {
            self.seen_failures.clear();
        }
        if ai.notify_rate_limit {
            for rl in &snap.rate_limits {
                let Some(pct) = rl.used_percent else { continue };
                let bucket = (pct as u64) / 10; // warn at 80%, 90%, 100% …
                if pct >= 80.0 && self.last_rl_bucket != Some((rl.provider, bucket)) {
                    self.last_rl_bucket = Some((rl.provider, bucket));
                    notices.push(
                        Kind::Warning,
                        format!(
                            "AI {}: usage allowance at {pct:.0}% (provider-reported)",
                            rl.provider.as_str()
                        ),
                    );
                    self.last_notice_at = Some(now);
                    return;
                }
            }
        }
    }
}

/// The AI Monitor page. `worker` may be None when the feature is disabled in settings.
pub fn page(
    ui: &mut Ui,
    st: &mut AiUi,
    snap: &AiSnapshot,
    worker: Option<&AiWorker>,
    settings: &mut crate::settings::Settings,
) {
    let ai = &mut settings.ai;
    let p = pal(ui);
    theme::page_title(
        ui,
        "AI Monitor",
        "AgentOps observability: what your AI agents do, what they use, and what evidence exists",
    );
    if !ai.enabled {
        theme::note(
            ui,
            Kind::Inactive,
            "AI Monitor is disabled in Settings → AI Monitor. The rest of SystemMonitor is unaffected.",
        );
        return;
    }
    // provider selector + refresh
    ui.horizontal(|ui| {
        ui.label("Providers:");
        if ui.selectable_label(st.provider.is_none(), "All").clicked() {
            st.provider = None;
        }
        for pv in &snap.providers {
            let color = avail_color(&p, &pv.availability);
            ui.visuals_mut().widgets.inactive.fg_stroke = egui::Stroke::new(1.2, color);
            if ui
                .selectable_label(st.provider == Some(pv.id), pv.id.as_str())
                .clicked()
            {
                st.provider = Some(pv.id);
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(w) = worker
                && ui.button("Refresh detection").clicked()
            {
                w.request_refresh();
            }
            let collected = snap
                .providers
                .iter()
                .filter(|pv| st.provider.map(|s| pv.id == s).unwrap_or(true))
                .filter_map(|pv| pv.last_collection_secs)
                .max();
            if let Some(last) = collected {
                ui.label(
                    RichText::new(format!("collected {}", crate::linux::fmt_ts(last)))
                        .small()
                        .color(p.text_dim),
                );
            }
        });
    });
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        for (t, label) in TABS {
            if ui.selectable_label(st.tab == t, label).clicked() {
                st.tab = t;
            }
        }
    });
    ui.add_space(6.0);
    let scroll = |ui: &mut Ui, f: &mut dyn FnMut(&mut Ui)| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                f(ui);
                ui.add_space(24.0);
            });
    };
    match st.tab {
        Tab::Overview => scroll(ui, &mut |ui| overview::view(ui, st, snap, worker, settings)),
        Tab::Agents => scroll(ui, &mut |ui| agents::view(ui, st, snap, worker, settings)),
        Tab::Sessions => scroll(ui, &mut |ui| sessions::view(ui, st, snap)),
        Tab::Observability => scroll(ui, &mut |ui| observability::view(ui, st, snap)),
        Tab::Resources => scroll(ui, &mut |ui| resources::view(ui, st, snap)),
        Tab::Usage => scroll(ui, &mut |ui| usage::view(ui, st, snap)),
        Tab::Reliability => scroll(ui, &mut |ui| reliability::view(ui, st, snap)),
        Tab::Security => scroll(ui, &mut |ui| security::view(ui, st, snap)),
        Tab::Economics => scroll(ui, &mut |ui| economics::view(ui, st, snap)),
        Tab::Audit => scroll(ui, &mut |ui| audit::view(ui, st, snap)),
    }
}

fn avail_color(p: &theme::Palette, a: &Availability) -> eframe::egui::Color32 {
    match a {
        Availability::Running | Availability::Available => p.success,
        Availability::InstalledNotInPath | Availability::NotAuthenticated => p.warning,
        Availability::DetectionInProgress => p.accent,
        Availability::PermissionDenied(_) => p.warning,
        Availability::ExecutionFailed(_) => p.danger,
        Availability::Misconfigured(_)
        | Availability::UnsupportedVersion(_)
        | Availability::DetectionFailed(_) => p.danger,
        Availability::NotInstalled => p.text_dim,
    }
}

/// Availability badge (dot + label).
pub fn avail_badge(ui: &mut Ui, a: &Availability) {
    let p = pal(ui);
    ui.horizontal(|ui| {
        theme::dot(ui, avail_color(&p, a));
        ui.label(avail_text(a));
    });
}

fn avail_text(a: &Availability) -> String {
    match a {
        Availability::Misconfigured(m) => format!("misconfigured: {m}"),
        Availability::UnsupportedVersion(v) => format!("unsupported version {v}"),
        Availability::DetectionFailed(m) => format!("detection failed: {m}"),
        Availability::PermissionDenied(m) => format!("permission denied: {m}"),
        Availability::ExecutionFailed(m) => format!("execution failed: {m}"),
        other => other.label().to_string(),
    }
}

pub fn provider_actions(
    ui: &mut Ui,
    st: &mut AiUi,
    pv: &ProviderStatus,
    worker: Option<&AiWorker>,
    settings: &mut crate::settings::Settings,
) {
    let configured = match pv.id {
        ProviderId::Codex => settings.ai.codex_executable.clone(),
        ProviderId::OpenCode => settings.ai.opencode_executable.clone(),
    };
    let name = pv.id.as_str();
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("Detect Agent").clicked()
            || ui.small_button("Refresh Detection").clicked()
        {
            let result = crate::ai_monitor::executable::first(name, configured.as_deref());
            st.last_error = match result {
                Some(c) => {
                    set_executable(settings, pv.id, c.path.display().to_string());
                    Some((
                        true,
                        format!("Detected {} at {}", pv.name, c.path.display()),
                    ))
                }
                None => Some((
                    false,
                    format!("Could not find an executable for {}", pv.name),
                )),
            };
            if let Some(w) = worker {
                w.request_refresh();
            }
        }
        let parent = pv
            .exe
            .as_deref()
            .map(PathBuf::from)
            .and_then(|p| p.parent().map(PathBuf::from));
        let enabled =
            parent.is_some() && matches!(pv.availability, Availability::InstalledNotInPath);
        if ui
            .add_enabled(enabled, egui::Button::new("Add to PATH"))
            .clicked()
        {
            if let Some(dir) = parent {
                st.last_error = Some(
                    match crate::ai_monitor::executable::add_to_user_path(&dir) {
                        Ok(file) => (
                            true,
                            format!("Added {} to PATH in {}", dir.display(), file.display()),
                        ),
                        Err(e) => (false, format!("PATH repair failed: {e}")),
                    },
                );
                if let Some(w) = worker {
                    w.request_refresh();
                }
            }
        }
        if ui.small_button("Fix Detection").clicked() {
            st.last_error = match crate::ai_monitor::executable::first(name, configured.as_deref())
            {
                Some(c) => {
                    set_executable(settings, pv.id, c.path.display().to_string());
                    Some((
                        true,
                        format!("Detection repaired using {}", c.path.display()),
                    ))
                }
                None => Some((false, "No executable candidate was found".into())),
            };
            if let Some(w) = worker {
                w.request_refresh();
            }
        }
        if ui.small_button("Browse Executable").clicked() {
            st.manual_executable = Some(pv.id);
        }
        if ui.small_button("Verify Installation").clicked() {
            let path = pv
                .exe
                .as_deref()
                .map(Path::new)
                .or_else(|| configured.as_deref().map(Path::new));
            st.last_error = Some(match path {
                Some(path) => crate::ai_monitor::executable::verify(path)
                    .map(|v| (true, format!("Verified {}: {}", pv.name, v)))
                    .unwrap_or_else(|e| (false, e)),
                None => (false, "No executable has been selected".into()),
            });
        }
    });
    if st.manual_executable == Some(pv.id) {
        let mut value = configured.unwrap_or_default();
        ui.horizontal(|ui| {
            ui.label("Executable path:");
            ui.text_edit_singleline(&mut value);
            if ui.button("Use path").clicked() && !value.is_empty() {
                set_executable(settings, pv.id, value.clone());
                if let Some(w) = worker {
                    w.request_refresh();
                }
                st.manual_executable = None;
            }
            if ui.button("Cancel").clicked() {
                st.manual_executable = None;
            }
        });
    }
}

fn set_executable(settings: &mut crate::settings::Settings, id: ProviderId, value: String) {
    match id {
        ProviderId::Codex => settings.ai.codex_executable = Some(value),
        ProviderId::OpenCode => settings.ai.opencode_executable = Some(value),
    }
    settings.save();
}

pub fn tokens(v: Option<u64>) -> String {
    match v {
        None => "unknown".into(),
        Some(0) => "0".into(),
        Some(n) if n >= 1_000_000 => format!("{:.2}M", n as f64 / 1_000_000.0),
        Some(n) if n >= 1_000 => format!("{:.1}k", n as f64 / 1_000.0),
        Some(n) => n.to_string(),
    }
}

pub fn session_state_text(s: &AgentSession) -> String {
    match s.state {
        SessionState::Running => "running".into(),
        SessionState::Completed => "completed".into(),
        SessionState::Interrupted => "interrupted".into(),
        SessionState::InferredActive => "active (inferred)".into(),
        SessionState::InferredIdle => "idle (inferred)".into(),
        SessionState::Archived => "archived".into(),
        SessionState::Unknown => "unknown".into(),
    }
}

pub fn session_state_color(p: &theme::Palette, s: &AgentSession) -> eframe::egui::Color32 {
    match s.state {
        SessionState::Running | SessionState::Completed => p.success,
        SessionState::Interrupted => p.warning,
        SessionState::InferredActive => p.accent,
        _ => p.text_dim,
    }
}

/// Settings page section (also compiled for headless use via the settings page gate).
pub fn settings_section(
    ui: &mut Ui,
    s: &mut crate::settings::Settings,
    changed: &mut bool,
    msg: &mut Option<(bool, String)>,
) {
    let p = pal(ui);
    theme::container(ui, "AI Monitor", |ui| {
        ui.label("Passive, local-only observability for AI coding agents (Codex, OpenCode). Never sends data anywhere; never reads credentials; never changes agent behavior or permissions.");
        let ai = &mut s.ai;
        ui.horizontal(|ui| {
            *changed |= ui.checkbox(&mut ai.enabled, "Enable AI Monitor").changed();
        });
        ui.add_enabled_ui(ai.enabled, |ui| {
            ui.horizontal(|ui| {
                *changed |= ui.checkbox(&mut ai.codex, "Codex").changed();
                *changed |= ui.checkbox(&mut ai.opencode, "OpenCode").changed();
            });
            ui.horizontal(|ui| {
                ui.label("Collection interval");
                *changed |= ui.add(egui::Slider::new(&mut ai.interval_secs, 5..=600).suffix(" s")).changed();
            });
            ui.horizontal(|ui| {
                ui.label("History retention");
                *changed |= ui.add(egui::Slider::new(&mut ai.retention_days, 1..=365).suffix(" days")).changed();
            });
            ui.horizontal(|ui| {
                ui.label("Storage budget");
                *changed |= ui.add(egui::Slider::new(&mut ai.max_storage_mb, 1..=512).suffix(" MiB")).changed();
            });
            ui.horizontal(|ui| {
                *changed |= ui.checkbox(&mut ai.notify_failures, "Notify on failures").changed();
                *changed |= ui.checkbox(&mut ai.notify_rate_limit, "Notify on rate-limit usage").changed();
            });
            *changed |= ui.checkbox(&mut ai.verbose_diagnostics, "Verbose collection diagnostics").changed();
            let dir = crate::linux::app_dir().join("ai_monitor");
            let store = super::storage::Store::new(dir.clone());
            let stats = store.stats(ai.retention_days, ai.max_storage_mb as u64 * 1024 * 1024);
            theme::kv(ui, "Local history", format!("{} in {} (0600, private)", crate::linux::human_bytes(stats.total_bytes), stats.dir));
            ui.label(RichText::new("Evidence stored: events, sessions, usage samples, resource samples, failures. Prompt text, command output and tool payloads are never stored.").small().color(p.text_dim));
            ui.horizontal(|ui| {
                if ui.button("Export history (JSON)").clicked() {
                    let out = dir.join(format!("export-{}.json", crate::linux::now_secs()));
                    *msg = Some(match store.export_all(&out, crate::linux::now_secs()) {
                        Ok(path) => (true, format!("History exported to {path}")),
                        Err(e) => (false, format!("Export failed: {e}")),
                    });
                }
                if theme::danger_button(ui, "Delete all history").clicked() {
                    *msg = Some(match store.delete_all() {
                        Ok(n) => (true, format!("Deleted {n} history file(s)")),
                        Err(e) => (false, format!("Deletion failed: {e}")),
                    });
                }
            });
            ui.label("Headless equivalent: SystemMonitor --cli ai export / SystemMonitor --cli ai delete-history");
        });
    });
}
