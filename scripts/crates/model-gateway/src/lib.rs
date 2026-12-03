//! model-gateway: one JSON object in, one JSON object out, ported from the node
//! runner command by command. It carries the command line itself, `models`,
//! `usage`, `grant write`, `grant reserve`, `grant list`, `worktrees clean`, the three
//! workflow commands, `run`, read-only and writing, and `batch`, whose independent
//! delegations run in parallel.
//!
//! Real files, the clock and the environment sit behind the traits in `ports`;
//! the command line takes them from a `Runtime`, so tests replace any of them.

pub mod adapters;
pub mod advisor;
pub mod address;
pub mod allowlist;
pub mod availability;
pub mod batch;
pub mod batch_command;
pub mod budget;
pub mod cap_guard;
pub mod claude_accounts;
pub mod caps;
pub mod catalog;
pub mod chain;
pub mod chain_report;
pub mod check_confine;
pub mod check_toolchain;
pub mod chain_run;
pub mod chain_config;
pub mod client_confine;
pub mod client_run;
pub mod cli;
pub mod commands;
pub mod config;
pub mod config_parse;
pub mod effort;
pub mod effort_image;
pub mod employer;
pub mod error;
pub mod escalation;
pub mod escalation_run;
pub mod event_adapters;
pub mod expect;
pub mod extras;
pub mod git_remote;
pub mod grants;
pub mod free_fallback;
pub mod go_route;
pub mod harness;
pub mod health;
pub mod grant_guard;
pub mod grants_file;
pub mod gateway_mcp;
pub mod home_mcp;
pub mod inner_check;
pub mod json;
pub mod kept_file;
pub mod ladder;
pub mod kept_home;
pub mod launchers;
pub mod litellm_catalogue;
pub mod ledger;
pub mod ledger_file;
pub mod lock;
pub mod lsp;
pub mod locations;
pub mod model_facts;
pub mod matrix;
pub mod models;
pub mod network;
pub mod outputs;
pub mod quota;
pub mod plan;
pub mod policy;
pub mod profiles;
pub mod ports;
pub mod reserve;
pub mod proof;
pub mod repair;
pub mod retry_wait;
pub mod routing;
pub mod run;
pub mod run_command;
pub mod run_events;
pub mod run_failure;
pub mod run_cancel;
pub mod run_home;
pub mod run_index;
pub mod run_status;
pub mod sandbox;
pub mod sbx_clients;
pub mod sbx_images;
pub mod sbx_prune;
pub mod sbx_launch;
pub mod sbx_vibe;
pub mod sha256;
pub mod shell;
pub mod slots;
pub mod stall;
pub mod mcp;
pub mod mcp_spawn;
pub mod otlp;
pub mod status_cli;
pub mod tail;
pub mod sources;
pub mod state_file;
pub mod status;
pub mod text;
pub mod timestamps;
pub mod toml;
pub mod usage;
pub mod vibe_sign_in;
pub mod visibility;
pub mod workflows;
pub mod worktrees;
pub mod write_run;

use ports::Runtime;
use std::collections::HashMap;
use std::io::{IsTerminal, Write};

/// The shipped `defaults.json`, the one the node runner reads beside itself.
pub const SHIPPED_DEFAULTS: &str = include_str!("../../../../skills/workstation/model-gateway/defaults.json");

/// Critique's shipped routing, the one the node runner reads beside itself: the read-only proofs are matched against it.
pub const SHIPPED_ROUTING: &str = include_str!("../../../../skills/workstation/critique/routing.json");

/// The real runtime: the system's clock and files, the environment and the working directory.
pub fn default_runtime() -> Runtime {
    let cwd = std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
    let env = std::env::vars_os()
        .map(|(key, value)| (key.to_string_lossy().into_owned(), value.to_string_lossy().into_owned()))
        .collect::<HashMap<_, _>>();
    Runtime {
        clock: Box::new(adapters::clock::SystemClock),
        files: Box::new(adapters::fs::SystemFiles { cwd }),
        lock: ports::LockTimings::default(),
        process: Box::new(adapters::process::SystemProcess { env: env.clone() }),
        git: Box::new(adapters::git::SystemGit { env: env.clone(), timeout_ms: adapters::git::TIMEOUT_MS }),
        env,
        defaults: SHIPPED_DEFAULTS.to_string(),
        defaults_path: "defaults.json".to_string(),
        routing: crate::SHIPPED_ROUTING.to_string(),
    }
}

/// Runs the command line in `runtime` and writes its output; the exit code.
pub fn run_with(args: impl Iterator<Item = String>, runtime: &Runtime, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    run_argv(&args.collect::<Vec<String>>(), runtime, stdout, stderr)
}

/// `run_with` over the arguments already collected, so its branches are one function however the arguments came.
fn run_argv(argv: &[String], runtime: &Runtime, stdout: &mut dyn Write, stderr: &mut dyn Write) -> i32 {
    // `tail -f` prints as events come, so it writes to the streams itself.
    if argv.first().map(String::as_str) == Some("tail") {
        return tail::run(&argv[1..], runtime, stdout, stderr);
    }
    // `shell` gives the terminal to a client, so it reads whether it has one and writes to the streams itself.
    if argv.first().map(String::as_str) == Some("shell") {
        return shell::run(&argv[1..], runtime, std::io::stdin().is_terminal() && std::io::stdout().is_terminal(), stderr);
    }
    match argv.first().map(String::as_str) {
        Some("export") => return otlp::run(&argv[1..], runtime, stdout, stderr),
        _ => {}
    }
    let result = cli::run_cli(argv, runtime);
    let _ = stderr.write_all(result.stderr.as_bytes());
    let _ = stdout.write_all(result.stdout.as_bytes());
    result.exit_code
}

#[cfg(test)]
mod tests;
