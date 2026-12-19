//! Security: observable permission/sandbox configuration, approval events and the
//! explicit read-only boundary of Phase 1.
use super::*;

pub fn view(ui: &mut Ui, st: &mut AiUi, snap: &AiSnapshot) {
    let p = pal(ui);
    theme::note(
        ui,
        Kind::Info,
        "Phase 1 is observation-only: SystemMonitor never modifies permissions, never bypasses sandbox restrictions, never approves actions and never terminates agents. It does not read authentication files.",
    );
    ui.add_space(8.0);
    for pv in snap
        .providers
        .iter()
        .filter(|q| st.provider.map(|f| q.id == f).unwrap_or(true))
    {
        theme::container_with(
            ui,
            pv.name,
            |ui| {
                avail_badge(ui, &pv.availability);
            },
            |ui| {
                match pv.capabilities.security_config {
                    Support::Available => {}
                    Support::Unsupported => {
                        ui.label("Security configuration visibility: unsupported by this provider's verified sources.");
                        return;
                    }
                    Support::Unavailable => {
                        ui.label("Security configuration visibility: unavailable now (install/authenticate the provider first).");
                        return;
                    }
                }
                let sec = &pv.security;
                theme::kv(
                    ui,
                    "Approval policy",
                    sec.approval_policy
                        .clone()
                        .unwrap_or_else(|| "not reported".into()),
                );
                theme::kv(
                    ui,
                    "Sandbox",
                    sec.sandbox.clone().unwrap_or_else(|| "not reported".into()),
                );
                theme::kv(
                    ui,
                    "File-system access",
                    sec.fs_access
                        .clone()
                        .unwrap_or_else(|| "not reported".into()),
                );
                theme::kv(
                    ui,
                    "Network access",
                    sec.network_access
                        .clone()
                        .unwrap_or_else(|| "not reported".into()),
                );
                theme::kv(
                    ui,
                    "Default model",
                    sec.default_model
                        .clone()
                        .unwrap_or_else(|| "not reported".into()),
                );
                if !sec.trusted_workspaces.is_empty() {
                    theme::kv(
                        ui,
                        "Trusted workspaces",
                        format!(
                            "{} (workspace boundaries from the provider config)",
                            sec.trusted_workspaces.len()
                        ),
                    );
                    for w in sec.trusted_workspaces.iter().take(8) {
                        ui.label(RichText::new(format!("  {w}")).small().color(p.text_dim));
                    }
                }
                for (k, v) in &sec.raw {
                    theme::kv(ui, k.as_str(), v.clone());
                }
                theme::kv(
                    ui,
                    "Config source",
                    sec.config_path.clone().unwrap_or_else(|| "unknown".into()),
                );
                ui.add_space(4.0);
                ui.label(RichText::new("Approval history").strong());
                let mut approvals: Vec<&AgentEvent> = snap
                    .events
                    .iter()
                    .filter(|e| {
                        e.provider == pv.id
                            && matches!(
                                e.kind,
                                EventKind::ApprovalRequested | EventKind::ApprovalDecided
                            )
                    })
                    .collect();
                if approvals.len() > 20 {
                    approvals = approvals.split_off(approvals.len() - 20);
                }
                if approvals.is_empty() {
                    ui.label("No approval events observed (Codex approval events appear in rollout records when a policy requests them; OpenCode permission requests are not exposed locally in this version).");
                }
                for e in approvals {
                    ui.label(
                        RichText::new(format!(
                            "{} · {}",
                            e.ts_secs.map(crate::linux::fmt_ts).unwrap_or_default(),
                            e.summary
                        ))
                        .small(),
                    );
                }
                ui.label(RichText::new("Only information supported by reliable provider sources is shown; missing fields are reported as such, never guessed.").small().color(p.text_dim));
            },
        );
        ui.add_space(8.0);
    }
}
