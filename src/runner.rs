//! Non-interactive file/string execution: read-all, no echo, fail-fast.
//!
//! This is the deliberate contrast with the REPL: the whole input is read up
//! front, all top-level forms are parsed and evaluated in order, and the first
//! error propagates to `main` (which exits with code 1). Only explicit
//! `print`/`display`/`newline` produce output.

use crate::error::RispError;
use crate::interp::Interpreter;
use crate::value::Value;

/// Read and evaluate the `.lisp` file at `path`.
///
/// The final value is discarded; only explicit I/O builtins emit output.
pub fn run_file(path: &str) -> Result<(), RispError> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| RispError::Custom(format!("cannot read {path}: {e}")))?;
    let interp = Interpreter::new();
    interp.run_source(&src)?;
    Ok(())
}

/// Evaluate a source string (used by the `-e EXPR` flag).
///
/// Like [`run_file`] but prints the final non-`Nil` value to stdout.
pub fn run_str(src: &str) -> Result<(), RispError> {
    let interp = Interpreter::new();
    let result = interp.run_source(src)?;
    if !matches!(result, Value::Nil) {
        println!("{result}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Write `contents` to a uniquely named temp file and return its path.
    fn temp_lisp(contents: &str, tag: &str) -> std::path::PathBuf {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut path = std::env::temp_dir();
        path.push(format!("risp_test_{tag}_{nanos}.lisp"));
        std::fs::write(&path, contents).expect("write temp file");
        path
    }

    #[test]
    fn run_file_valid_program() {
        let path = temp_lisp("(def x 1)\n(+ x 2)\n", "valid");
        let result = run_file(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        assert!(result.is_ok(), "expected Ok, got {result:?}");
    }

    #[test]
    fn run_file_empty_is_ok() {
        let path = temp_lisp("   ; just a comment\n", "empty");
        let result = run_file(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        assert!(result.is_ok(), "empty file should be Ok, got {result:?}");
    }

    #[test]
    fn run_file_missing_path_is_custom_error() {
        let result = run_file("/nonexistent/risp/definitely/not/here.lisp");
        assert!(matches!(result, Err(RispError::Custom(_))));
    }

    #[test]
    fn run_file_propagates_eval_error() {
        let path = temp_lisp("(undefined-symbol)\n", "evalerr");
        let result = run_file(path.to_str().unwrap());
        let _ = std::fs::remove_file(&path);
        assert!(matches!(result, Err(RispError::UnboundSymbol(_))));
    }

    #[test]
    fn run_str_ok_for_value_and_nil() {
        // Both a value-producing and a Nil-producing expression succeed; the
        // difference is only whether anything is printed (side effect).
        assert!(run_str("(+ 1 2)").is_ok());
        assert!(run_str("(if #f 1)").is_ok());
    }
}
