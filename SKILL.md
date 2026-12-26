---
name: rune
description: >-
  Interact with the Rune AI Agent CLI for sandboxed command execution, file operations,
  and URL fetching with zero-trust security. Use when you need to run commands in an
  isolated environment with network restrictions, filesystem sandboxing, and syscall filtering.
metadata:
  version: "0.1.0"
  repository: "https://github.com/fourdollars/rune"
  license: "MIT"
---

# Rune — Zero-Trust AI Agent

## Overview

Rune is a zero-trust AI agent built in Rust with 5 best-effort sandbox layers: cgroups v2, network isolation / net-guard, Seccomp BPF, Landlock filesystem restriction, and DNS domain allowlist.

Use this skill when you need to:
- Execute commands, read/write files, or fetch URLs inside a security-isolated environment
- Automate one-shot tasks via pipe/`--json` mode
- Run the workspace TUI (`rune tui`, `--features tui`) or Vim completion server (`rune vim`, `--features vim`)
- Serve a collaborative Markdown/MCP hub (`rune notes`, `--features notes`)

## Installation

```bash
git clone https://github.com/fourdollars/rune.git
cd rune && cargo build --release
cp target/release/rune ~/.local/bin/
rune init
```

Optional features: `notes`, `line` (implies `notes`), `tui`, `vim`.

## Usage

```bash
# Interactive CLI
rune

# One-shot pipe / JSON mode (exits immediately; use --yes if confirm mode prompts)
echo "Get weather for Taoyuan from wttr.in" | rune --json --yes
rune -p "Summarize README.md" --json

# Override provider / model / config
rune -c ./rune.toml --provider gemini --model gemini-2.0-flash

# Workspace TUI (--features tui)
rune tui login --notes-url https://notes.example.com
rune tui

# Vim/Neovim plugin (--features vim)
rune vim install

# Rune Notes server (--features notes)
rune notes --bind 0.0.0.0 --port 9527
```

## CLI Flags & Environment Variables

| Flag | Env Var | Description |
|------|---------|-------------|
| `-c, --config <path>` | `RUNE_CONFIG` | Path to `rune.toml` (highest priority; fails if invalid) |
| `--provider <name>` | `RUNE_PROVIDER` | `github-copilot`, `gemini`, `openai`, `openrouter`, `ollama`, `anthropic` |
| `--model <name>` | `RUNE_MODEL` | Model name |
| `--api-key <key>` | `RUNE_API_KEY` | LLM provider API key |
| `--base-url <url>` | `RUNE_BASE_URL` | Provider base URL |
| `-p, --prompt <text>` | — | One-shot prompt (alternative to piping stdin) |
| `--unrestricted` | — | Bypass all policy checks (development only) |
| `-y, --yes` | `RUNE_YES` | Auto-approve confirm prompts (does not bypass allowlist) |
| `-H, --mount-home [path]` | — | Mount path over `$HOME` RW in sandbox (defaults to CWD) |
| `-M, --mount-rw [path]` | — | Mount path/file RW (defaults to CWD, repeatable) |
| `-m, --mount-ro [path]` | — | Mount path/file RO (defaults to CWD, repeatable) |
| `--max-steps <n>` | `RUNE_MAX_STEPS` | Max agent loop steps (default `50`, `0` = unlimited) |
| `--token-budget <n>` | `RUNE_TOKEN_BUDGET` | Token cap per run (`0` = unlimited) |
| `--timeout-secs <n>` | `RUNE_TIMEOUT_SECS` | Per-command timeout in seconds (default `30`, `0` = unlimited) |
| `--json` | `RUNE_JSON_OUTPUT` | Machine-readable JSON output |
| `--trace <dir>` | `RUNE_TRACE` | Write redacted JSON traces to `<dir>` |
| `--log-level <lvl>` | `RUNE_LOG_LEVEL` | `trace`, `debug`, `info`, `warn`, `error` |
| `--thinking <level>` | `RUNE_THINKING` | `off`, `low`, `medium`, `high`, `xhigh` |
| `--skills-dir <path>` | `RUNE_SKILLS_DIR` | Directory containing `SKILL.md` bundles |
| `--skills a,b` | `RUNE_SKILLS` | Preload only these skills (disables dynamic lookup) |
| `--system-prompt <text>` | `RUNE_SYSTEM_PROMPT` | Replace default system prompt |
| `--openrouter-zdr` | `RUNE_OPENROUTER_ZDR` | Enforce OpenRouter Zero Data Retention model filtering |
| `--no-agents-md` | `RUNE_NO_AGENTS_MD` | Skip loading `./AGENTS.md` from CWD |

Config-only env vars also supported: `RUNE_POLICY_MODE`, `RUNE_CONTEXT_WINDOW`, `RUNE_COMPACT_THRESHOLD`, `RUNE_COMPACT_TOKEN_LIMIT`, `RUNE_COMPACT_KEEP_LAST`, `RUNE_MONTHLY_BUDGET`.

## Configuration

Default config path: `~/.rune/rune.toml` (also reads `./.rune/rune.toml` for project overrides).

```toml
model = "gpt-4o"
api_key = "ghu_..."
thinking = "high"

[policy]
mode = "allowlist" # allowlist | confirm | unrestricted
allowed_commands = ["ls", "cat", "head", "echo", "date"]
allowed_domains = ["wttr.in", "*.github.com"]
allowed_paths_rw = ["/tmp", "/workspace"]
allowed_paths_ro = ["/bin", "/usr", "/lib"]
denied_paths = ["/root", "/etc/shadow"]
max_tmp_mb = 100 # set 0 if container/VPS lacks tmpfs mount privileges

[notes]
bind = "127.0.0.1"
port = 9527
agent_skills = false
persona_files = false

[embedding]
enabled = false
model = "text-embedding-3-small"
threshold = 0.3

[[mcp]]
name = "my-server"
command = "npx"
args = ["-y", "@my/mcp-server"]
timeout_secs = 30
required = false
```

## Interactive CLI Commands

| Category | Commands |
|----------|----------|
| Input & Automation | `/multi` (end with `;;`), `/image <path>` (`/img`), `/loop [prompt]`, `/goal <condition>` |
| Session | `/info`, `/info context`, `/model [name]`, `/agent [name]`, `/thinking [level]`, `/compact`, `/reset`, `/clear` |
| Inspection | `/config`, `/policy`, `/policy full`, `/tools`, `/skills`, `/skills full`, `/mcps`, `/mcps full`, `/trace` |
| Runtime policy | `/add-dir <path>`, `/add-rw-dir <path>` |
| Meta | `/version`, `/help`, `/exit`, `/quit` |

## Security Model

| Mode | Behavior |
|------|----------|
| `allowlist` | Default. Auto-executes allowed resources and blocks everything else. |
| `confirm` | Prompts `Execute? [Y/n]` before dangerous tool calls; uses `strace` on file denials to offer adding paths to `~/.rune/rune.toml`. |
| `unrestricted` | Bypasses policy checks (via `--unrestricted` or `mode = "unrestricted"`). Development only. |

## Built-in Tools (11)

| Tool | Availability | Description |
|------|--------------|-------------|
| `read_file` | Always | Read file contents (sandboxed, 32KB cap) |
| `write_file` | Always | Write file contents (sandboxed, allowed RW paths) |
| `list_dir` | Always | List directory contents |
| `execute_cmd` | Always | Execute shell command (sandboxed) |
| `fetch_url` | Always | In-process HTTP fetch with HTML-to-Markdown, `save_to`, and domain allowlist |
| `search_chat` | `rune notes` | Search chat history (current + archives) |
| `list_markdown` | `rune notes`, `rune tui` | List markdown files in the active notebook/workspace |
| `read_markdown` | `rune notes`, `rune tui` | Read a markdown file |
| `write_markdown` | `rune notes`, `rune tui` | Write or patch a markdown file |
| `delete_markdown` | `rune notes`, `rune tui` | Delete a markdown file from the notebook/workspace |
| `search_markdown` | `rune notes`, `rune tui` | Full-text search across workspace markdown files |

## Skills

Store skills as `SKILL.md` bundles under `skills_dir` (discovered up to 3 levels deep). Reference them inline with `+skill_name`:

```bash
echo "Use +sysadmin skill. Check disk usage." | rune --json --yes
rune --skills jira,launchpad
```

When `[embedding].enabled = true`, relevant skills can also be discovered semantically.

## Container & Concourse CI

```bash
# Pipe mode in container
echo "Explain this repo" | docker run --rm -i \
  -v ~/.rune:/home/rune/.rune \
  -v "$(pwd):/workspace" -w /workspace \
  ghcr.io/fourdollars/rune --json --yes

# Rune Notes in container
docker run --rm -it -v ~/.rune:/home/rune/.rune -p 9527:9527 \
  ghcr.io/fourdollars/rune notes --bind 0.0.0.0 --port 9527
```

Concourse CI pipelines can use `ghcr.io/fourdollars/rune` directly as a `resource_type` (`check`/`in`/`out` symlinks pre-installed). See `guides/modes.md` for a full YAML example.
