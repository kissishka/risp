//! Single source of truth for the error model.
//!
//! Every user-facing failure in `risp` is a recoverable [`RispError`] carried
//! via [`RispResult`]. The core never panics on user input; panics are reserved
//! for genuine interpreter-internal invariant bugs.

use std::fmt;

use crate::value::Value;

/// The one typed error enum threaded through every interpreter stage.
///
/// Variants are grouped by the stage that produces them (reader vs. eval) so the
/// failing stage is obvious during debugging.
#[derive(Debug, Clone)]
pub enum RispError {
    // --- reader stage ---
    /// An opening `(` (or quote) with no matching close; the REPL uses this to
    /// request more input.
    UnexpectedEof,
    /// A stray `)` with no matching open.
    UnexpectedClose,
    /// A string literal with no closing quote.
    UnterminatedString,
    /// A number-like lexeme that failed to parse (e.g. `1.2.3`).
    InvalidNumber(String),
    /// A malformed dotted list: a `.` not followed by exactly one tail form and
    /// a closing `)`, e.g. `(a . b c)` or `(a . )`.
    BadDottedList,

    // --- eval stage ---
    /// A symbol was referenced but is not bound anywhere in scope.
    UnboundSymbol(String),
    /// The head of a call form is not a callable value (e.g. `(1 2 3)`).
    NotCallable(String),
    /// A function or special form received the wrong number of arguments.
    Arity {
        /// Name of the offending function/form.
        name: String,
        /// Human description of what was expected, e.g. `"2"` or `"at least 1"`.
        expected: String,
        /// How many arguments were actually supplied.
        got: usize,
    },
    /// An operation received an argument of the wrong type.
    TypeError {
        /// Name of the operation.
        op: &'static str,
        /// Human description of the expected type.
        expected: &'static str,
        /// Type name of the value actually supplied.
        got: String,
    },
    /// A special form was malformed (bad `let`/`cond`/`lambda` shape, ...).
    BadSpecialForm {
        /// Name of the special form.
        form: &'static str,
        /// Human description of what was wrong.
        msg: String,
    },
    /// Division (or modulo) by zero.
    DivisionByZero,
    /// Raised by the `(error "msg")` builtin so Lisp code can signal failure.
    Custom(String),
}

impl RispError {
    /// Build a [`RispError::TypeError`] from the offending [`Value`], filling in
    /// its `type_name` automatically.
    pub fn type_error(op: &'static str, expected: &'static str, got: &Value) -> RispError {
        RispError::TypeError {
            op,
            expected,
            got: got.type_name().to_string(),
        }
    }

    /// Build a [`RispError::Arity`] error from terse arguments.
    pub fn arity(name: impl Into<String>, expected: impl Into<String>, got: usize) -> RispError {
        RispError::Arity {
            name: name.into(),
            expected: expected.into(),
            got,
        }
    }

    /// Build a [`RispError::BadSpecialForm`] error.
    pub fn bad_form(form: &'static str, msg: impl Into<String>) -> RispError {
        RispError::BadSpecialForm {
            form,
            msg: msg.into(),
        }
    }
}

impl fmt::Display for RispError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RispError::UnexpectedEof => write!(f, "unexpected end of input"),
            RispError::UnexpectedClose => write!(f, "unexpected ')'"),
            RispError::UnterminatedString => write!(f, "unterminated string literal"),
            RispError::InvalidNumber(s) => write!(f, "invalid number: {s}"),
            RispError::BadDottedList => {
                write!(f, "malformed dotted list: expected one tail form then ')'")
            }
            RispError::UnboundSymbol(s) => write!(f, "unbound symbol: {s}"),
            RispError::NotCallable(s) => write!(f, "not callable: {s}"),
            RispError::Arity {
                name,
                expected,
                got,
            } => write!(f, "arity error: {name} expected {expected}, got {got}"),
            RispError::TypeError { op, expected, got } => {
                write!(f, "{op} expected {expected}, got {got}")
            }
            RispError::BadSpecialForm { form, msg } => {
                write!(f, "bad special form ({form}): {msg}")
            }
            RispError::DivisionByZero => write!(f, "division by zero"),
            RispError::Custom(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for RispError {}

/// The result type threaded through the interpreter: a [`Value`] or a
/// [`RispError`].
pub type RispResult = Result<Value, RispError>;
