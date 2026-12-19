# AI Monitor

AI Monitor extends SystemMonitor from Linux infrastructure monitoring into **AgentOps**:
operational observability for AI coding agents. It watches what agents do, what they
consume, and what evidence of their behavior exists — locally, passively, and without
ever touching agent behavior or credentials.

The first supported providers are **OpenAI Codex** and **OpenCode**. The architecture is
provider-agnostic: additional agents (Claude Code, Gemini CLI, local LLM agents, …)
integrate by implementing one trait — no core redesign.

## AgentOps direction

Traditional monitoring answers *is the system running?* AI Monitor progressively answers
the AgentOps questions: *what is the agent doing, what did it cost, what did it touch,
what failed, and what evidence exists?* Phase 1 implements the **Evidence Plane**
(events, metrics, traces, failures, audit records) and passive observation of the
**Execution Plane** (providers, agents, sessions, tasks, tool calls, processes). The
**Control Plane** (policies, budgets, approvals, enforcement) is an explicit extension
point and deliberately not implemented.

Key principles, encoded in the model and UI:

* Provider ≠ agent instance ≠ OS process ≠ session ≠ task ≠ tool invocation — separate
  entities with separate identities.
* Confirmed vs inferred states are labelled (`state_confirmed`, `(*)` markers).
* Missing information is *unknown/unavailable/unsupported* — never zero or success.
* A completed session is never silently classified as a successful task. OpenCode's
  provider-reported session `outcome` is surfaced as *evidence*, not as our verdict.
* Heuristic detections (suspected retry loops) are always labelled *suspected*.

## Module layout

```text
src/ai_monitor/
  mod.rs          module root and privacy/architecture notes
  models.rs       normalized domain model (schema_version = 1)
  provider.rs     Provider trait, CollectEnv/Collected, onboarding types
  registry.rs     provider registry (the only place a provider is registered)
  collector.rs    background worker → immutable Arc<AiSnapshot>; per-provider isolation
  processes.rs    shared /proc walk + ppid-tree attribution + CPU%/IO sampling
  storage.rs      bounded JSONL history (retention, dedup, export, delete)
  onboarding.rs   terminal detection + user-confirmed terminal installation
  cli.rs          `SystemMonitor --cli ai …` (headless)
  ui/             GUI page (gui feature): 10 views + Settings section
  providers/
    codex/        Codex adapter (discovery + rollout parser)
    opencode/     OpenCode adapter (version-adaptive: v2 CLI, v1 db CLI)
  util.rs         bounded process execution (process groups + timeouts), TOML/JSONC readers
```

## Provider abstraction

`provider::Provider` exposes identity, `onboarding()` (installation methods,
prerequisites, auth/config guidance), `discover()` (installation state, version,
capabilities, security config) and `collect()` (one bounded pass returning normalized
records). The collector runs each provider inside `catch_unwind`; a panic or failure in
one provider becomes a *collection diagnostic* and a backoff — never a crash, and never
affecting the other provider or the host app. Capability-based discovery means the UI/CLI
render only what a provider actually supports, and mark the rest *unavailable* or
*unsupported*.

## Codex integration (verified sources)

* `~/.codex/sessions/YYYY/MM/DD/rollout-<ts>-<uuid>.jsonl` — structured session records:
  `session_meta` (id, cwd, cli version, source), `turn_context` (model, approval policy,
  sandbox policy, permission profile), `event_msg` (`task_started`, `task_complete`,
  `token_count` with cumulative usage, `model_context_window` and **rate limits**
  (`used_percent`, window, `resets_at`)), `response_item` (`custom_tool_call` /
  `custom_tool_call_output` → tool invocations + durations), `token_usage_record`.
  Ingestion is **incremental** (byte offsets per file, torn trailing lines deferred,
  truncation detected) and bounded by retention (newest-first, ≤300 files).
* `~/.codex/session_index.jsonl` — session display names.
* `~/.codex/config.toml` — default model + trusted-project boundaries (minimal reader;
  no TOML dependency).
* `codex --version`, `codex login status` — version/auth **status text only**.
* `/proc` — live `codex` processes (tui / app-server / daemon roles) + child attribution.
* Turn-level **execution traces** are built from `turn_id` correlation (task span +
  tool spans with durations and failure flags).

Never read: `auth.json`, `history.jsonl` (raw prompts). Never stored: prompt text,
message bodies, command input/output, tool payloads.

## OpenCode integration (verified sources)

OpenCode's local interfaces changed between major versions, so the adapter negotiates:

* **v2.x (verified on 2.6.4)**: `session list --format json` (project-scoped; run with
  HOME for broad coverage), `session export <id>` (metadata section: agent, model +
  upstream provider, tokens, **provider-measured cost**, **provider-reported outcome**,
  times, title, directory; messages: type/finish/agent/model/times — content never read;
  `finish:"error"` becomes a confirmed error failure), and `stats --json --all`
  (account-level measured tokens, tool reliability totals + per-tool breakdown, per-model
  usage across all projects). Exports are incremental (new sessions only), budgeted per
  pass (3), with a 10-minute retry cooldown after failure, and run with a 45 s timeout in
  their own process group so a wedged CLI can never hang the collector.
* **v1.x (verified on 1.19.6)**: read-only SELECTs through OpenCode's own supported CLI
  `opencode db '<sql>' --format json` (session/message/part metadata; tool names and
  statuses from `part` JSON). The SQLite file is never opened directly — embedding SQLite
  would add a C dependency the project deliberately avoids (see ARCHITECTURE.md).
* `opencode --version`, `opencode.json(c)` (model, permission, MCP servers — JSONC
  stripped safely), `/proc` (live processes incl. the v2 background service).
* No local rate-limit source exists → reported as **unsupported**; never estimated from
  token counts.

## GUI

A primary **AI Monitor** navigation item hosts ten views behind one provider selector
(All / codex / opencode) and a *Refresh detection* action:

| View | Contents (Phase 1) |
|---|---|
| Overview | provider cards, consumption now, allowance meter + reset countdown, usage trend, recent failures, recent activity |
| Agents | install state, version, auth, capabilities matrix, diagnostics; **onboarding panel** when missing (Install via Terminal with explicit confirmation modal, Copy command, View Documentation, Authenticate via Terminal) |
| Sessions | search, table, per-session details + execution timeline; confirmed vs inferred states; provider outcome |
| Observability | filtered event stream, tool invocations, execution traces |
| Resources | aggregate CPU/mem/disk, per-provider history charts, process hierarchy (direct vs child) |
| Usage & Quota | token totals + stacked breakdown, rate-limit windows + countdowns, measured history, per-model and per-project splits |
| Reliability | failure categories (infrastructure / agent execution / suspected behavioral), failure list, collection diagnostics |
| Security | sandbox, approval policy, FS/network access, trusted workspaces, approval events; read-only statement |
| Economics | provider-measured cost vs measured consumption; efficiency table; explicit CPST/TCPS "not computable without success evidence" note |
| Audit & Evidence | storage stats, in-memory evidence counts, per-provider provenance, export/deletion |

Settings → **AI Monitor** section: enable/disable master + per provider, collection
interval, retention days, storage budget, notification toggles, verbose diagnostics,
export and *Delete all history*.

Notifications (GUI toasts) are generated only from supported signals — new confirmed
failures and rate-limit usage crossing 80%/90%/100% — and are deduplicated and
rate-limited (one per 45 s window, per failure id, per 10%-step).

## CLI

All commands work headless in every build flavor and share the GUI's collector and
model. `--provider codex|opencode`, `--json`, `--limit`, `--kind` filters.

```bash
SystemMonitor --cli ai                    # status (default)
SystemMonitor --cli ai providers
SystemMonitor --cli ai agents
SystemMonitor --cli ai sessions [--limit N]
SystemMonitor --cli ai usage              # totals, rate limits, model/project breakdowns
SystemMonitor --cli ai resources
SystemMonitor --cli ai events [--kind tool_invocation]
SystemMonitor --cli ai traces
SystemMonitor --cli ai failures
SystemMonitor --cli ai diagnostics
SystemMonitor --cli ai watch              # status every 30 s
SystemMonitor --cli ai install-guidance   # headless installation instructions
SystemMonitor --cli ai export [PATH]      # local history → JSON
SystemMonitor --cli ai delete-history     # explicit deletion
```

One-shot CLI commands are read-only (no history writes). JSON output is stable for
scripting.

## Installation onboarding

When a provider is missing (state: *Not installed*, *Installed but not in PATH*,
*Not authenticated*, …), the Agents view shows an onboarding panel: prerequisites
(npm/curl presence), the official install commands (`npm install -g @openai/codex`,
`npm install -g opencode-ai`, or OpenCode's official install script), **Install via
Terminal** (opens a visible terminal — gnome-terminal, Konsole, Kitty, Alacritty, XFCE
Terminal, Foot, Tilix, xterm, x-terminal-emulator — showing the exact command and
requiring an explicit `y/N` confirmation *inside the terminal*, then verifying the
executable), **Copy command**, **View documentation** (https URLs only), and
**Authenticate via Terminal** using the provider's own login flow.

Security rules: never automatic installation, never shell-built commands from untrusted
metadata (commands are static provider constants), no privilege escalation, no remote
script execution by SystemMonitor, no success claim without executable verification,
and the GUI thread is never blocked.

## Storage and retention

History lives in `~/.config/SystemMonitor/ai_monitor/` (0700 dir, 0600 files):
`events.jsonl`, `sessions.jsonl`, `usage.jsonl`, `resources.jsonl`,
`failures.jsonl`, `diagnostics.jsonl` — one schema-versioned JSON record per line.
Retention (default 14 days) and a byte budget (default 64 MiB) are enforced every pass:
expired records are dropped, files are compacted atomically (id-deduplicated, newest
copy wins), and a hard line cap bounds runaway growth. Reads are newest-first windowed
scans tolerant of malformed and torn lines. Export produces one pretty JSON document
(0600). Deletion is explicit (Settings button or `ai delete-history`).

## Privacy model

* Local-first: nothing is transmitted, ever.
* Read-only with respect to providers: no configuration, permission, sandbox or
  behavior is modified; Phase 1 has no approval/kill/enforcement capability.
* Credentials (`auth.json`, token/key files) are never opened — auth status comes from
  provider status commands or file *existence* only.
* Content (prompts, message bodies, command input/output, tool payloads) is never read
  into the model; evidence is metadata (ids, timestamps, kinds, counters, names).
* Provider-generated records are treated as untrusted input: never executed, never
  trusted for control decisions.
* Monitoring requires no root; everything runs as the user.

## Capabilities matrix (Phase 1)

| Capability | Codex | OpenCode |
|---|---|---|
| Installation/version/auth detection | yes | yes (auth = file existence) |
| Live processes (+children, CPU/mem/IO) | yes | yes |
| Sessions (recent, bounded) | yes (rollouts) | yes (v2 list; v1 db) |
| Execution events | yes | yes (v1 db / v2 export messages) |
| Token usage per session | yes (cumulative `token_count`) | yes (v1 session cols / v2 export info) |
| Account-level usage | no | yes (`stats --json`) |
| Rate limits | yes (`token_count.rate_limits`) | unsupported (not exposed locally) |
| Context window | yes | unsupported |
| Tool calls | yes (per call, durations) | v1: yes · v2: aggregate-only (per-tool stats) |
| Execution traces (turn spans) | yes | unsupported |
| Cost | unsupported (no verified pricing; subscription ≠ API billing) | yes (provider-measured) |
| Security/sandbox config | yes (`turn_context`, config.toml) | partial (config file keys) |
| Session outcome evidence | no | yes (v2 `outcome`) |

Known limitations: v2 session list is project-scoped (HOME used for widest coverage);
v2 per-session enrichment is export-budgeted (a few new sessions per pass); OpenCode
tool-call *counts per session* are v1-only; CLI one-shot commands do not write history;
Codex historical backfill is bounded to the newest 300 rollout files within retention.

## Adding a provider (developer guide)

1. Create `src/ai_monitor/providers/<name>/` with a type implementing
   `ai_monitor::provider::Provider` (`id`, `name`, `description`, `docs_url`,
   `onboarding`, `discover`, `collect`, `request_refresh`).
2. Map provider records → `models.rs` types. Only verified sources; represent gaps with
   `Support::Unavailable/Unsupported`; never fabricate metrics; never read secrets.
3. Register it in `registry::defaults()`.
4. Add fixture-based unit tests for every parser (sanitized records; no live accounts).
5. Extend `ProviderCapabilities` handling in the UI/CLI if you introduce new supports.

The collector, storage, notifications, GUI views and CLI commands pick the provider up
automatically — no core changes.

## Testing

Automated tests cover: rollout parsing (events, usage, rate limits, tool durations,
failures, retry-loop heuristic, interruptions, inferred vs confirmed states, malformed
lines, sensitive-content non-leakage), RFC3339 parsing, Codex install/login classification,
session index, incremental file reads (offsets, torn lines), OpenCode session/message/
export normalization (numeric-string coercion, upstream provider, outcome mapping),
terminal argv conventions, install/auth script content, storage (append/read order,
chunked newest-first reads, malformed/torn lines, retention+dedup, export/delete,
permissions), process attribution (ppid tree, CPU rate), collector merge (dedup,
bounded buffers, unchanged-usage suppression), provider panic isolation and backoff,
worker start/publish/prompt-stop. Tests never touch live provider accounts or network.

See also `docs/ARCHITECTURE.md` (thread/persistence notes) and the README section.
