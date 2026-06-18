//! Binary entry point and CLI dispatch — the ONLY place the two run modes
//! diverge.
//!
//! Usage:
//! - `risp`            — start an interactive REPL.
//! - `risp PATH.lisp`  — read and evaluate a file.
//! - `risp -e EXPR`    — evaluate a one-off expression and print its value.

use std::process::ExitCode;

use risp::error::RispError;
use risp::{repl, runner};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    let result: Result<(), RispError> = match args.as_slice() {
        // No arguments: interactive REPL.
        [] => repl::run(),
        // `-e EXPR`: evaluate one expression.
        [flag, expr] if flag == "-e" => runner::run_str(expr),
        // `--vm PATH`: run a file on the experimental bytecode VM fast path.
        [flag, path] if flag == "--vm" => risp::vm::run_file(path),
        // `--jit PATH`: run a file on the bytecode VM with the Cranelift JIT
        // accelerating integer functions (requires `--features jit`).
        #[cfg(feature = "jit")]
        [flag, path] if flag == "--jit" => risp::jit::run_file(path),
        // A single path argument: run the file.
        [path] if !path.starts_with('-') => runner::run_file(path),
        // Anything else is a usage error.
        _ => {
            let jit = if cfg!(feature = "jit") {
                " | risp --jit PATH"
            } else {
                ""
            };
            eprintln!("usage: risp [PATH.lisp] | risp -e EXPR | risp --vm PATH{jit} | risp");
            return ExitCode::from(2);
        }
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
