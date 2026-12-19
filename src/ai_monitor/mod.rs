//! AI Monitor — provider-independent AgentOps observability (Evidence Plane, Phase 1).
//!
//! * `models` — the normalized domain model everything else speaks.
//! * `provider`/`registry`/`providers` — capability-based provider abstraction and the
//!   Codex + OpenCode adapters.
//! * `collector` — one background worker publishing immutable `Arc<AiSnapshot>`s
//!   (same shape as the system `monitor` sampler; no blocking I/O on the GUI thread).
//! * `storage` — bounded local JSONL history (retention, dedup, export, deletion).
//! * `onboarding` — terminal-based installation workflow (explicit user confirmation).
//! * `cli`/`ui` — headless and GUI consumers sharing the same backend.
//!
//! Privacy: local-first, read-only observation; credentials and prompt/tool payload
//! content are never read or persisted. Codex or OpenCode being absent degrades this
//! module only — the rest of SystemMonitor is untouched.
pub mod cli;
pub mod collector;
pub mod executable;
pub mod models;
pub mod onboarding;
pub mod processes;
pub mod provider;
pub mod providers;
pub mod registry;
pub mod storage;
pub mod util;

#[cfg(feature = "gui")]
pub mod ui;
