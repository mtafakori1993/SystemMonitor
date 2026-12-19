# SystemMonitor v1.0.4

## Highlights

- Added **AI Monitor**, a local-first AgentOps monitoring capability integrated with the existing GUI and headless CLI.
- Added provider-independent normalized monitoring models and provider registry.
- Added OpenAI Codex monitoring with installation/version/authentication discovery, sessions, events, tools, traces, usage, rate limits, failures, processes, and diagnostics.
- Added OpenCode monitoring with version-adaptive session discovery, usage, model/upstream-provider metadata, events, failures, processes, and diagnostics.
- Added provider-aware onboarding with explicit terminal installation confirmation, authentication guidance, prerequisite checks, and post-install verification.
- Added bounded, schema-versioned, privacy-preserving JSONL history with retention, deduplication, export, and explicit deletion.
- Added AI Monitor GUI views for overview, agents, sessions, observability, resources, usage, reliability, security, economics, and audit evidence.
- Added headless commands under `SystemMonitor --cli ai`, including provider filtering and JSON output.

## Privacy and safety

- Monitoring is read-only and local-first.
- Authentication tokens, API keys, credentials, prompts, source code, command output, and tool payloads are not collected or persisted by default.
- Provider failures are isolated from the rest of SystemMonitor.
- Unsupported or unavailable metrics are reported explicitly rather than fabricated.
- Installation remains user-initiated and requires explicit confirmation in a visible terminal.

## Validation

- `cargo fmt --check`
- `cargo check --all-targets`
- `cargo test` — 110 tests passed; one existing live DNS test remains intentionally ignored.
- Headless provider discovery and status commands verified for Codex and OpenCode.

## Known limitations

- This release candidate is built from the current working tree and has not been published to a remote release service.
- OpenCode account-level rate limits are unavailable through the verified local interfaces and are reported as unsupported.
- Codex monetary API cost is not estimated without a verified pricing source.
- GUI and core static/musl artifacts depend on the local toolchain and container availability.