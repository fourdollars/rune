# Configuration Reference

Rune loads configuration in layered order (highest priority first):

1. CLI flags (e.g. `-c/--config`, `--model`, `--unrestricted`)
2. Environment variables (`RUNE_*`)
3. Project config (`./.rune/rune.toml`)
4. Global config (`~/.rune/rune.toml`)
5. Built-in defaults

Use `rune init` to generate `~/.rune/rune.toml` interactively.

## `rune.toml` Example

```toml
# Core LLM & runtime
model = "gpt-4o"
api_key = "ghu_..."                # auto-detects provider from prefix
# provider = "github-copilot"      # github-copilot | gemini | openai | openrouter | ollama | anthropic
# base_url = "https://..."         # custom OpenAI-compatible endpoint
thinking = "medium"                # off | low | medium | high | xhigh
skills_dir = "~/skills"
log_level = "error"                # trace | debug | info | warn | error
# system_prompt = "You are a helpful assistant."
# no_agents_md = false             # skip loading ./AGENTS.md from CWD
# openrouter_zdr = false           # enforce OpenRouter Zero Data Retention models
# monthly_budget = 50.0            # optional USD spending cap

# Limits & context management
max_steps = 50                     # 0 = unlimited
# token_budget = 262144            # default None (unlimited)
timeout_secs = 30                  # per-command timeout; 0 = unlimited
# trace = ".rune/traces"           # empty/unset = disabled
context_window = 128000
compact_threshold = 0.85
# compact_token_limit = 100000     # optional absolute token threshold
compact_keep_last = 6

# Security & sandbox
[policy]
mode = "allowlist"                 # allowlist | confirm | unrestricted
allowed_tools = []                 # [] = Default-Deny, ["*"] = all tools
# fetch_max_size_kb = 128          # fetch_url response cap in KB
allowed_commands = ["ls", "cat", "head", "ps", "echo", "date"]
allowed_domains = ["wttr.in", "*.github.com"]
allowed_paths_rw = ["/tmp", "/workspace"]
allowed_paths_ro = ["/bin", "/usr", "/lib"]
allowed_files_ro = []              # e.g. ["/home/user/.netrc"]
allowed_files_rw = []
denied_paths = ["/root", "/etc/shadow"]
allowed_syscalls = []              # dangerous syscalls to allow through seccomp
max_memory_mb = 512                # cgroup memory limit (0 = unlimited)
max_pids = 64                      # cgroup PID limit (0 = unlimited)
max_tmp_mb = 100                   # tmpfs /tmp size (0 = disable mount namespace)
# mount_pwd = false                # mount CWD RW into sandbox
# mount_home = "/path/to/home"     # mount custom directory over $HOME

# Optional semantic skill discovery
[embedding]
enabled = false
model = "text-embedding-3-small"
threshold = 0.3

# Optional /loop & /goal orchestrator
[loop]
max_iterations = 20
confidence_threshold = 0.7
state_dir = "~/.rune/loops"
# implementer_agent = "builder"
# verifier_agent = "reviewer"

# Optional custom agent profiles (referenced via /agent or [loop])
# [agents.builder]
# model = "gpt-4o"
# system_prompt = "Focus on minimal, tested changes."

# Optional external MCP servers (stdio JSON-RPC client)
# Repeat [[mcp]] for multiple servers.
# [[mcp]]
# name = "filesystem"
# command = "npx"
# args = ["-y", "@modelcontextprotocol/server-filesystem", "/home/user/docs"]
# required = false
# timeout_secs = 30
# [mcp.env]
# API_KEY = "secret"

# Rune Notes server (--features notes)
[notes]
bind = "127.0.0.1"
port = 9527
# model = "openrouter/auto,deepseek/deepseek-chat"
agent_skills = false               # expose core tools & +skills in notes chat
persona_files = false              # load AGENTS/SOUL/IDENTITY/USER/TOOLS/BOOTSTRAP/HEARTBEAT.md
cron_jobs = false                  # enable background scheduled jobs
mcp_lenient_legacy_clients = true  # allow standard MCP HTTP clients without draft headers
# title = "My Team Notes"
# desc = "Shared notebooks"
# monthly_budget = 50.0

[notes.github]
client_id = "your_github_client_id"
client_secret = "your_github_client_secret"
admins = ["your-login", "org:my-org/ops"]
users = ["org:my-org"]
guests = []

[notes.local]
admins = ["admin:change-me"]
users = ["user:change-me"]
guests = []

# Third-party OAuth2/OIDC providers (repeatable)
# [[notes.oauth]]
# name = "google"
# display_name = "Google"
# icon = "🔐"
# client_id = "..."
# client_secret = "..."
# issuer = "https://accounts.google.com"
# scopes = ["openid", "profile"]
# groups_claim = "groups"
# admins = ["alice", "grp:platform-admins"]
# users = ["grp:employees"]
# guests = []

# [notes.swarm]
# enabled = true
# max_concurrent_per_session = 1
# max_concurrent_per_user_per_note = 2
# max_concurrent_per_note = 5
# max_depth = 2
# max_tasks_per_swarm = 10
# default_token_budget = 100000
# retention_days = 30

# LINE Bot webhook integration (--features line, repeatable)
# [[notes.line]]
# nickname = "LineBot"
# channel_secret = "..."
# channel_access_token = "..."
# keywords = ["@bot", "rune"]
# log = false
# anonymous = false
# timezone = "+08:00"              # e.g. "+08:00", "UTC+8", "local", "Asia/Taipei"
# access_denied_message = "⛔ Access denied. User ID: {user_id}"
# groups = ["C12345678"]
# admins = ["U12345678"]
# users = []
# guests = []
```

## Policy Modes

| Mode | Behavior |
|------|----------|
| `allowlist` | Default across CLI, pipe mode, and Concourse CI. Auto-executes whitelisted resources and blocks everything else. |
| `confirm` | Prompts `Execute? [Y/n]` before dangerous tools. On blocked commands/domains/files (with `strace` probing for EACCES), prompts to persist entries to `~/.rune/rune.toml`. |
| `unrestricted` | Skips policy checks (enabled via `--unrestricted` or `mode = "unrestricted"`). |

## CLI Flags

| Flag | Env Var | Notes |
|------|---------|-------|
| `-c, --config <path>` | `RUNE_CONFIG` | Hard-fails if missing or invalid |
| `--provider <name>` | `RUNE_PROVIDER` | Auto-detected from key prefix when omitted |
| `--model <name>` | `RUNE_MODEL` | Model identifier |
| `--api-key <key>` | `RUNE_API_KEY` | Provider API key |
| `--base-url <url>` | `RUNE_BASE_URL` | Custom endpoint URL |
| `-p, --prompt <text>` | — | One-shot prompt (alternative to piped stdin) |
| `--unrestricted` | — | Disable security policy checks |
| `-y, --yes` | `RUNE_YES` | Auto-approve confirm prompts (`true`/`false`/`1`/`0`) |
| `-H, --mount-home [path]` | — | Mount folder RW over `$HOME` (defaults to CWD) |
| `-M, --mount-rw [path]` | — | Mount path/file RW (defaults to CWD, repeatable; alias `--mount-pwd`) |
| `-m, --mount-ro [path]` | — | Mount path/file RO (defaults to CWD, repeatable) |
| `--max-steps <n>` | `RUNE_MAX_STEPS` | Default `50` (`0` = unlimited) |
| `--token-budget <n>` | `RUNE_TOKEN_BUDGET` | Default unlimited (`0` = unlimited) |
| `--timeout-secs <n>` | `RUNE_TIMEOUT_SECS` | Per-command timeout; default `30` (`0` = unlimited) |
| `--json` | `RUNE_JSON_OUTPUT` | Machine-readable output |
| `--trace <dir>` | `RUNE_TRACE` | Write redacted JSON traces |
| `--log-level <lvl>` | `RUNE_LOG_LEVEL` | `trace`, `debug`, `info`, `warn`, `error` |
| `--thinking <level>` | `RUNE_THINKING` | `off`, `low`, `medium`, `high`, `xhigh` |
| `--skills-dir <path>` | `RUNE_SKILLS_DIR` | Directory containing `SKILL.md` bundles |
| `--skills a,b` | `RUNE_SKILLS` | Preload only named skills |
| `--system-prompt <text>` | `RUNE_SYSTEM_PROMPT` | Override default system prompt |
| `--openrouter-zdr` | `RUNE_OPENROUTER_ZDR` | OpenRouter Zero Data Retention model filtering |
| `--no-agents-md` | `RUNE_NO_AGENTS_MD` | Do not load `./AGENTS.md` from CWD |

Additional environment-only overrides: `RUNE_POLICY_MODE` (legacy), `RUNE_CONTEXT_WINDOW`, `RUNE_COMPACT_THRESHOLD`, `RUNE_COMPACT_TOKEN_LIMIT`, `RUNE_COMPACT_KEEP_LAST`, `RUNE_MONTHLY_BUDGET`.

## Providers & Key Auto-Detection

| Prefix / Config | Provider |
|-----------------|----------|
| `ghu_...` / `ghp_...` | GitHub Copilot (auto token refresh) |
| `AIza...` | Google Gemini (native API format) |
| `sk-or-...` | OpenRouter |
| `sk-...` or custom `base_url` | OpenAI / OpenAI-compatible (Ollama, vLLM, etc.) |

## `[[mcp]]` Client Fields

| Field | Default | Description |
|-------|---------|-------------|
| `name` | *(required)* | Unique identifier shown in `/tools` and `/mcps` |
| `command` | *(required)* | Executable resolved via `PATH` |
| `args` | `[]` | Arguments passed to the server |
| `env` | `{}` | Extra environment variables (`[mcp.env]`) |
| `timeout_secs` | `30` | Per-call timeout (`0` = no timeout) |
| `required` | `false` | Fail startup if the server cannot connect |

> `[[mcp]]` configures Rune as an **MCP client**. The built-in MCP server endpoint (`/mcp`) exposed by `rune notes` is configured separately under `[notes]`.
