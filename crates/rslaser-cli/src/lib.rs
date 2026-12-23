//! `rslaser-cli`: headless automation CLI with deterministic exit codes `0..6`
//! and `--json` envelope output. Zero motion-card or controller handles live here.

pub mod cli;

pub use cli::{
    Cli, CliEnvelope, CliOutput, Command, EXIT_CHECK, EXIT_FAILED, EXIT_INPUT, EXIT_OK,
    EXIT_OUTPUT, EXIT_REFUSED, EXIT_USAGE, PluginCommand, QueueCommand, parse_cli, run_cli,
    run_cli_parsed,
};
