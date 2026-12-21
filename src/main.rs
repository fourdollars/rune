#![allow(dead_code, unused_imports, unused_variables)]
#![allow(clippy::all)]
use std::env;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

mod agent;
mod cli;
mod concourse;
mod config;
mod embedding;
mod loop_engine;
mod markdown_store;
mod mcp;
mod notes_auth;
mod precommands;
mod provider;
mod sandbox;
#[cfg(feature = "notes")]
mod serve;
mod setup;
mod skills;
mod tools;
mod trace;
#[cfg(feature = "tui")]
mod tui;
#[cfg(feature = "vim")]
mod vim;
mod workspace;

use tracing_subscriber::EnvFilter;

fn init_help_text() -> &'static str {
    "Usage: rune init [OPTIONS]

Run the interactive setup wizard to create or update rune.toml.

Options:
  -c, --config <path/rune.toml>  Path to rune.toml config file [env: RUNE_CONFIG]
  -h, --help                     Print help
"
}

fn notes_help_text_with_line(has_line: bool) -> String {
    let mut text = String::from(
        "Usage: rune notes [OPTIONS]

Start the embedded Rune Notes HTTP server (web UI, REST API, SSE, and MCP endpoint).

Options:
  -c, --config <path/rune.toml>  Path to rune.toml config file [env: RUNE_CONFIG]
  -b, --bind <addr>              Bind IP address [default: 127.0.0.1]
  -p, --port <port>              Listen port [default: 9527]
  -H, --mount-home [<PATH>]      Mount folder over HOME with RW access (defaults to CWD if omitted)
  -M, --mount-rw [<PATH>]        Mount path(s) or file(s) as Read-Write (defaults to CWD, repeatable)
  -m, --mount-ro [<PATH>]        Mount path(s) or file(s) as Read-Only (defaults to CWD, repeatable)
  -h, --help                     Print help

Config precedence:
  CLI flags > env vars (RUNE_CONFIG) > [notes] in rune.toml > defaults
",
    );
    if has_line {
        text.push_str("\nLINE Bot webhook support enabled (/webhook/line/{nickname}).\n");
    }
    text
}

fn notes_help_text() -> String {
    notes_help_text_with_line(cfg!(feature = "line"))
}

fn main() {
    provider::init_crypto_provider();
    // Internal sandbox subcommands — synchronous, must run before tokio.
    // These exec() into the child process and never return.
    let args: Vec<String> = env::args().collect();
    if args.len() > 1 {
        match args[1].as_str() {
            "_landlock" => {
                sandbox::landlock::run();
                unreachable!();
            }
            "_seccomp" => {
                sandbox::seccomp::run();
                unreachable!();
            }
            "_net-guard" => {
                sandbox::net_guard::run();
                unreachable!();
            }
            "vim" => {
                #[cfg(feature = "vim")]
                {
                    if let Err(e) = vim::handle_vim_cli(&args) {
                        eprintln!("{}", e);
                        std::process::exit(1);
                    }
                    return;
                }
                #[cfg(not(feature = "vim"))]
                {
                    eprintln!(
                        "Error: rune was built without '--features vim'. Rebuild with '--features vim'."
                    );
                    std::process::exit(1);
                }
            }
            _ => {}
        }
    }

    // Enter async runtime for everything else
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async_main());
}

async fn async_main() {
    // Check for subcommands BEFORE clap parses args
    let args: Vec<String> = env::args().collect();

    if args.len() > 1 && args[1] == "init" {
        if config::loader::wants_help(&args[2..]) {
            print!("{}", init_help_text());
            return;
        }
        // Extract --config / -c from remaining args for init
        let config_override = args
            .iter()
            .enumerate()
            .find_map(|(i, a)| {
                if (a == "--config" || a == "-c") && i + 1 < args.len() {
                    Some(args[i + 1].clone())
                } else if let Some(val) = a.strip_prefix("--config=") {
                    Some(val.to_string())
                } else {
                    None
                }
            })
            .or_else(|| env::var("RUNE_CONFIG").ok());
        setup::run_setup(config_override).await;
        return;
    }

    // Handle `rune tui` subcommand
    if args.len() > 1 && args[1] == "tui" {
        #[cfg(feature = "tui")]
        {
            if let Err(e) = tui::run_cli(&args[2..]).await {
                eprintln!("rune tui error: {}", e);
                std::process::exit(1);
            }
            return;
        }
        #[cfg(not(feature = "tui"))]
        {
            eprintln!(
                "Error: rune was built without '--features tui'. Rebuild with '--features tui'."
            );
            std::process::exit(1);
        }
    }

    // Handle `rune notes` subcommand
    if args.len() > 1 && args[1] == "notes" {
        #[cfg(feature = "notes")]
        {
            if config::loader::wants_help(&args[2..]) {
                print!("{}", notes_help_text());
                return;
            }
            let config_path = args.iter().enumerate().find_map(|(i, a)| {
                if (a == "--config" || a == "-c") && i + 1 < args.len() {
                    Some(args[i + 1].as_str())
                } else {
                    None
                }
            });
            let resolved_config_path = config_path
                .map(std::path::PathBuf::from)
                .or_else(|| env::var("RUNE_CONFIG").ok().map(std::path::PathBuf::from))
                .unwrap_or_else(|| config::data_dir().join("rune.toml"));
            let mut cfg = config::load_without_clap_path(Some(resolved_config_path.as_path()))
                .unwrap_or_else(|e| {
                    eprintln!("warning: config load failed: {}", e);
                    config::RuneConfig::default()
                });

            tracing_subscriber::fmt()
                .with_env_filter(
                    EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| EnvFilter::new(&cfg.log_level)),
                )
                .with_target(false)
                .init();

            // Parse notes-specific args
            // Priority: CLI flags > env vars > [serve] section in rune.toml
            let notes_cfg = &cfg.notes;
            let mut opts = serve::NotesOptions {
                port: notes_cfg.port.unwrap_or(9527),
                bind: notes_cfg
                    .bind
                    .as_deref()
                    .and_then(|b| b.parse().ok())
                    .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
                config_path: resolved_config_path,
                mount_overrides: serve::MountOverrides::default(),
            };

            let mut mount_home: Option<String> = None;
            let mut mount_rw: Vec<String> = Vec::new();
            let mut mount_ro: Vec<String> = Vec::new();

            // CLI flags override config file
            let mut i = 2;
            while i < args.len() {
                match args[i].as_str() {
                    "--port" | "-p" => {
                        if i + 1 < args.len() {
                            opts.port = args[i + 1].parse().unwrap_or(9527);
                            i += 1;
                        }
                    }
                    "--bind" | "-b" => {
                        if i + 1 < args.len() {
                            opts.bind = args[i + 1]
                                .parse()
                                .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
                            i += 1;
                        }
                    }
                    "-H" | "--mount-home" => {
                        let path = if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                            i += 1;
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        mount_home = Some(path);
                    }
                    "-M" | "--mount-rw" => {
                        let path = if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                            i += 1;
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        mount_rw.push(path);
                    }
                    "-m" | "--mount-ro" => {
                        let path = if i + 1 < args.len() && !args[i + 1].starts_with('-') {
                            i += 1;
                            args[i].clone()
                        } else {
                            ".".to_string()
                        };
                        mount_ro.push(path);
                    }
                    _ => {}
                }
                i += 1;
            }

            config::apply_mount_flags(&mut cfg.policy, mount_home.as_deref(), &mount_rw, &mount_ro);
            opts.mount_overrides = serve::MountOverrides {
                mount_home,
                mount_rw,
                mount_ro,
            };

            serve::run(cfg, opts).await;
            return;
        }
        #[cfg(not(feature = "notes"))]
        {
            eprintln!("error: 'notes' feature is not enabled in this build.");
            eprintln!("To enable it, please compile with: cargo build --features notes");
            std::process::exit(1);
        }
    }

    // Detect Concourse CI mode BEFORE clap parses args (in/out receive positional args)
    let argv0 = env::args().next().unwrap_or_else(|| "rune".into());
    let prog_name = Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .unwrap_or(argv0.clone());

    match prog_name.as_str() {
        "check" => {
            concourse::run(concourse::ConcourseMode::Check).await;
            return;
        }
        "in" => {
            concourse::run(concourse::ConcourseMode::In).await;
            return;
        }
        "out" => {
            concourse::run(concourse::ConcourseMode::Out).await;
            return;
        }
        _ => {}
    }

    let cfg = config::load().unwrap_or_else(|e| {
        eprintln!("warning: config load failed: {}", e);
        config::RuneConfig::default()
    });

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&cfg.log_level)),
        )
        .with_target(false)
        .init();

    cli::run().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_init_help_text() {
        let help = init_help_text();
        assert!(help.contains("Usage: rune init [OPTIONS]"));
        assert!(help.contains("\n  -c, --config"));
        assert!(help.contains("\n  -h, --help"));
    }

    #[test]
    fn test_notes_help_text_line_feature() {
        let without_line = notes_help_text_with_line(false);
        assert!(without_line.contains("Usage: rune notes [OPTIONS]"));
        assert!(without_line.contains("\n  -b, --bind"));
        assert!(without_line.contains("\n  -p, --port"));
        assert!(without_line.contains("\n  -H, --mount-home"));
        assert!(!without_line.contains("LINE Bot webhook"));

        let with_line = notes_help_text_with_line(true);
        assert!(with_line.contains("LINE Bot webhook support enabled (/webhook/line/{nickname})."));
    }
}
