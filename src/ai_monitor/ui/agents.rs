//! Agents: detected providers, installation onboarding (Sections 22/23.4),
//! capabilities, health and diagnostics.
use super::*;
use crate::ai_monitor::onboarding;
use crate::linux::Kind;

pub fn view(
    ui: &mut Ui,
    st: &mut AiUi,
    snap: &AiSnapshot,
    worker: Option<&AiWorker>,
    settings: &mut crate::settings::Settings,
) {
    for pv in &snap.providers {
        if st.provider.map(|s| pv.id != s).unwrap_or(false) {
            continue;
        }
        theme::container_with(
            ui,
            pv.name,
            |ui| {
                avail_badge(ui, &pv.availability);
            },
            |ui| {
                ui.label(pv.description);
                ui.add_space(4.0);
                theme::kv(
                    ui,
                    "Executable",
                    pv.exe.clone().unwrap_or_else(|| "not found".into()),
                );
                theme::kv(
                    ui,
                    "Version",
                    pv.version.clone().unwrap_or_else(|| "unknown".into()),
                );
                theme::kv(
                    ui,
                    "Authentication",
                    pv.auth.clone().unwrap_or_else(|| "unknown".into()),
                );
                theme::kv(
                    ui,
                    "Last collection",
                    pv.last_collection_secs
                        .map(crate::linux::fmt_ts)
                        .unwrap_or_else(|| "never".into()),
                );
                if let Some(e) = &pv.last_error {
                    theme::kv(ui, "Last error", e.clone());
                }
                for d in &pv.diagnostics {
                    theme::status(
                        ui,
                        if d.ok { Kind::Success } else { Kind::Warning },
                        &format!("[{}] {}", d.source, d.message),
                    );
                }
                ui.add_space(6.0);
                ui.label(RichText::new("Capabilities").strong());
                ui.horizontal_wrapped(|ui| {
                    cap_row(ui, "sessions", pv.capabilities.sessions);
                    cap_row(ui, "events", pv.capabilities.events);
                    cap_row(ui, "token usage", pv.capabilities.token_usage);
                    cap_row(ui, "rate limits", pv.capabilities.rate_limits);
                    cap_row(ui, "context window", pv.capabilities.context_window);
                    cap_row(ui, "tool calls", pv.capabilities.tool_calls);
                    cap_row(ui, "traces", pv.capabilities.traces);
                    cap_row(ui, "costs", pv.capabilities.costs);
                    cap_row(ui, "security config", pv.capabilities.security_config);
                    cap_row(ui, "history", pv.capabilities.historical);
                });
                ui.add_space(6.0);
                if !pv.availability.usable() {
                    onboarding_panel(ui, st, pv, worker);
                }
            },
        );
        provider_actions(ui, st, pv, worker, settings);
        ui.add_space(8.0);
    }
    confirm_modal(ui, st, snap);
    if let Some((ok, msg)) = st.last_error.clone() {
        theme::note(ui, if ok { Kind::Success } else { Kind::Error }, &msg);
    }
}

fn cap_row(ui: &mut Ui, name: &str, s: Support) {
    let p = pal(ui);
    let color = match s {
        Support::Available => p.success,
        Support::Unavailable => p.warning,
        Support::Unsupported => p.text_dim,
    };
    ui.horizontal(|ui| {
        theme::dot(ui, color);
        ui.label(RichText::new(name).small());
        ui.label(
            RichText::new(match s {
                Support::Available => "supported",
                Support::Unavailable => "unavailable now",
                Support::Unsupported => "unsupported",
            })
            .small()
            .color(color),
        );
    });
}

/// Install confirmation modal — explicit user consent is mandatory (Section 22.6).
fn confirm_modal(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let Some((pid, method_idx)) = st.confirm_install else {
        return;
    };
    let Some(pv) = snap.providers.iter().find(|p| p.id == pid) else {
        st.confirm_install = None;
        return;
    };
    let prov = crate::ai_monitor::registry::defaults()
        .into_iter()
        .find(|p| p.id() == pid);
    let Some(prov) = prov else {
        st.confirm_install = None;
        return;
    };
    let ob = prov.onboarding();
    let Some(method) = ob.install_methods.get(method_idx) else {
        st.confirm_install = None;
        return;
    };
    let open = egui::Modal::new(egui::Id::new("ai_install_confirm")).show(ui.ctx(), |ui| {
        ui.set_width(480.0);
        ui.heading(format!("Install {}?", pv.name));
        ui.add_space(6.0);
        ui.label("SystemMonitor will open a terminal window. The command below is shown first and you confirm it inside that terminal. Nothing installs automatically, no privileges are escalated, and SystemMonitor never downloads or runs install scripts itself.");
        ui.add_space(6.0);
        egui::Frame::new().fill(pal(ui).container_alt).corner_radius(4).inner_margin(egui::Margin::same(8)).show(ui, |ui| {
            ui.label(RichText::new(&method.command).monospace());
        });
        if !method.notes.is_empty() {
            ui.label(RichText::new(method.notes).small().color(pal(ui).text_dim));
        }
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            if theme::primary_button(ui, "Open terminal").clicked() {
                let script = onboarding::install_script(method.label, &method.command, &format!("{} --version", pid.as_str()));
                let result = match onboarding::detect() {
                    Some(term) => onboarding::launch_script(&term, &script),
                    None => Err("no compatible terminal emulator found — copy the command above and run it manually".into()),
                };
                st.last_error = Some(match &result {
                    Ok(()) => (true, format!("Terminal opened for {} installation. Confirm the command inside the terminal, then use Refresh detection.", pv.name)),
                    Err(e) => (false, e.clone()),
                });
                st.confirm_install = None;
            }
            if ui.button("Copy command").clicked() {
                ui.ctx().copy_text(method.command.clone());
                st.last_error = Some((true, format!("Copied: {}", method.command)));
            }
            if ui.button("Cancel").clicked() {
                st.confirm_install = None;
            }
        });
    });
    if open.should_close() {
        st.confirm_install = None;
    }
}

/// Missing-provider onboarding panel: status-aware guidance + actions.
fn onboarding_panel(ui: &mut Ui, st: &mut AiUi, pv: &ProviderStatus, worker: Option<&AiWorker>) {
    let p = pal(ui);
    let prov = crate::ai_monitor::registry::defaults()
        .into_iter()
        .find(|q| q.id() == pv.id);
    let Some(prov) = prov else { return };
    let ob = prov.onboarding();
    // The "not installed" message is only true for NotInstalled; every other
    // non-usable state must say what actually happened (Section 22.1).
    match &pv.availability {
        Availability::NotInstalled => theme::note(ui, Kind::Warning, &ob.missing_message),
        Availability::DetectionInProgress => {
            theme::note(ui, Kind::Info, "Detection in progress…");
        }
        Availability::InstalledNotInPath => theme::note(
            ui,
            Kind::Warning,
            "The executable was found outside PATH. Use “Add to PATH” above or select it manually with “Browse Executable”.",
        ),
        Availability::PermissionDenied(m) => theme::note(
            ui,
            Kind::Warning,
            &format!(
                "Permission denied while running the executable: {m}. Check the file permissions."
            ),
        ),
        Availability::ExecutionFailed(m) => theme::note(
            ui,
            Kind::Error,
            &format!("The executable failed to run: {m}"),
        ),
        Availability::Misconfigured(m) => theme::note(
            ui,
            Kind::Warning,
            &format!("Installed but misconfigured: {m}. Configuration files are listed below."),
        ),
        Availability::UnsupportedVersion(v) => theme::note(
            ui,
            Kind::Warning,
            &format!("Installed, but version {v} is not supported. Update the provider."),
        ),
        Availability::DetectionFailed(m) => theme::note(
            ui,
            Kind::Error,
            &format!("Detection failed: {m}. Use “Detect Agent” or “Fix Detection”."),
        ),
        Availability::NotAuthenticated => theme::note(
            ui,
            Kind::Warning,
            "Installed, but authentication is required. Use the official authentication flow below.",
        ),
        Availability::Available | Availability::Running => {}
    }
    ui.add_space(4.0);
    ui.label(RichText::new("Prerequisites:").strong());
    let mut listed = std::collections::BTreeSet::new();
    for m in &ob.install_methods {
        for r in m.requires {
            if listed.insert(*r) {
                let found = crate::linux::which(r).is_some();
                ui.horizontal(|ui| {
                    theme::dot(ui, if found { p.success } else { p.danger });
                    ui.label(format!("{r} — {}", if found { "found" } else { "missing" }));
                });
            }
        }
    }
    ui.add_space(4.0);
    ui.label(RichText::new("Official installation methods:").strong());
    for (i, m) in ob.install_methods.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.label(RichText::new(&m.command).monospace());
            if ui
                .small_button(format!("Install via Terminal ({})", m.label))
                .clicked()
            {
                st.confirm_install = Some((pv.id, i));
            }
            if ui.small_button("Copy").clicked() {
                ui.ctx().copy_text(m.command.clone());
                st.last_error = Some((true, format!("Copied: {}", m.command)));
            }
        });
        if !m.notes.is_empty() {
            ui.label(RichText::new(m.notes).small().color(p.text_dim));
        }
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        if let Some(w) = worker
            && ui.button("Refresh detection").clicked()
        {
            w.request_refresh();
        }
        if ui.button("View documentation").clicked()
            && let Err(e) = onboarding::open_docs(pv.docs_url)
        {
            st.last_error = Some((
                false,
                format!(
                    "Could not open a browser ({e}); documentation: {}",
                    pv.docs_url
                ),
            ));
        }
    });
    if pv.availability == Availability::NotAuthenticated {
        ui.add_space(4.0);
        ui.label(RichText::new("Authentication:").strong());
        if let Some(auth) = &ob.auth_command {
            ui.horizontal(|ui| {
                ui.label(RichText::new(auth).monospace());
                if ui.small_button("Authenticate via Terminal").clicked() {
                    let script = onboarding::auth_script(auth);
                    let result = match onboarding::detect() {
                        Some(term) => onboarding::launch_script(&term, &script),
                        None => Err("no terminal available; run the command manually".into()),
                    };
                    st.last_error = Some(match result {
                        Ok(()) => (
                            true,
                            "Terminal opened for authentication (official provider flow).".into(),
                        ),
                        Err(e) => (false, e),
                    });
                }
            });
        }
        ui.label(RichText::new(ob.auth_note).small().color(p.text_dim));
    }
    ui.label(
        RichText::new(format!("Configuration: {}", ob.config_paths.join(", ")))
            .small()
            .color(p.text_dim),
    );
    ui.label(RichText::new("Phase 1 is strictly read-only: SystemMonitor never modifies provider configuration, permissions or sandbox settings.").small().color(p.text_dim));
}
