# Rune Notes Guide

Rune Notes (`--features notes`) is an AI-native Markdown Data Exchange Hub served from the same Rune binary. One process exposes the responsive Web UI, REST API, SSE stream, OAuth endpoints, and Streamable HTTP MCP server over plain `.md` files stored on disk.

```bash
rune notes --bind 0.0.0.0 --port 9527
# Optional mount flags: -c/--config, -H/--mount-home, -M/--mount-rw, -m/--mount-ro
```

## Architecture

```mermaid
flowchart LR
    WebUI["Web App UI (Desktop / Tablet / Mobile)"]
    Agents["External MCP Clients (Antigravity, Copilot, OpenClaw, Hermes, OpenCode)"]
    Ext["Rune Chat Browser Extension"]
    Line["LINE Bot Webhook (--features line)"]
    Store[("Plain Markdown Files + SQLite metadata")]

    WebUI -->|REST + SSE| Store
    Agents -->|"Streamable HTTP (/mcp)"| Store
    Ext -->|"REST + OAuth 2.1 PKCE"| Store
    Line -->|"HMAC-SHA256 Webhook"| Store
```

## Key Features

- **First-run Setup Wizard & Admin Settings** — When `rune.toml` is missing on startup, `rune notes` guards non-setup routes and walks through a browser-based wizard (with a one-time console setup token for non-localhost/proxied requests, provider verification, Copilot device flow, and model detection). Admins can later edit settings in the Web UI with live hot-reload.
- **Multi-notebook workspaces** — Plain `.md` files, public/private visibility toggles, per-note model override, move-file-across-notes with collision confirmation, and full-text Markdown search with preview highlights. Built-in AI exposes the same 5 markdown tools as `rune tui` (`list_markdown`, `read_markdown`, `write_markdown`, `delete_markdown`, `search_markdown`) plus `search_chat`; deletions broadcast `file_deleted` and clean SQLite visibility metadata.
- **Rich Markdown rendering** — Marked, KaTeX math (`$...$` / `$$...$$`), Mermaid diagrams (lazy-loaded), highlight.js syntax highlighting, raw inline SVG, and CodeMirror editing.
- **Persona files & scheduled jobs** — Opt-in `[notes].persona_files` (`AGENTS.md`, `SOUL.md`, `IDENTITY.md`, `USER.md`, `TOOLS.md`, `BOOTSTRAP.md`, `HEARTBEAT.md`) and `[notes].cron_jobs` with execution logs.
- **Real-time SSE & multi-session chat** — Multiple named chat sessions per note, streaming AI responses, user presence, tool approval prompts, archive/restore, and `/loop` & `/goal` events.
- **Agent Swarm orchestration & Observer Board** — Launch multi-agent runs in the main chat with the whitelisted `/swarm <goal>` command (leaving other `/` paths untouched). Per-note Swarm state is stored in memory backed by append-only JSONL (`notes/<note>/swarms/<swarm_id>.jsonl`, isolated from SQLite), with `roles`-based async dispatch (`swarm_dispatch` / `swarm_await` / `swarm_status`), automatic `artifact_ref` files for outputs over 16 KB, opt-in bounded peer delegation (`allow_peer_delegate`, `max_depth`, cycle detection, `root_caller` least privilege, subtree cancel), Markdown `expected_rev` optimistic locking (`409 Conflict` on mismatch), an observer-only Web UI modal (`#btn-swarm-board` with **Board** / **Tasks** tabs, filters, budget meter, **Stop Swarm**, and **Export .md** with Mermaid `sequenceDiagram`).
- **Built-in MCP server** — Streamable HTTP endpoint at `/mcp` (`POST`, `GET`, `DELETE`). `[notes].mcp_lenient_legacy_clients = true` (default) accepts standard MCP clients that omit draft HTTP headers. Resolves full caller identity (`login` + `role`, with local Bearer normalized to `local:<username>`). Exposes `swarm_list` and `swarm_read` (Guest: public notebooks only) plus `swarm_post`, `swarm_dispatch`, and `swarm_await` (non-Guest, restricted to Swarm owner or Admin). Guest visibility checks are enforced on read tools and resources.

## Authentication & RBAC

Supported login methods (configure under `[notes]` in [configuration.md](configuration.md)):

- **GitHub OAuth 2.0** (`[notes.github]`) — Usernames or `org:org_name/team` entries.
- **OAuth 2.0 / OIDC** (`[[notes.oauth]]`) — Multiple providers (Google, Okta, Authentik, Keycloak, etc.) with OIDC discovery and `grp:<group>` mapping.
- **Local accounts** (`[notes.local]`) — Static `username:password` entries.
- **OAuth 2.1 PKCE & RFC 8628 Device Flow** — Used by **Rune Chat** and `rune tui login`.

Session cookies use HttpOnly `rune_sid` plus JS-readable `rune_session_id`.

| Capability | Admin | User | Guest |
|---|:---:|:---:|:---:|
| View public notes/files | ✅ | ✅ | ✅ |
| View private notes/files | ✅ | ✅ | ❌ |
| Read chat history & switch notes/files | ✅ | ✅ | ✅ |
| AI chat & file CRUD | ✅ | ✅ | ❌ |
| See model / thinking events | ✅ | ✅ | ❌ |
| Create / rename / delete notes | ✅ | ❌ | ❌ |
| Switch model / thinking / visibility | ✅ | ❌ | ❌ |
| Approve AI tool requests & Admin Settings | ✅ | ❌ | ❌ |

## HTTP Routes Overview

### Public (no auth required)

| Path | Description |
|------|-------------|
| `/` | Login page (or first-run Setup Wizard when unconfigured) |
| `/api/auth/config` | Enabled auth methods |
| `/notes/`, `/notes/{note}/` | Public notes and file index |
| `/notes/{note}/{file}` | Rendered Markdown preview (KaTeX, Mermaid, highlight.js) |
| `/raw/{note}/{file}` | Raw Markdown content |
| `/assets/{*path}`, `/assets-bin/{*path}` | Embedded static assets (zstd-compressed) |

### Auth, OAuth & Setup

| Path | Description |
|------|-------------|
| `/auth/github`, `/auth/github/callback` | GitHub OAuth 2.0 flow |
| `/auth/oauth/{name}`, `/auth/oauth/{name}/callback` | Generic OAuth2/OIDC flow |
| `/auth/local`, `/auth/logout`, `/auth/denied` | Local login, logout, access denied |
| `/.well-known/oauth-authorization-server`, `/.well-known/oauth-protected-resource` | OAuth discovery metadata |
| `/oauth/authorize`, `/oauth/token`, `/oauth/register`, `/oauth/revoke` | OAuth 2.1 PKCE endpoints |
| `/oauth/device`, `/oauth/device/code`, `/oauth/device/approve` | RFC 8628 Device Flow endpoints |
| `/api/setup/{complete,verify-token,models,copilot/start,copilot/poll}` | First-run Setup Wizard API |

### Authenticated App & API

| Path | Description |
|------|-------------|
| `/edit/`, `/edit/{note}`, `/edit/{note}/{file}` | Authenticated editor SPA |
| `/api/events`, `/api/me`, `/api/usage`, `/api/session` | SSE stream, current user, usage, active session |
| `/api/notes`, `/api/notes/search`, `/api/notes/{note}` | Note CRUD and Markdown content search |
| `/api/notes/{note}/files`, `/api/notes/{note}/files/{file}` | File CRUD and cross-note move |
| `/api/notes/{note}/system-prompt`, `/api/notes/{note}/session/config` | Prompt and session overrides |
| `/api/notes/{note}/persona/{init,status}` | Persona file management |
| `/api/notes/{note}/jobs[/{job_id}[/logs\|/run]]` | Scheduled cron job management |
| `/api/notes/{note}/agents/{stream,{agent_id}/events,{agent_id}/peer-delegate}` | Remote agent SSE registration, event ingest, and bounded peer delegation |
| `/api/notes/{note}/swarms[/{swarm_id}[/messages\|/tasks\|/tasks/{task_id}/cancel\|/cancel\|/export]]` | Swarm board list/create, messages (`after_seq`), task status/cancel, cascading stop, and Mermaid `.md` export |
| `/api/chat`, `/api/chat/session/rename`, `/api/chat/{archive,restore,search}` | Chat send/cancel (incl. `/swarm <goal>` and `!agent`), rename, archive, search |
| `/api/goal`, `/api/approval`, `/api/dirs`, `/api/skills` | Goal control, tool approval, directory browse, skills |
| `/api/admin/{config,config/reload,copilot/start,copilot/poll,models}` | Admin settings & hot-reload |

### Protocol Endpoints

| Path | Description |
|------|-------------|
| `POST / GET / DELETE /mcp` | Built-in Streamable HTTP MCP server |
| `POST /webhook/line/{nickname}` | LINE Messaging API webhook (HMAC-SHA256 verified, `--features line`) |

## SSE Events

`auth_result` · `model_list` · `model_changed` · `thinking_changed` · `note_list` · `note_switched` · `history` · `file_list` · `file_content` · `file_deleted` · `chat_token` · `chat_done` · `chat_meta` · `chat_message` · `session_list` · `status` · `tool_status` · `system` · `users_update` · `agents_update` · `swarm_updated` · `swarm_message` · `error` · `auth_error` · `approval_request` · `archive_done` · `search_results` · `dir_browse_result` · `loop_iteration` · `loop_done` · `goal_status` · `goal_achieved` · `cron_job_status`

## Swarm Message Board & Optimistic Locking

Start a Swarm in the Web UI main chat using the whitelisted `/swarm <goal>` command (other `/` prefixes such as `/api/...` pass through as normal messages). Use the header **🐝 Swarm Board** button or the inline chat progress card to open the observer modal:

- **Board tab** — Read-only timeline with Swarm switcher, `kind` filter chips (`brief`, `update`, `question`, `review`, `handoff`, `final`), agent filter, clickable `artifact_ref` chips, and `after_seq` reconnect hydration. Send follow-up prompts or answers in the main chat.
- **Tasks tab** — Delegated task tree (showing depth, status, tokens, `artifact_ref`), token budget meter, per-task **Cancel** (owner, target agent owner, or Admin), and **Stop Swarm** (cascades cancellation to active/queued descendants).
- **Export .md** — Generates `swarm-report-<short_id>.md` with metadata/tasks tables, a sanitized Mermaid `sequenceDiagram`, and full board messages.
- **Optimistic locking** — `GET /api/notes/{note}/files/{file}` includes a 12-char SHA-256 `rev`. Pass optional `expected_rev` on `PUT /api/notes/{note}/files/{file}` (returns `409 Conflict` on mismatch) or on `write_markdown` (returns conflict guidance). In Swarm turns, `read_markdown` prefixes `[rev: <hash>]`.

> Configure concurrency and guardrail defaults under `[notes.swarm]` in [configuration.md](configuration.md), and remote agent `roles` / `allow_peer_delegate` in [modes.md](modes.md).
