# SystemMonitor v1.0.5

## Highlights

Enhanced the AI Monitor module with built-in executable detection and PATH repair
controls for OpenAI Codex and OpenCode:

- **Provider action buttons** on the Overview and Agents views: Detect Agent,
  Add to PATH, Fix Detection, Browse Executable (manual path selection),
  Verify Installation (`--version` probe) and Refresh Detection. Buttons are
  enabled only when meaningful for the provider's current state.
- **Intelligent executable discovery**: searches PATH plus common install
  locations (`~/.opencode/bin`, `~/.local/bin`, `~/.npm-global/bin`,
  `~/.cargo/bin`, `~/.nvm/versions/node/*/bin`, `/usr/local/bin`, `/usr/bin`,
  `/opt/bin`), resolves symbolic links to canonical paths and validates
  execute permissions. Providers are always executed by absolute path.
- **Automatic PATH repair**: detects the user's shell (bash/zsh/fish), appends
  a de-duplicated PATH entry to the correct rc file atomically (0600),
  user-level only — no privilege escalation. The resolved executable path is
  persisted in application settings and used immediately; no restart needed.
- **Corrected provider status logic**: new explicit states for detection in
  progress, permission denied and execution failed. A failed `--version` probe
  is classified (permission vs execution failure) instead of silently
  degrading; "Not installed" is never shown once a valid executable exists.
  Symlink-aware PATH membership fixed a false "installed, not in PATH"
  classification for PATH-installed providers.
- **Provider filtering fixed everywhere**: a shared, tested filter now drives
  Overview consumption/trend, Usage history, Resources history and Economics
  trend, so selecting Codex or OpenCode filters every dashboard metric.

## Validation

- `cargo fmt --check`, `cargo check --all-targets` (GUI) and
  `cargo check --no-default-features --all-targets` (headless) pass.
- `cargo test`: 116 passed, 0 failed (5 pre-existing environment ignores).
- New tests cover executable discovery (configured path, symlink resolution,
  non-executable skip), PATH repair (shell-specific entries, de-duplication),
  permission-error verification, provider filtering and status transitions.
- Verified live: both providers discovered and classified correctly;
  GUI renders the action row with state-appropriate disabled buttons.

## Privacy and safety (unchanged)

- Monitoring remains local-first and read-only; credentials, prompts, source
  code, command output and tool payloads are never collected or persisted.
- PATH repair only ever appends a user-level entry; nothing is installed
  automatically and no privileges are escalated.
