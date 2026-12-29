pub mod accessible;
pub mod archive;
pub mod check;
pub mod cli;
pub mod commands;
pub mod error;
pub mod extension;
pub mod list;
pub mod non_archive;
pub mod sandbox;
pub mod utils;

use std::{env, path::PathBuf, sync::LazyLock};

use cli::CliArgs;

pub use self::error::{Error, FinalError, Result};
use self::utils::{
    QuestionAction, QuestionPolicy,
    logger::{shutdown_logger_and_wait, spawn_logger_thread},
};

const BUFFER_CAPACITY: usize = 1024 * 32;
pub const EXIT_FAILURE: i32 = libc::EXIT_FAILURE;

/// Read before any thread starts because reading it briefly sets it to 0
static UMASK: LazyLock<u32> = LazyLock::new(utils::read_umask);

/// Current directory, canonicalized for consistent path comparisons across platforms
static INITIAL_CURRENT_DIR: LazyLock<PathBuf> = LazyLock::new(|| {
    // Bail out cleanly rather than panicking if the CWD has been deleted or is unreadable
    let bail = |err: &dyn std::fmt::Display| -> ! {
        eprintln!("ouch: cannot read current directory: {err}");
        std::process::exit(EXIT_FAILURE);
    };
    let dir = env::current_dir().unwrap_or_else(|e| bail(&e));
    utils::canonicalize(&dir).unwrap_or_else(|e| bail(&e))
});

fn main() {
    force_lazy_locks_to_load();
    spawn_logger_thread();
    let result = run();
    shutdown_logger_and_wait();

    if let Err(err) = result {
        eprintln!("{err}");
        std::process::exit(EXIT_FAILURE);
    }
    // Skipped entries were reported as warnings but the run is still incomplete
    if utils::entry_failed() {
        std::process::exit(EXIT_FAILURE);
    }
}

fn run() -> Result<()> {
    let (args, skip_questions_positively, file_visibility_policy) = CliArgs::parse_and_validate_args()?;
    commands::run(args, skip_questions_positively, file_visibility_policy)
}

fn force_lazy_locks_to_load() {
    LazyLock::force(&UMASK);
    LazyLock::force(&INITIAL_CURRENT_DIR);
}
