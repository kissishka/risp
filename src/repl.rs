//! Interactive read-eval-print loop with multi-line input and per-line error
//! recovery.
//!
//! Multi-line input is driven by the parser's own [`crate::error::RispError::UnexpectedEof`]
//! signal rather than a hand-rolled paren counter. The REPL never crashes or
//! exits on bad user input; the persistent global environment and all prior
//! definitions survive.

use std::io::{self, BufRead, Write};

use crate::error::RispError;
use crate::interp::Interpreter;
use crate::parser::{self, Prefix};
use crate::value::Value;

/// Run the interactive REPL. Returns `Ok(())` on EOF (Ctrl-D).
pub fn run() -> Result<(), RispError> {
    let interp = Interpreter::new();
    let stdin = io::stdin();
    let mut handle = stdin.lock();
    let mut buffer = String::new();

    loop {
        // Prompt: fresh form vs. continuation.
        let prompt = if buffer.is_empty() {
            "risp> "
        } else {
            "....> "
        };
        print_flush(prompt);

        // Read one line.
        let mut line = String::new();
        let n = match handle.read_line(&mut line) {
            Ok(n) => n,
            Err(e) => {
                // An I/O read failure on stdin: report and stop the loop.
                eprintln!("error: {e}");
                return Ok(());
            }
        };

        // EOF (zero-length read): print a trailing newline and exit cleanly.
        if n == 0 {
            println!();
            return Ok(());
        }

        buffer.push_str(&line);

        // Parse every complete form in the accumulated buffer.
        match parser::parse_prefix(&buffer) {
            // Blank / whitespace / comment-only line: re-prompt at the top
            // level instead of switching to the continuation prompt.
            Ok(Prefix::Empty) => {
                buffer.clear();
                continue;
            }
            // The buffer ends mid-form: keep buffering and read another line.
            Ok(Prefix::Incomplete(_)) => continue,
            // All forms complete: evaluate each in order, then reset.
            Ok(Prefix::Complete(forms)) => {
                buffer.clear();
                for form in &forms {
                    match interp.eval_form(form) {
                        Ok(Value::Nil) => {
                            // Suppress nil echo to keep side-effecting forms quiet.
                        }
                        Ok(v) => println!("{v}"),
                        Err(e) => eprintln!("error: {e}"),
                    }
                }
            }
            // Genuine parse error (e.g. stray `)`): report, reset, recover.
            Err(e) => {
                eprintln!("error: {e}");
                buffer.clear();
            }
        }
    }
}

/// Print `s` to stdout and flush immediately so prompts appear before reads.
fn print_flush(s: &str) {
    let stdout = io::stdout();
    let mut lock = stdout.lock();
    let _ = write!(lock, "{s}");
    let _ = lock.flush();
}
