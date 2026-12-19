# AGENTS.md — Rune Agent Architecture


## Overview

Rune is a zero-trust AI agent runtime written in Rust. The **Agent** is the orchestration layer that manages conversation state, calls the LLM provider, executes tool calls through a sandboxed environment, and repeats until it produces a final answer (or hits a configured limit).

## Run Loop

```
Agent.run(user_input)
  ├─ Resolve +skill references → inject as system message
  ├─ Build system prompt (custom if configured, else default; AGENTS.md always appended)
  ├─ Append user message
  └─ Loop:
       ├─ Check limits (max_steps, token_budget) — skip if not configured
       ├─ Call LLM provider with messages + tool definitions
       ├─ No tool_calls → return FinalAnswer
       └─ Execute each tool_call (sandboxed) → append result → continue
```

**Stop reasons:** `FinalAnswer` | `MaxSteps` | `TokenBudgetExhausted` | `Error` | `UserInterrupt`

## Configuration Defaults

All limits are **optional** — if not set, the agent runs without artificial caps:

| Field | Type | Default | Notes |
|-------|------|---------|-------|
| `max_steps` | `Option<u32>` | None (unlimited) | Max agent loop iterations |
| `token_budget` | `Option<u32>` | None (unlimited) | Cumulative token usage cap |
| `timeout_secs` | `Option<u64>` | None (unlimited) | Global session timeout |
| `system_prompt` | `Option<String>` | None (use default) | Custom system prompt (replaces default; AGENTS.md still appended) |
| `compact_token_limit` | `Option<usize>` | None (uses compact_threshold) | Absolute token limit to trigger compaction |

Per-command sandbox timeout (default 30s) is separate and always enforced.

### Policy & Sandbox Configuration

```toml
[policy]
mode = "allowlist"             # allowlist | confirm | unrestricted
allowed_tools = []             # [] (default: Default-Deny) | ["fetch_url", "read_file"] | ["*"] (all tools)
fetch_max_size_kb = 128        # max fetch size in KB for fetch_url (default: 128)
allowed_commands = ["ls", "cat", "curl"]
allowed_domains = ["api.example.com"]
allowed_paths_rw = ["/tmp", "/workspace"]
allowed_paths_ro = ["/bin", "/usr", "/lib"]
allowed_files_ro = []          # individual files with read-only access (e.g. ~/.netrc)
allowed_files_rw = []          # individual files with read-write access
denied_paths = ["/root", "/etc/shadow"]
allowed_syscalls = []          # dangerous syscalls to allow through seccomp
max_memory_mb = 512            # cgroup memory limit in MB (0 = no limit)
max_pids = 64                  # cgroup max processes limit (0 = no limit)
max_tmp_mb = 100               # sandbox /tmp tmpfs size in MB (0 = disable tmpfs mount namespace; set to 0 if container/VPS lacks root mount propagation permissions)

# Sandbox filesystem mounts
# mount_pwd = false            # mount current working directory as read-write
# mount_home = "/path/to/home" # mount custom directory as HOME in sandbox
```

### Embedding Configuration

```toml
[embedding]
enabled = true
model = "text-embedding-3-small"  # auto-detected from provider
threshold = 0.6                    # cosine similarity threshold
```

### Notes (Serve Mode) Configuration

```toml
[notes]
port = 9527
bind = "0.0.0.0"
model = "openrouter/auto,deepseek/deepseek-chat" # single model or comma-separated allowed models
thinking = "low"
agent_skills = false # Opt-in: enable +skills prompt injection and /api/skills in notes mode (tools controlled by [policy].allowed_tools)
persona_files = false # Opt-in: auto-load AGENTS.md, BOOTSTRAP.md, IDENTITY.md, SOUL.md, TOOLS.md, USER.md into prompt
title = "My Team Notes" # Optional custom page title
desc = "My Notes Description" # Optional custom page description

# GitHub OAuth 2.0 Login
[notes.github]
client_id = "Ov23liABCDEF12345678"
client_secret = "your_client_secret_here"
# GitHub logins or "org:org_name/team" entries (comma-separated)
admins = ["fourdollars", "org:my-org/ops"]
users = ["org:my-org"]
guests = []

# Local Static Password Login
[notes.local]
admins = ["admin:admin123"]
users = ["user:user123"]
guests = ["guest:guest123"]

# Third-party OAuth2/OIDC Login (multiple providers)
[[notes.oauth]]
name = "google"
display_name = "Google"
client_id = "your_oauth_client_id"
client_secret = "your_oauth_client_secret"
issuer = "https://accounts.google.com" # OIDC discovery
groups_claim = "groups"
admins = ["alice", "grp:platform-admins"]
users = ["grp:employees"]
guests = []

# LINE Bot Webhook & Interactive Chat (`--features line`)
[[notes.line]]
nickname = "LineBot" # Unique bot identifier (routes to centralized notebook 'LineBot')
channel_secret = "your_channel_secret_here"
channel_access_token = "your_channel_access_token_here"
keywords = ["@bot", "rune"] # Group messages must mention a keyword to trigger AI

# Event logging switches (default false)
log = false # Enable Markdown event logging (notes/{nickname}/YYYY-MM-DD-line-{id}.md)
anonymous = false # Enable event logging for anonymous/unregistered sources
timezone = "+08:00" # Timezone for event logging and date calculations (e.g. "+08:00", "UTC+8", "local", "Asia/Taipei", default: "UTC")

# Custom access denied message for 1-on-1 chats ({user_id} replaced at runtime)
# access_denied_message = "⛔ Access denied. User ID: {user_id}"

# Group allowlist (LINE Group/Room IDs)
groups = ["C12345678"]

# Role-based access control (LINE User IDs)
admins = ["U12345678"]
users = []
guests = []
```

### Concourse Resource Type
- `check` / `in` / `out` now run the same sandboxed agent pipeline used by pipe mode.
- Copilot tokens (`ghu_` / `ghp_`) are auto-refreshed before LLM calls.
- Sandbox allowlists can be provided in the resource source (`network.allowed_domains`, `filesystem.read_write_paths`, `filesystem.read_only_paths`).

## Built-in Tools (11)

| Tool | Sandboxed | Dangerous* | Notes |
|------|-----------|-----------|-------|
| `read_file` | ✓ | ✓† | 32KB truncation |
| `write_file` | ✓ | ✓† | — |
| `list_dir` | ✓ | ✗ | Always auto-approved |
| `execute_cmd` | ✓ | ✓ | Per-cmd timeout, pipeline-aware policy |
| `fetch_url` | Native | ✓ | In-process HTTP client, HTML-to-Markdown, `save_to` download, SSRF & domain protection |
| `search_chat` | ✓ | ✗ | Semantic search over conversation history (serve mode only) |
| `list_markdown` | ✓ | ✗ | List notes/files (serve & TUI workspace modes) |
| `read_markdown` | ✓ | ✓† | Read a markdown note file (serve & TUI workspace modes) |
| `write_markdown` | ✓ | ✓† | Write/update a markdown note file (serve & TUI workspace modes) |
| `delete_markdown` | ✓ | ✓ | Delete a markdown note file (TUI workspace mode) |
| `search_markdown` | ✓ | ✗ | Search markdown note files (TUI workspace mode) |

*"Dangerous" = requires user confirmation in `confirm` mode.

†**Path-based auto-allow:** `read_file` / `read_markdown` are auto-approved if the resolved path falls under `allowed_paths_ro` or `allowed_paths_rw`. `write_file` / `write_markdown` are auto-approved if under `allowed_paths_rw`. CWD is implicitly added to `allowed_paths_ro` at startup.

## Policy & Confirm Flow

```
is_dangerous_tool(name)?
  └─ Yes → is_already_allowed(name, args)?
              ├─ read_file:   path in allowed_paths_ro ∪ allowed_paths_rw → skip
              ├─ write_file:  path in allowed_paths_rw → skip
              ├─ fetch_url:   domain in allowed_domains → skip
              ├─ execute_cmd: binary in allowed_commands → skip
              └─ Otherwise → prompt Execute? [Y/n]
                               └─ Yes (or auto) → proceed
                               │   resource blocked → separate Add-to-allowlist prompt [Y/n]
                               │                       └─ Yes → persist to ~/.rune/rune.toml
                               └─ No → skip tool call
```

**Policy modes:**
| Mode | Behavior | Default for |
|------|----------|-------------|
| `allowlist` | Auto-execute within allowlist, block the rest | Default for all modes (Interactive CLI, Pipe mode, Concourse CI) |
| `confirm` | Interactive Y/n prompts | Opt-in (`mode = "confirm"`) |
| `unrestricted` | All policy checks bypassed | Opt-in only (`--unrestricted`) |

In Concourse pipelines, override via `source.policy.mode`.

## Sandbox Layers & Mount Controls

Up to 5 isolation layers per tool invocation (best-effort; the executor applies available protections in a runtime-dependent order):

1. **cgroups** (`systemd-run`) — memory/PID limits
2. **Network isolation / net-guard** (`unshare --user --net` or internal net-guard subcommand) — namespace-based or domain-allowlist network controls
3. **Seccomp BPF** (internal `_seccomp` subcommand) — syscall filtering
4. **Landlock** (internal `_landlock` subcommand) — filesystem restriction
5. **DNS/Domain allowlist** — selective network access (represented via net-guard/allowed_domains)

### Sandbox Mount Flags
- `-H [path]`, `--mount-home`: Mount specified folder over real `$HOME` directory in sandbox (defaults to CWD if omitted).
- `-M [path]`, `--mount-rw`: Mount path(s) or file(s) as Read-Write in sandbox (defaults to CWD if omitted, repeatable).
- `-m [path]`, `--mount-ro`: Mount path(s) or file(s) as Read-Only in sandbox (defaults to CWD if omitted, repeatable).

## Skills

Skills are `+name`-referenced bundles (`SKILL.md` + metadata). On reference:
1. SkillLoader resolves and loads the skill content
2. If skill defines `tools_allow`, tool availability is restricted for that turn
3. Content is injected as a system-role message

## Providers

Supported backends (via ProviderRegistry):
- GitHub Copilot (auto token refresh from `ghu_`/`ghp_` keys)
- Google Gemini (`AIza` keys)
- OpenRouter (`sk-or-` keys)
- OpenAI-compatible (generic `sk-` keys or custom `base_url`)
- MCP client (stdio JSON-RPC, configurable in `[mcp_servers]`)

## Trace Recording

When `trace = true`, the agent records structured JSON traces to `.rune/traces/`:
- LLM request/response pairs
- Tool calls with redacted arguments
- Stop reason and exit code

## CLI Commands

| Command | Description |
|---------|-------------|
| `/info` | Session stats (tokens, steps, skills) |
| `/config` | Show active configuration |
| `/tools` | List available tools and policy |
| `/skills` | List discovered skills |
| `/policy` | Show policy summary |
| `/policy full` | Detailed policy with all lists |
| `/trace` | Toggle trace recording |
| `/add-dir <path>` | Add path to allowed_paths_ro |
| `/add-rw-dir <path>` | Add path to allowed_paths_rw |
| `/compact` | Summarize older messages to reduce context |
| `/thinking [level]` | Show/set thinking level |
| `/version` | Show version info |
| `/help` | Show help |
| `/exit` | Exit |
| `/quit` | Exit |

**TUI workspace mode** (`--features tui`):
```bash
rune tui
rune tui login --notes-url https://notes.example.com
```
- Uses the local sandboxed Agent with **Rune Notes** notebooks (or local directories) as Markdown workspace storage; never silently falls back to local disk on disconnect/401.
- Workspace precedence: CLI flags > nearest `.rune/workspace.toml` > `~/.rune/workspaces.toml` `default_workspace` > onboarding modal.
- `work_dir` is mounted read-write by default (unless in `denied_paths`) and revoked immediately when switching workspaces.
- Key controls: `Ctrl+W` (workspaces), `Ctrl+F` (markdown files), `Ctrl+R` (reconnect), `/model` & `/thinking` pickers, `?` (color-coded scrollable help), single `Ctrl+C` to cancel an active turn (double-press to quit).

**Serve mode** (starts the Notes web server):
```bash
rune notes --bind 0.0.0.0
```

## Rune Notes (Serve Mode)

`rune notes` starts an embedded HTTP server that serves a collaborative markdown notebook UI from the same binary. Features:

- **Multi-note collections** — multiple named note workspaces, each with its own set of markdown files
- **Per-note markdown files** — each file stored as a plain `.md` file on disk
- **Per-note model override** — each note can use a different LLM model
- **Per-note AI chat** — each note has its own AI assistant with file context
- **File visibility** — each file can be marked public or private
- **Real-time updates** — SSE (Server-Sent Events) for live streaming of AI responses, model changes, user presence, and system events
- **Public preview pages** — rendered markdown with Mermaid diagram support, KaTeX math, and syntax highlighting (highlight.js)
- **GitHub OAuth authentication** — sign in with GitHub; roles resolved from login allowlists and org/team membership
- **Role-based access control** — admin / user / guest roles with distinct permissions
- **Session cookies** — HttpOnly `rune_sid` cookie + JS-readable `rune_session_id` for 24h sessions

### Role Permissions

| Capability | Admin | User | Guest |
|-----------|-------|------|-------|
| Read public notes/files | ✓ | ✓ | ✓ |
| AI chat | ✓ | ✓ | ✗ |
| File CRUD | ✓ | ✓ | ✗ |
| Note create/delete | ✓ | ✗ | ✗ |
| Model switch | ✓ | ✗ | ✗ |
| Visibility toggle | ✓ | ✗ | ✗ |
| SSE thinking/model events | ✓ | ✓ | ✗ |

### Public Pages

| Path | Description |
|------|-------------|
| `/` | Login page (GitHub button & Local form) |
| `/auth/github` | Start GitHub OAuth flow |
| `/auth/github/callback` | GitHub OAuth callback |
| `/auth/local` | Local username/password validation |
| `/auth/logout` | Clear session and redirect to `/` |
| `/auth/denied` | Access denied / not on allowlist |
| `/edit/` | Authenticated editor SPA |
| `/api/me` | Current user info (login, role, avatar) |
| `/api/auth/config` | Exposes enabled authentication methods |
| `/raw/{note}/{file}` | Raw markdown content (no auth required) |
| `/notes/` | Lists all public notes |
| `/notes/{note}/` | Lists public files in a note |
| `/notes/{note}/{file}` | Rendered markdown preview (client-side with marked.js) |
| `/webhook/line/{nickname}` | Dedicated LINE Messaging API webhook (HMAC-SHA256 signature verified) |

### SSE Events

The serve mode uses the following SSE event types:

`auth_result` · `model_list` · `model_changed` · `note_list` · `note_switched` · `history` · `file_list` · `file_content` · `file_deleted` · `chat_token` · `chat_done` · `chat_meta` · `chat_message` · `status` · `tool_status` · `system` · `users_update` · `error` · `auth_error` · `approval_request` · `archive_done` · `search_results` · `dir_browse_result` · `session_list` · `cron_job_status`

## File Map

```
src/
├── agent/mod.rs     — run loop, confirm flow, skill injection, trace
├── tools/mod.rs     — tool registry, policy enforcement, implementations
├── sandbox/
│   ├── mod.rs           — SandboxExecutor, layer implementations
│   ├── landlock.rs      — Landlock (internal _landlock subcommand)
│   ├── seccomp.rs       — Seccomp BPF (internal _seccomp subcommand)
│   └── net_guard.rs     — Net-guard (internal _net-guard subcommand)
├── provider/        — LLM backends (Copilot, Gemini, OpenRouter, generic)
├── skills/          — SkillLoader + tools_allow/tools_deny enforcement
├── config/          — PolicyConfig, persistence, TOML loading
├── embedding/       — EmbeddingEngine + VectorStore + cosine search
├── concourse/       — AI-driven resource type (sandboxed check/in/out + Copilot refresh)
├── mcp/             — MCP client (stdio JSON-RPC)
├── cli/             — interactive CLI, slash commands, persistent history
├── markdown_store/  — MarkdownStore trait (local dir & rune notes REST client)
├── workspace.rs     — project (.rune/workspace.toml) & global (~/.rune/workspaces.toml) config
├── notes_auth.rs    — OAuth PKCE & local auth credential store (0600)
├── tui/             — full-screen ratatui UI (--features tui)
├── serve/           — Notes HTTP server (serve mode)
│   ├── mod.rs           — server setup, routing, middleware, session auth
│   ├── api.rs           — REST + SSE API handlers
│   ├── oauth.rs         — GitHub OAuth 2.0: sessions, role resolution, handlers
│   ├── db.rs            — note/file persistence and metadata
│   └── static_files.rs  — embedded static asset serving
├── setup.rs         — `rune init` wizard
web/                 — Frontend assets for serve mode (HTML/CSS/JS, embedded at compile time)
```

## Container Deployment

The container image `ghcr.io/fourdollars/rune` packages all binaries in an Alpine base with `ca-certificates`.

```bash
# First-time setup — creates config at ~/.rune/rune.toml
docker run --rm -it -v ~/.rune:/home/rune/.rune ghcr.io/fourdollars/rune init

# Interactive agent with config + project directory
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v $(pwd):/workspace -w /workspace \
  ghcr.io/fourdollars/rune

# With custom skills
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v ./skills:/home/rune/skills \
  -v $(pwd):/workspace -w /workspace \
  ghcr.io/fourdollars/rune

# Pipe mode (non-interactive, one-shot)
echo "Explain this codebase" | docker run --rm -i \
  -v ~/.rune:/home/rune/.rune \
  -v $(pwd):/workspace -w /workspace \
  ghcr.io/fourdollars/rune --json --yes

# TUI workspace mode
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v $(pwd):/workspace -w /workspace \
  ghcr.io/fourdollars/rune tui

# Serve mode (Notes web UI)
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v $(pwd)/notes:/notes \
  -p 9527:9527 \
  ghcr.io/fourdollars/rune notes --bind 0.0.0.0
```

Concourse CI resource type (symlinks pre-configured at `/opt/resource/{check,in,out}`):
```yaml
resource_types:
  - name: rune-agent
    type: registry-image
    source:
      repository: ghcr.io/fourdollars/rune
      tag: latest
```

## Extending

**New tool:** implement in `src/tools/mod.rs` → add JSON schema to `tool_definitions()` → sandbox handles execution automatically.

**New provider:** implement chat trait in `src/provider/` → register in ProviderRegistry.

**New skill:** create `skills/<name>/SKILL.md` with optional frontmatter (`tools_allow`, description).

## Testing

```bash
cargo test                    # 766 unit tests (1,108 with notes,line)
./tests/e2e.sh               # 31 E2E integration tests
cargo llvm-cov --summary-only # coverage report
cargo build --release         # release build (~4.3MB raw / ~1.6MB UPX; notes: ~8.4MB raw / ~4.0MB UPX)
./scripts/release.sh          # build & UPX-compress release binary
```

CI runs: `fmt` → `clippy` → `test+coverage` → `build` → `e2e`.
Coverage uploaded as artifact + displayed in GitHub Actions summary.

**Pre-commit requirement:** All code must pass `cargo fmt --all -- --check` before committing.
Do NOT commit unformatted code. Run `cargo fmt --all` to auto-fix before each commit.

Flags for CI/automation: `--json` (structured output) + `--yes` (auto-approve all).
