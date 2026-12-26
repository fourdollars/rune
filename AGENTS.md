# AGENTS.md — Rune Architecture & Developer Guide

Rune is a single-binary, zero-trust AI agent written in Rust. This file is the single guide for coding agents and contributors working in this repository (for full user docs, see `guides/`).

## Runtime Modes & Dispatch

`src/main.rs` dispatches modes **before** `clap` parses arguments:

1. **Internal sandbox re-exec (synchronous, pre-tokio):** `_landlock`, `_seccomp`, `_net-guard`
2. **Vim CLI (`--features vim`):** `rune vim` (`install`, `stdio`)
3. **Subcommands:** `rune init`, `rune tui` (`--features tui`, incl. `login`), `rune notes` (`--features notes`; `--features line` enables LINE Bot webhooks)
4. **Concourse CI resource:** selected by `argv[0]` symlink name (`check`, `in`, `out`)
5. **Default:** Interactive CLI or one-shot pipe/JSON mode (`cli::run()`)

When changing entry-point behavior, inspect `src/main.rs` first — `clap` never sees the branches above.

## Agent Loop & `AGENTS.md` Loading

- Orchestration core: `src/agent/mod.rs` (~6.7k lines).
- Flow: resolve `+skill_name` refs → build system prompt → call provider → execute tool calls through `SandboxExecutor` → repeat until `FinalAnswer` | `MaxSteps` | `TokenBudgetExhausted` | `Error` | `UserInterrupt`.
- **Important:** `AGENTS.md` is **not** unconditionally appended by `Agent.run()`. `src/cli/mod.rs` checks for `./AGENTS.md` at startup (prompting `Load? [Y/n]` in interactive mode), and skips it when `--no-agents-md` / `no_agents_md = true` is set. In `rune notes`, notebook persona files (`AGENTS.md`, `SOUL.md`, `IDENTITY.md`, `USER.md`, `TOOLS.md`, `BOOTSTRAP.md`, `HEARTBEAT.md`) are only loaded when `[notes].persona_files = true`.

## Configuration Defaults (`src/config/types.rs`)

- `RuneConfig::default()`: `max_steps = Some(50)`, `token_budget = None`, `timeout_secs = Some(30)`, `context_window = 128000`, `compact_threshold = 0.85`, `compact_keep_last = 6`, `skills_dir = "~/skills"`, `log_level = "error"`.
- `PolicyConfig::default()`: `mode = "allowlist"` (`allowlist` | `confirm` | `unrestricted`), `allowed_tools = []` (Default-Deny; `["*"]` enables all), `denied_paths = ["/root", "/etc/shadow"]`, `max_memory_mb = 512`, `max_pids = 64`, `max_tmp_mb = 100` (set `0` if container/VPS forbids tmpfs mount namespaces).
- **MCP client config key is `[[mcp]]`** (not `[[mcp_servers]]`).
- `[notes]` defaults: `bind = "127.0.0.1"`, `port = 9527`, `agent_skills = false`, `persona_files = false`, `cron_jobs = false`, `mcp_lenient_legacy_clients = true`. LINE webhook config lives in `[[notes.line]]`.
- `[loop]` defaults: `max_iterations = 20`, `confidence_threshold = 0.7`, `state_dir = "~/.rune/loops"`.

## Built-in Tools (11)

Defined in `src/tools/mod.rs`:

- **Always available (5):** `read_file` (32KB cap), `write_file`, `list_dir`, `execute_cmd`, `fetch_url` (native in-process HTTP, HTML-to-Markdown, `save_to`, SSRF & domain guard).
- **Shared markdown tools (`rune notes` and `rune tui`, 5):** `list_markdown`, `read_markdown`, `write_markdown`, `delete_markdown`, `search_markdown` (`delete_markdown` broadcasts `file_deleted` SSE via `file_deleted_callback` and clears SQLite visibility metadata in serve mode).
- **Serve-mode only (`rune notes`, +1):** `search_chat`.

Path-based auto-allow: `read_file`/`read_markdown` skip confirmation under `allowed_paths_ro ∪ allowed_paths_rw`; `write_file`/`write_markdown` skip under `allowed_paths_rw`. CWD is implicitly added to `allowed_paths_ro` at startup.

New tool checklist: implement in `src/tools/mod.rs` → add JSON schema in `tool_definitions()`. Sandbox wraps execution automatically.

## Sandbox Architecture

`src/sandbox/mod.rs` (`SandboxExecutor`) applies up to 5 best-effort layers (missing kernel features degrade gracefully rather than failing):

1. cgroups v2 (`systemd-run --scope`) — memory/PID caps
2. Network isolation (`unshare --user --net` or `_net-guard` seccomp user-notif filter)
3. Seccomp BPF (`_seccomp`) — blocks dangerous syscalls unless in `allowed_syscalls`
4. Landlock (`_landlock`) — filesystem allowlist
5. DNS / domain allowlist (`allowed_domains`, wildcard supported)

Mount flags: `-H`/`--mount-home`, `-M`/`--mount-rw`, `-m`/`--mount-ro` (default to CWD if value omitted). Do not rename `_landlock`, `_seccomp`, or `_net-guard` without updating `SandboxExecutor` call sites.

## Notes Server & TUI Notes

- `src/serve/` is an Axum HTTP server with bundled SQLite (`src/serve/db.rs`), Web UI first-run Setup Wizard & hot-reloadable Admin Settings (`src/serve/admin_config.rs`), OAuth 2.0 / OIDC (`src/serve/oauth.rs`), OAuth 2.1 PKCE + RFC 8628 Device Flow (`src/serve/oauth_pkce.rs`), cron jobs (`src/serve/cron.rs`), persona templates (`src/serve/persona.rs`), and optional LINE Bot webhook (`src/serve/line/`, `--features line`).
- Frontend assets in `web/` (`index.html`, `login.html`, `style.css`, modular `web/js/*.js`, vendor libs) are embedded at compile time via `include_str!` / `zstd` (`src/serve/static_files.rs`, `build.rs`) — **frontend edits require a rebuild**.
- Guest RBAC is read-only for *public* notes/files only. When touching auth middleware (`src/serve/mod.rs`), run `tests/public_preview.js` and `tests/ws_e2e.py`.
- `rune tui` keeps `work_dir` RW by default (unless in `denied_paths`, revoked on workspace switch), supports `!` unsandboxed local shell (`! cmd` incognito), and never silently falls back to local disk when a remote `rune notes` store disconnects or returns 401/403.

## Repository Map

```text
src/
├── main.rs            — pre-clap dispatch ladder
├── agent/mod.rs       — run loop, confirm flow, skill injection, trace (~6.7k lines)
├── cli/mod.rs         — interactive CLI, slash commands, AGENTS.md loader, pipe mode
├── concourse/mod.rs   — Concourse CI check/in/out pipeline
├── config/            — types, loader (clap + TOML + env), persist, tests
├── embedding/mod.rs   — embedding engine & cosine vector store
├── loop_engine/       — /loop & /goal orchestrator, state, git worktree isolation
├── markdown_store/    — MarkdownStore trait (local dir & Rune Notes REST client)
├── mcp/               — stdio JSON-RPC client + Streamable HTTP server (/mcp), resources, tools
├── notes_auth.rs      — OAuth PKCE, RFC 8628 device flow, local auth store (0600)
├── provider/          — Copilot, Gemini, OpenRouter, OpenAI-compatible, multi_endpoint
├── sandbox/           — SandboxExecutor + _landlock, _seccomp, _net-guard
├── serve/             — Axum server, api, db, oauth, oauth_pkce, admin_config, cron, persona, line/, static_files, timezone
├── setup.rs           — `rune init` wizard
├── skills/mod.rs      — SKILL.md loader (+skill_name) + tools_allow/tools_deny
├── tools/mod.rs       — 11 built-in tools & policy enforcement
├── trace/mod.rs       — JSON trace recording & redaction
├── tui/               — ratatui UI, app state, keymap, history, bang_history (--features tui)
├── vim/               — JSON-RPC stdio server, FIM completion, embedded rune.vim (--features vim)
└── workspace.rs       — .rune/workspace.toml & ~/.rune/workspaces.toml resolution
web/                   — embedded Notes UI (index.html, login.html, js/, vendor libs)
browser-extension/     — Rune Chat MV3 extension (Chrome & Firefox)
guides/                — user reference docs (configuration, rune-notes, modes)
docs/                  — static GitHub Pages site (deployed directly by pages.yml)
tests/                 — e2e.sh (CI), Playwright/JS probes, ws_e2e.py
```

## Build, Test, CI & Conventions

CI order (`.github/workflows/ci.yml`):
1. `cargo fmt --all -- --check` *(short-circuits everything if failing)*
2. `cargo clippy --all-targets -- -D warnings` and `cargo clippy --all-targets --features notes,tui -- -D warnings`
3. `cargo llvm-cov --all --no-fail-fast --lcov --output-path lcov.info`
4. Release build + `./tests/e2e.sh`
5. 6-binary UPX matrix: `rune-core`, `rune-vim`, `rune-tui`, `rune-notes`, `rune-notes-line`, `rune-full`
6. Browser extension build & zip (`node browser-extension/build.js`)

Single test: `cargo test <name>` (e.g. `cargo test config::tests`). `make check-all` runs unit + E2E tests.

**Things to watch:**
- Always run `cargo fmt --all` before committing.
- Delete dead code cleanly — do not leave `// removed` or `// TODO` shims.
- `skills/` and `.rune/` are gitignored; never commit local configs or user skills.
- Keep user-facing manuals in `guides/`, not here or inside `docs/` (which GitHub Pages publishes raw).
- Note: `scripts/release.sh` defaults to `FEATURES="tui,vim"` (pass `--base` or `--features <list>` to override).
