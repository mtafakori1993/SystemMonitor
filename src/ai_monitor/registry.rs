//! Provider registry. Adding a provider = implementing `Provider` and appending one
//! constructor here; nothing else in the core changes.
use crate::ai_monitor::provider::Provider;
use crate::ai_monitor::providers::{codex::CodexProvider, opencode::OpenCodeProvider};

/// The Phase 1 registry in stable order.
pub fn defaults() -> Vec<Box<dyn Provider>> {
    vec![
        Box::new(CodexProvider::new()),
        Box::new(OpenCodeProvider::new()),
    ]
}
