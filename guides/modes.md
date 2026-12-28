# Runtime Modes Guide

Detailed usage for Rune's CLI, TUI, Vim/Neovim, Concourse CI, and container workflows. For `rune notes`, see [rune-notes.md](rune-notes.md). For config fields and flags, see [configuration.md](configuration.md).

## Interactive CLI & Pipe Mode

```bash
rune                                                # interactive loop (history in ~/.rune/history)
echo "Get weather from wttr.in" | rune --json --yes # one-shot pipe mode
rune -p "What is 2+2?" --json                       # one-shot flag mode
```

In pipe mode, Rune reads all stdin as a single prompt, runs once, and exits. `--json` outputs:

```json
{"answer":"4","steps":1,"tokens":348,"tools_used":[]}
```

### Interactive Slash Commands

| Category | Commands |
|----------|----------|
| Input & Automation | `/multi` (end with `;;`), `/image <path>` (`/img`), `/loop [prompt]`, `/goal <condition>` |
| Session | `/info`, `/info context`, `/model [name]`, `/agent [name]`, `/thinking [level]`, `/compact`, `/reset`, `/clear` |
| Inspection | `/config`, `/policy`, `/policy full`, `/tools`, `/skills`, `/skills full`, `/mcps`, `/mcps full`, `/trace` |
| Runtime policy | `/add-dir <path>`, `/add-rw-dir <path>` |
| Meta | `/version`, `/help`, `/exit`, `/quit` |

### Skills (`+skill_name`)

Place `SKILL.md` bundles under `skills_dir` (discovered up to 3 levels deep):

```bash
echo "Use +sysadmin skill. Check disk usage." | rune --json --yes
rune --skills jira,launchpad   # preload only specified skills
```

## Rune TUI (Workspace Terminal UI)

Build with `--features tui` (or combine with `notes,line,vim`):

```bash
cargo build --release --features tui

# Authenticate with Rune Notes (supports PKCE, RFC 8628 device flow, headless fallback, or --local)
rune tui login --notes-url https://notes.example.com
rune tui login --notes-url https://notes.example.com --no-browser   # force device flow
rune tui login --notes-url https://notes.example.com --browser      # force browser loopback

# Launch TUI
rune tui
```

### Workspace Resolution

1. CLI flags (`-w/--workspace`, `--notes-url`, `--notebook`, `--local-dir`, `--work-dir`)
2. Nearest project `.rune/workspace.toml` (walking up from CWD)
3. Global `~/.rune/workspaces.toml` matching CWD against `work_dir`, then `default_workspace`
4. Onboarding modal

`work_dir` is mounted read-write by default (unless in `denied_paths`) and revoked immediately when switching workspaces. If a remote Rune Notes server disconnects or returns `401`/`403`, Rune TUI prompts to reconnect or re-login — it never silently falls back to local disk.

### Key Controls & Features

- **Workspace & files:** `Ctrl+W` / `/ws` (create/switch/edit/delete workspaces), `Ctrl+F` / `/files` (browse markdown files), `Ctrl+R` / `/reconnect`.
- **Pickers & status:** `/model` (searchable picker), `/thinking` (effort picker), top-right policy badge and Braille GitHub Copilot quota meter, persistent per-workspace history & token metrics (`tui_history.json`).
- **Local shell (`!`):** Prefix input with `!` to run unsandboxed local shell commands in `work_dir` with streaming output and persistent history autocomplete (`~/.rune/tui_bang_history.json`; press `Delete` in popup to prune). Use `! <cmd>` (leading space) for incognito mode (no history persistence, no AI context injection).
- **Remote Agent & Swarm participation (`[remote_agent]`):** In `.rune/workspace.toml`, set `enabled = true`, `name`, `allow_ai`, `allow_others`, optional `task_timeout_secs` (`0` = unlimited, unset = `120s`), `roles = ["rust", "backend"]` (normalized lowercase tags for Swarm role routing, max 8), and opt-in `allow_peer_delegate = true` (default `false`; allows other Swarm agents to delegate to this agent under server-enforced depth, cycle, budget, and `root_caller` RBAC limits). Incoming Swarm tasks display `[swarm #<id> d<depth>] <caller> (<chain>) -> !<agent>`.
- **Navigation & editing:** Readline shortcuts (`Ctrl+A/E/B/H/D/U/K/Y`, `Alt+B/F/Bksp/D`, `Ctrl+Left/Right`), `/`, `+skill`, and `@file`/`@note:` triggers, single `Ctrl+C` to cancel an active turn (double-press when idle to quit), `?` for the color-coded scrollable help modal.

## Vim / Neovim Integration

Build with `--features vim` and install the embedded plugin into `~/.vim/plugin/rune.vim` and `~/.config/nvim/plugin/rune.vim`:

```bash
cargo build --release --features vim
rune vim install
```

### Commands

| Command | Description |
|---------|-------------|
| `:RuneAsk <question>` | Ask AI about current file or selection (`__Rune_Chat__`) |
| `:RuneExplain` | Explain current code |
| `:RuneEdit <prompt>` | Refactor/modify current file |
| `:RuneFix` | Analyze and fix bugs in current file |
| `:RuneModel [name]` | Show or switch active model |
| `:RuneThink [level]` | Show or switch thinking level |
| `:RuneStatus` | Show provider, model, in-flight requests, and rate-limit budget |
| `:RuneLog` | Open live JSON-RPC debug window (`__Rune_Log__`) |
| `:RuneToggle(!)` / `:RuneEnable(!)` / `:RuneDisable(!)` | Toggle/enable/disable inline completions (`!` = global) |

### Keybindings & Statusline

- `<Tab>` accept full suggestion · `<C-g>w` next word · `<C-g>l` next line · `<C-g>]`/`<C-g>[` cycle candidates · `<C-g>d` dismiss · `<C-x><C-u>` native completion menu.
- Statusline helpers: `%{rune#statusline()}` and `%{rune#model()}`.

## Concourse CI Resource Type

`ghcr.io/fourdollars/rune` ships with `/opt/resource/{check,in,out}` symlinks. All three steps run the same sandboxed agent pipeline as pipe mode:

| Step | Behavior |
|------|----------|
| `check` | Runs `source.prompt` → returns `{"ref":"sha256:<hash>"}` |
| `in` (`get`) | Re-runs prompt → writes `payload.json` (`{prompt, response, ref, model, timestamp}`) and `response.txt` |
| `out` (`put`) | Runs `params.prompt` → prints response and returns new version |

```yaml
resource_types:
  - name: rune-agent
    type: registry-image
    source:
      repository: ghcr.io/fourdollars/rune
      tag: latest

resources:
  - name: weather
    type: rune-agent
    check_every: 1h
    source:
      api_key: ((copilot-pat))    # ghu_/ghp_ auto-refreshed
      model: gpt-4o-mini
      prompt: "Fetch the weather for Taoyuan from wttr.in using curl."
      policy:
        allowed_commands: ["curl"]
        allowed_domains: ["wttr.in"]

jobs:
  - name: weather-check
    plan:
      - get: weather
        trigger: true
      - task: show
        config:
          platform: linux
          image_resource:
            type: registry-image
            source: { repository: ghcr.io/fourdollars/rune, tag: latest }
          inputs: [{ name: weather }]
          run:
            path: sh
            args: [-c, "cat weather/response.txt"]
```

Override policy mode in pipelines via `source.policy.mode` (e.g. `unrestricted`).

## Container Deployment

Image: `ghcr.io/fourdollars/rune` (tags: `latest`, `<sha>`).

```bash
# Setup
docker run --rm -it -v ~/.rune:/home/rune/.rune ghcr.io/fourdollars/rune init

# Interactive CLI with skills + project dir
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v ./skills:/home/rune/skills \
  -v "$(pwd):/workspace" -w /workspace \
  ghcr.io/fourdollars/rune

# Pipe mode
echo "Explain this codebase" | docker run --rm -i \
  -v ~/.rune:/home/rune/.rune \
  -v "$(pwd):/workspace" -w /workspace \
  ghcr.io/fourdollars/rune --json --yes

# TUI workspace mode
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v "$(pwd):/workspace" -w /workspace \
  ghcr.io/fourdollars/rune tui

# Rune Notes serve mode
docker run --rm -it \
  -v ~/.rune:/home/rune/.rune \
  -v "$(pwd)/notes:/notes" \
  -p 9527:9527 \
  ghcr.io/fourdollars/rune notes --bind 0.0.0.0 --port 9527
```
