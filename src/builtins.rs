//! The curated, std-only core library of native functions plus their
//! registration into the global environment.
//!
//! Each builtin is a plain `fn(&[Value]) -> RispResult`, registered in one flat
//! table ([`install`]). Higher-order builtins (`map`/`filter`/`fold`) re-enter
//! [`crate::eval::apply`] and [`crate::eval::force`] so they interoperate with
//! both closures and builtins.

use std::io::Write;
use std::rc::Rc;

use crate::env::Env;
use crate::error::{RispError, RispResult};
use crate::value::{Builtin, Value, risp_eq, risp_equal};

/// The native function signature shared by every builtin.
type BuiltinFn = fn(&[Value]) -> RispResult;

/// Register every builtin into the global frame.
pub fn install(global: &Env) {
    let mut g = global.borrow_mut();
    for &(name, func) in builtin_entries() {
        g.define(
            Rc::from(name),
            Value::Builtin(Rc::new(Builtin { name, func })),
        );
    }
}

/// The native builtin table, shared by the tree-walker [`install`] and the
/// bytecode VM (which installs them as globals). Each entry is `(name, fn)`.
pub fn builtin_entries() -> &'static [(&'static str, BuiltinFn)] {
    &[
        // arithmetic
        ("+", b_add),
        ("-", b_sub),
        ("*", b_mul),
        ("/", b_div),
        // comparison
        ("=", b_num_eq),
        ("<", b_lt),
        (">", b_gt),
        ("<=", b_le),
        (">=", b_ge),
        // list ops
        ("cons", b_cons),
        ("car", b_car),
        ("cdr", b_cdr),
        ("list", b_list),
        ("length", b_length),
        ("append", b_append),
        ("reverse", b_reverse),
        // predicates / logic
        ("not", b_not),
        ("eq?", b_eq),
        ("equal?", b_equal),
        ("null?", b_null),
        ("pair?", b_pair),
        ("list?", b_listp),
        ("number?", b_numberp),
        ("integer?", b_integerp),
        ("float?", b_floatp),
        ("symbol?", b_symbolp),
        ("string?", b_stringp),
        ("bool?", b_boolp),
        ("procedure?", b_procedurep),
        // I/O
        ("print", b_print),
        ("display", b_display),
        ("newline", b_newline),
        // util
        ("error", b_error),
        ("gensym", b_gensym),
    ]
}

// --- helpers ---------------------------------------------------------------

/// Assert an exact argument count.
fn check_arity(name: &'static str, args: &[Value], expected: usize) -> Result<(), RispError> {
    if args.len() != expected {
        return Err(RispError::arity(name, expected.to_string(), args.len()));
    }
    Ok(())
}

/// A numeric value: either an exact int or a float, used during folding.
#[derive(Clone, Copy)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn as_f64(self) -> f64 {
        match self {
            Num::Int(n) => n as f64,
            Num::Float(x) => x,
        }
    }

    fn into_value(self) -> Value {
        match self {
            Num::Int(n) => Value::Int(n),
            Num::Float(x) => Value::Float(x),
        }
    }
}

/// Coerce a [`Value`] to a [`Num`], or raise a [`RispError::TypeError`].
fn as_num(op: &'static str, v: &Value) -> Result<Num, RispError> {
    match v {
        Value::Int(n) => Ok(Num::Int(*n)),
        Value::Float(x) => Ok(Num::Float(*x)),
        other => Err(RispError::type_error(op, "number", other)),
    }
}

/// Fold a numeric binary op across `args` starting from `acc`, preserving Int
/// when both operands are Int and promoting to Float otherwise.
fn fold_numeric(
    op: &'static str,
    acc: Num,
    rest: &[Value],
    int_op: fn(i64, i64) -> Result<i64, RispError>,
    float_op: fn(f64, f64) -> f64,
) -> Result<Num, RispError> {
    let mut acc = acc;
    for v in rest {
        let n = as_num(op, v)?;
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) => Num::Int(int_op(a, b)?),
            (a, b) => Num::Float(float_op(a.as_f64(), b.as_f64())),
        };
    }
    Ok(acc)
}

// --- arithmetic ------------------------------------------------------------

/// The error raised when an exact integer operation overflows `i64`.
fn overflow() -> RispError {
    RispError::Custom("integer overflow".into())
}

pub(crate) fn b_add(args: &[Value]) -> RispResult {
    let acc = fold_numeric(
        "+",
        Num::Int(0),
        args,
        |a, b| a.checked_add(b).ok_or_else(overflow),
        |a, b| a + b,
    )?;
    Ok(acc.into_value())
}

pub(crate) fn b_sub(args: &[Value]) -> RispResult {
    if args.is_empty() {
        return Err(RispError::arity("-", "at least 1", 0));
    }
    let first = as_num("-", &args[0])?;
    if args.len() == 1 {
        // Unary negation.
        return Ok(match first {
            Num::Int(n) => Value::Int(n.checked_neg().ok_or_else(overflow)?),
            Num::Float(x) => Value::Float(-x),
        });
    }
    let acc = fold_numeric(
        "-",
        first,
        &args[1..],
        |a, b| a.checked_sub(b).ok_or_else(overflow),
        |a, b| a - b,
    )?;
    Ok(acc.into_value())
}

pub(crate) fn b_mul(args: &[Value]) -> RispResult {
    let acc = fold_numeric(
        "*",
        Num::Int(1),
        args,
        |a, b| a.checked_mul(b).ok_or_else(overflow),
        |a, b| a * b,
    )?;
    Ok(acc.into_value())
}

fn b_div(args: &[Value]) -> RispResult {
    if args.is_empty() {
        return Err(RispError::arity("/", "at least 1", 0));
    }

    // (/ x) => 1/x as a float.
    if args.len() == 1 {
        let x = as_num("/", &args[0])?.as_f64();
        if x == 0.0 {
            return Err(RispError::DivisionByZero);
        }
        return Ok(Value::Float(1.0 / x));
    }

    let mut acc = as_num("/", &args[0])?;
    for v in &args[1..] {
        let n = as_num("/", v)?;
        acc = match (acc, n) {
            (Num::Int(a), Num::Int(b)) => {
                if b == 0 {
                    return Err(RispError::DivisionByZero);
                }
                // Guard against i64::MIN / -1, which overflows (and panics for
                // the remainder). Fall back to a Float in that one case so we
                // never abort the process on user input.
                match (a.checked_rem(b), a.checked_div(b)) {
                    (Some(0), Some(q)) => Num::Int(q),
                    // Non-zero remainder OR overflow (i64::MIN / -1): promote to
                    // Float so we never silently truncate or abort the process.
                    _ => Num::Float(a as f64 / b as f64),
                }
            }
            (a, b) => {
                let d = b.as_f64();
                if d == 0.0 {
                    return Err(RispError::DivisionByZero);
                }
                Num::Float(a.as_f64() / d)
            }
        };
    }
    Ok(acc.into_value())
}

// --- comparison ------------------------------------------------------------

/// The result of comparing two numbers, as a total ordering that is well-defined
/// for the int/int, int/float, and float/float cases without losing i64
/// precision when both operands are integers.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Cmp {
    Less,
    Equal,
    Greater,
    /// At least one operand was a NaN: the pair is unordered.
    Unordered,
}

/// Compare two [`Num`]s. Int/Int pairs are compared exactly as `i64`; any pair
/// involving a `Float` is compared as `f64` (with NaN reported as `Unordered`).
fn num_cmp(a: Num, b: Num) -> Cmp {
    match (a, b) {
        (Num::Int(x), Num::Int(y)) => match x.cmp(&y) {
            std::cmp::Ordering::Less => Cmp::Less,
            std::cmp::Ordering::Equal => Cmp::Equal,
            std::cmp::Ordering::Greater => Cmp::Greater,
        },
        (x, y) => match x.as_f64().partial_cmp(&y.as_f64()) {
            Some(std::cmp::Ordering::Less) => Cmp::Less,
            Some(std::cmp::Ordering::Equal) => Cmp::Equal,
            Some(std::cmp::Ordering::Greater) => Cmp::Greater,
            None => Cmp::Unordered,
        },
    }
}

/// Apply a chained numeric comparison: every adjacent pair must satisfy `pred`.
/// Int/Int pairs compare with full `i64` precision (no lossy `f64` coercion).
fn compare_chain(op: &'static str, args: &[Value], pred: fn(Cmp) -> bool) -> RispResult {
    if args.len() < 2 {
        // A chain of fewer than two elements is vacuously true, but we still
        // validate that any provided arg is numeric.
        for v in args {
            as_num(op, v)?;
        }
        return Ok(Value::Bool(true));
    }
    let mut prev = as_num(op, &args[0])?;
    for v in &args[1..] {
        let cur = as_num(op, v)?;
        if !pred(num_cmp(prev, cur)) {
            return Ok(Value::Bool(false));
        }
        prev = cur;
    }
    Ok(Value::Bool(true))
}

pub(crate) fn b_num_eq(args: &[Value]) -> RispResult {
    compare_chain("=", args, |c| c == Cmp::Equal)
}
pub(crate) fn b_lt(args: &[Value]) -> RispResult {
    compare_chain("<", args, |c| c == Cmp::Less)
}
pub(crate) fn b_gt(args: &[Value]) -> RispResult {
    compare_chain(">", args, |c| c == Cmp::Greater)
}
pub(crate) fn b_le(args: &[Value]) -> RispResult {
    compare_chain("<=", args, |c| matches!(c, Cmp::Less | Cmp::Equal))
}
pub(crate) fn b_ge(args: &[Value]) -> RispResult {
    compare_chain(">=", args, |c| matches!(c, Cmp::Greater | Cmp::Equal))
}

// --- list ops --------------------------------------------------------------

fn b_cons(args: &[Value]) -> RispResult {
    check_arity("cons", args, 2)?;
    // The cdr may be ANY value: `(cons 1 '(2 3))` is the proper list `(1 2 3)`,
    // and `(cons 1 2)` is the dotted pair `(1 . 2)`. O(1) — one cell allocated.
    Ok(Value::cons(args[0].clone(), args[1].clone()))
}

fn b_car(args: &[Value]) -> RispResult {
    check_arity("car", args, 1)?;
    match &args[0] {
        Value::Pair(p) => Ok(p.car.clone()),
        other => Err(RispError::type_error("car", "pair", other)),
    }
}

fn b_cdr(args: &[Value]) -> RispResult {
    check_arity("cdr", args, 1)?;
    match &args[0] {
        Value::Pair(p) => Ok(p.cdr.clone()),
        other => Err(RispError::type_error("cdr", "pair", other)),
    }
}

fn b_list(args: &[Value]) -> RispResult {
    Ok(Value::list(args.to_vec()))
}

fn b_length(args: &[Value]) -> RispResult {
    check_arity("length", args, 1)?;
    let items = args[0]
        .list_vec()
        .map_err(|_| RispError::type_error("length", "list", &args[0]))?;
    Ok(Value::Int(items.len() as i64))
}

fn b_append(args: &[Value]) -> RispResult {
    // Scheme semantics: every argument but the LAST must be a proper list; the
    // last argument becomes the tail verbatim, so `(append '(1) 2)` is `(1 . 2)`.
    if args.is_empty() {
        return Ok(Value::Nil);
    }
    let last = args.len() - 1;
    let mut out = Vec::new();
    for v in &args[..last] {
        let items = v
            .list_vec()
            .map_err(|_| RispError::type_error("append", "list", v))?;
        out.extend(items);
    }
    Ok(Value::list_with_tail(out, args[last].clone()))
}

fn b_reverse(args: &[Value]) -> RispResult {
    check_arity("reverse", args, 1)?;
    let mut items = args[0]
        .list_vec()
        .map_err(|_| RispError::type_error("reverse", "list", &args[0]))?;
    items.reverse();
    Ok(Value::list(items))
}

// `map`, `filter`, and `fold` are defined in the risp prelude (see
// `prelude.lisp`), not as native builtins, so recursion routed through them
// stays on the evaluator's heap frame-stack instead of the Rust call stack.

// --- predicates / logic ----------------------------------------------------

fn b_not(args: &[Value]) -> RispResult {
    check_arity("not", args, 1)?;
    Ok(Value::Bool(!args[0].is_truthy()))
}

fn b_eq(args: &[Value]) -> RispResult {
    check_arity("eq?", args, 2)?;
    Ok(Value::Bool(risp_eq(&args[0], &args[1])))
}

fn b_equal(args: &[Value]) -> RispResult {
    check_arity("equal?", args, 2)?;
    Ok(Value::Bool(risp_equal(&args[0], &args[1])))
}

fn b_null(args: &[Value]) -> RispResult {
    check_arity("null?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Nil)))
}

fn b_pair(args: &[Value]) -> RispResult {
    check_arity("pair?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Pair(_))))
}

fn b_listp(args: &[Value]) -> RispResult {
    check_arity("list?", args, 1)?;
    // A proper list only: `Nil`, or a pair chain ending in `Nil`. A dotted pair
    // like `(1 . 2)` is a `pair?` but not a `list?`.
    Ok(Value::Bool(args[0].is_proper_list()))
}

fn b_numberp(args: &[Value]) -> RispResult {
    check_arity("number?", args, 1)?;
    Ok(Value::Bool(matches!(
        args[0],
        Value::Int(_) | Value::Float(_)
    )))
}

fn b_integerp(args: &[Value]) -> RispResult {
    check_arity("integer?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Int(_))))
}

fn b_floatp(args: &[Value]) -> RispResult {
    check_arity("float?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Float(_))))
}

fn b_symbolp(args: &[Value]) -> RispResult {
    check_arity("symbol?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Symbol(_))))
}

fn b_stringp(args: &[Value]) -> RispResult {
    check_arity("string?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Str(_))))
}

fn b_boolp(args: &[Value]) -> RispResult {
    check_arity("bool?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Bool(_))))
}

fn b_procedurep(args: &[Value]) -> RispResult {
    check_arity("procedure?", args, 1)?;
    Ok(Value::Bool(matches!(
        args[0],
        Value::Builtin(_) | Value::Closure(_) | Value::Compiled(_)
    )))
}

// --- I/O -------------------------------------------------------------------

fn b_print(args: &[Value]) -> RispResult {
    check_arity("print", args, 1)?;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    // Ignore write errors to a closed pipe rather than panicking.
    let _ = writeln!(lock, "{}", args[0]);
    Ok(Value::Nil)
}

fn b_display(args: &[Value]) -> RispResult {
    check_arity("display", args, 1)?;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = write!(lock, "{}", args[0].display_str());
    let _ = lock.flush();
    Ok(Value::Nil)
}

fn b_newline(args: &[Value]) -> RispResult {
    check_arity("newline", args, 0)?;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    let _ = writeln!(lock);
    Ok(Value::Nil)
}

// --- util ------------------------------------------------------------------

fn b_error(args: &[Value]) -> RispResult {
    check_arity("error", args, 1)?;
    Err(RispError::Custom(args[0].display_str()))
}

thread_local! {
    /// Monotonic source of fresh `gensym` ids (single-threaded interpreter).
    static GENSYM_COUNTER: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// `(gensym)` / `(gensym prefix)` — return a fresh symbol that is distinct from
/// every other symbol, including every other gensym. The printed name contains a
/// space, which the reader can never produce in a symbol, so a gensym can never
/// collide with a source identifier; the monotonic counter keeps gensyms distinct
/// from one another. This is the tool for writing capture-safe (hygienic) macros.
fn b_gensym(args: &[Value]) -> RispResult {
    if args.len() > 1 {
        return Err(RispError::arity("gensym", "0 or 1", args.len()));
    }
    let prefix = match args.first() {
        None => "g".to_string(),
        Some(Value::Str(s)) => s.to_string(),
        Some(Value::Symbol(s)) => s.to_string(),
        Some(other) => return Err(RispError::type_error("gensym", "string or symbol", other)),
    };
    let n = GENSYM_COUNTER.with(|c| {
        let v = c.get();
        c.set(v.wrapping_add(1));
        v
    });
    Ok(Value::Symbol(Rc::from(format!("{{{prefix} {n}}}"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interp::Interpreter;

    fn ev(src: &str) -> String {
        let interp = Interpreter::new();
        interp.eval_str(src).unwrap().to_string()
    }

    fn er(src: &str) -> RispError {
        let interp = Interpreter::new();
        interp.eval_str(src).unwrap_err()
    }

    #[test]
    fn promotion_and_identity() {
        assert_eq!(ev("(+ 1 2)"), "3");
        assert_eq!(ev("(+ 1 2.0)"), "3.0");
        assert_eq!(ev("(+)"), "0");
        assert_eq!(ev("(*)"), "1");
        assert_eq!(ev("(- 5)"), "-5");
    }

    #[test]
    fn division() {
        assert_eq!(ev("(/ 6 3)"), "2");
        assert_eq!(ev("(/ 1 2)"), "0.5");
        assert!(matches!(er("(/ 1 0)"), RispError::DivisionByZero));
    }

    #[test]
    fn comparison_chaining() {
        assert_eq!(ev("(< 1 2 3)"), "#t");
        assert_eq!(ev("(< 1 3 2)"), "#f");
        assert_eq!(ev("(= 2 2 2)"), "#t");
    }

    #[test]
    fn arity_and_type_errors() {
        assert!(matches!(er("(car)"), RispError::Arity { .. }));
        assert!(matches!(er("(car 5)"), RispError::TypeError { .. }));
        assert!(matches!(er("(+ 1 \"x\")"), RispError::TypeError { .. }));
    }

    #[test]
    fn car_of_empty_is_type_error() {
        assert!(matches!(er("(car '())"), RispError::TypeError { .. }));
    }

    #[test]
    fn cons_car_cdr_round_trip() {
        assert_eq!(ev("(car (cons 1 '(2 3)))"), "1");
        assert_eq!(ev("(cdr (cons 1 '(2 3)))"), "(2 3)");
    }

    #[test]
    fn map_over_lambda_and_builtin() {
        assert_eq!(ev("(map (lambda (x) (* x x)) '(1 2 3))"), "(1 4 9)");
        assert_eq!(ev("(map not '(#t nil))"), "(#f #t)");
    }
}
