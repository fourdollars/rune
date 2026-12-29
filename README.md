# Rune ᚱ

A high-performance, zero-trust AI agent written in Rust. One single binary, multiple runtime modes: interactive/pipe CLI, full-screen workspace TUI (**Rune TUI**), collaborative Markdown hub (**Rune Notes**), Vim/Neovim completion server, and Concourse CI resource type.

## Key Features

- **5-layer zero-trust sandbox** — Best-effort cgroups v2, network namespace / net-guard, Seccomp BPF, Landlock filesystem restriction, and domain allowlist.
- **11 built-in tools** — 5 core sandboxed tools (`read_file`, `write_file`, `list_dir`, `execute_cmd`, `fetch_url`), 5 shared markdown tools in `rune notes` and `rune tui` (`list_markdown`, `read_markdown`, `write_markdown`, `delete_markdown`, `search_markdown`), and `search_chat` (`rune notes` only).
- **Policy modes** — `allowlist` (default), `confirm` (interactive prompts + strace-assisted allowlist expansion), and `unrestricted` (`--unrestricted`).
- **Multi-provider LLM support** — GitHub Copilot (auto token refresh), OpenRouter (with optional Cost tier & ZDR filtering), Google Gemini (native API), OpenAI, Ollama, Anthropic, and OpenAI-compatible endpoints.
- **Skills & MCP** — `+skill_name` prompt bundles (plus `--skills` preloading and optional semantic matching), stdio MCP client (`[[mcp]]`), and built-in Streamable HTTP MCP server (`POST/GET/DELETE /mcp`) in `rune notes` with Swarm tools and Guest visibility checks.
- **Remote Agents & Swarm orchestration** — Connect local `rune tui` workspaces over SSE as `[remote_agent]` workers (`!agent` routing, `allow_ai`/`allow_others`, per-agent `task_timeout_secs`, `/queue`). Launch multi-agent runs in `rune notes` via `/swarm <goal>` with an observer Board/Tasks modal, `roles`-based async dispatch, 16 KB `artifact_ref` outputs, bounded peer delegation, `expected_rev` optimistic locking, and Mermaid `.md` export.
- **Context & automation** — Streaming output, parallel tool execution, auto-compaction, vision input (`/image`), `/loop` & `/goal` persistent execution, trace recording with redaction, and `--json` pipe mode.

## Quick Start

### Build & Run

```bash
# Minimal CLI binary
cargo build --release

# With specific modes (mix and match: notes, line, tui, vim)
cargo build --release --features notes,line,tui,vim

# Interactive setup wizard -> ~/.rune/rune.toml
./target/release/rune init

# Launch interactive CLI (or pipe stdin for one-shot mode)
./target/release/rune
echo "Summarize README.md" | ./target/release/rune --json --yes
```

Minimal `~/.rune/rune.toml`:

```toml
model = "gpt-4o"
api_key = "ghu_your_token" # auto-detects provider from key prefix

[policy]
mode = "allowlist"
allowed_commands = ["ls", "cat", "echo", "date"]
allowed_domains = ["wttr.in"]
```

### Container (`ghcr.io/fourdollars/rune`)

```bash
# First-time setup
docker run --rm -it -v ~/.rune:/home/rune/.rune ghcr.io/fourdollars/rune init

# Interactive CLI against the current project
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v "$(pwd):/workspace" -w /workspace \
  ghcr.io/fourdollars/rune

# Rune Notes server
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -p 9527:9527 \
  ghcr.io/fourdollars/rune notes --bind 0.0.0.0 --port 9527
```

## Runtime Modes

| Mode | Feature flag | Quick command | Guide |
|------|-------------|---------------|-------|
| **Interactive / Pipe CLI** | *(default)* | `rune` / `echo "..." \| rune --json` | [guides/modes.md](guides/modes.md) |
| **Rune TUI** | `tui` | `rune tui` / `rune tui login --notes-url <url>` | [guides/modes.md](guides/modes.md#rune-tui-workspace-terminal-ui) |
| **Rune Notes** | `notes` (`line` for LINE Bot) | `rune notes --bind 0.0.0.0 --port 9527` | [guides/rune-notes.md](guides/rune-notes.md) |
| **Vim / Neovim** | `vim` | `rune vim install` | [guides/modes.md](guides/modes.md#vim--neovim-integration) |
| **Concourse CI** | *(default)* | Symlink binary to `check`, `in`, `out` | [guides/modes.md](guides/modes.md#concourse-ci-resource-type) |

Run `rune --help` or `<subcommand> --help` (`init`, `notes`, `tui`, `tui login`, `vim`) for feature-aware CLI help.

## Documentation

- **[guides/configuration.md](guides/configuration.md)** — Full `rune.toml` reference (`[policy]`, `[[mcp]]`, `[embedding]`, `[notes]`, `[[notes.line]]`, `[loop]`), CLI flags, and environment variables.
- **[guides/rune-notes.md](guides/rune-notes.md)** — Rune Notes architecture, Setup Wizard, Admin hot-reload, Swarm orchestration & Board UI, OAuth/OIDC/PKCE/Device Flow, RBAC, HTTP routes, SSE events, MCP server, and LINE Bot webhook.
- **[guides/modes.md](guides/modes.md)** — Detailed usage for CLI slash commands (`/loop`, `/goal`, `/model`, `/agent`), Rune TUI (`!` shell, autocomplete, Copilot quota meter, `[remote_agent]` & Swarm), Vim/Neovim plugin, Concourse CI resource type, and Docker examples.
- **[browser-extension/README.md](browser-extension/README.md)** — **ᚱᚢᚾᛖ Chat** Chrome & Firefox side-panel extension ([Chrome Web Store](https://chromewebstore.google.com/detail/%E1%9A%B1%E1%9A%A2%E1%9A%BE%E1%9B%96-chat/hpfpllfbdjkhpoefeepmbcoieooinioc), build via `node browser-extension/build.js`).
- **[SKILL.md](SKILL.md)** — Skill descriptor for external agents invoking `rune`.
- **[AGENTS.md](AGENTS.md)** — Compact architecture, sandbox protocol, CI, and developer guide.

## Development

```bash
cargo fmt --all -- --check                       # required before commit
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features notes,tui -- -D warnings
cargo test --all --no-fail-fast                  # unit tests
cargo build --release && ./tests/e2e.sh          # E2E tests
./scripts/release.sh                             # release build + optional UPX (default: tui,vim)
```

CI (`.github/workflows/ci.yml`) runs formatting, clippy, `llvm-cov` coverage, E2E tests, builds the 6-binary UPX matrix (`rune-core`, `rune-vim`, `rune-tui`, `rune-notes`, `rune-notes-line`, `rune-full`), and packages the Chrome/Firefox extensions. See the CI job summary for current test coverage and binary sizes.

## Requirements

- Rust 1.78+ (stable toolchain)
- Linux kernel 5.13+ (Landlock ABI), 5.0+ (seccomp user notification)
- Optional: `upx-ucl` (release compression), Node.js (browser extension builds)

## License

MIT
