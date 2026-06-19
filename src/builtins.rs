//! The curated, std-only core library of native functions plus their
//! registration into the global environment.
//!
//! Each builtin is a plain `fn(&[Value]) -> RispResult`, registered in one flat
//! table ([`install`]). Higher-order builtins (`map`/`filter`/`fold`) re-enter
//! [`crate::eval::apply`] and [`crate::eval::force`] so they interoperate with
//! both closures and builtins.

use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::rc::Rc;
use std::time::Duration;

use crate::env::Env;
use crate::error::{RispError, RispResult};
use crate::eval;
use crate::value::{Builtin, TcpKind, Value, risp_eq, risp_equal};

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
        // bytes
        ("bytes", b_bytes),
        ("bytes-length", b_bytes_length),
        ("bytes-ref", b_bytes_ref),
        ("subbytes", b_subbytes),
        ("bytes-concat", b_bytes_concat),
        ("bytes-index", b_bytes_index),
        ("bytes->string", b_bytes_to_string),
        ("string->bytes", b_string_to_bytes),
        ("bytes?", b_bytesp),
        // strings
        ("string-length", b_string_length),
        ("substring", b_substring),
        ("string-index", b_string_index),
        ("string-append", b_string_append),
        ("string->number", b_string_to_number),
        ("number->string", b_number_to_string),
        ("string-downcase", b_string_downcase),
        // net
        ("tcp-connect", b_tcp_connect),
        ("tcp-read", b_tcp_read),
        ("tcp-write", b_tcp_write),
        ("tcp-close", b_tcp_close),
        ("tcp-listen", b_tcp_listen),
        ("tcp-accept", b_tcp_accept),
        // net (production)
        ("tls-connect", b_tls_connect),
        ("tcp-set-timeout", b_tcp_set_timeout),
        ("tcp-local-port", b_tcp_local_port),
        ("tcp-read-until", b_tcp_read_until),
        ("tcp-read-exact", b_tcp_read_exact),
        // util
        ("error-guard", b_error_guard),
        ("url-encode", b_url_encode),
        ("url-decode", b_url_decode),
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

// --- bytes -----------------------------------------------------------------

/// Map a runtime/IO failure (connection refused, EOF on write, ...) to the same
/// general-error constructor the `error` builtin uses, so risp code can `error`
/// on it uniformly. ponytail: reuse `RispError::Custom` rather than a new variant.
fn io_error(op: &str, e: std::io::Error) -> RispError {
    RispError::Custom(format!("{op}: {e}"))
}

/// Borrow the `Rc<[u8]>` payload of a `Bytes`, or raise a type error.
fn as_bytes<'a>(op: &'static str, v: &'a Value) -> Result<&'a Rc<[u8]>, RispError> {
    match v {
        Value::Bytes(b) => Ok(b),
        other => Err(RispError::type_error(op, "bytes", other)),
    }
}

/// Borrow the `str` payload of a `Str`, or raise a type error.
fn as_str<'a>(op: &'static str, v: &'a Value) -> Result<&'a str, RispError> {
    match v {
        Value::Str(s) => Ok(s),
        other => Err(RispError::type_error(op, "string", other)),
    }
}

fn b_bytes(args: &[Value]) -> RispResult {
    // Variadic: each arg is an Int in 0..=255. Mainly for literals/tests.
    let mut buf = Vec::with_capacity(args.len());
    for a in args {
        let n = a.as_int().map_err(|_| RispError::type_error("bytes", "int", a))?;
        if !(0..=255).contains(&n) {
            return Err(RispError::type_error("bytes", "int in 0..=255", a));
        }
        buf.push(n as u8);
    }
    Ok(Value::Bytes(Rc::from(buf)))
}

fn b_bytes_length(args: &[Value]) -> RispResult {
    check_arity("bytes-length", args, 1)?;
    Ok(Value::Int(as_bytes("bytes-length", &args[0])?.len() as i64))
}

fn b_bytes_ref(args: &[Value]) -> RispResult {
    check_arity("bytes-ref", args, 2)?;
    let b = as_bytes("bytes-ref", &args[0])?;
    let i = args[1].as_int()?;
    if i < 0 || i as usize >= b.len() {
        return Err(RispError::type_error("bytes-ref", "index in range", &args[1]));
    }
    Ok(Value::Int(i64::from(b[i as usize])))
}

fn b_subbytes(args: &[Value]) -> RispResult {
    check_arity("subbytes", args, 3)?;
    let b = as_bytes("subbytes", &args[0])?;
    let start = args[1].as_int()?;
    let end = args[2].as_int()?;
    // Half-open, byte indices; bounds-checked (0 <= start <= end <= len).
    if start < 0 || end < start || end as usize > b.len() {
        return Err(RispError::type_error("subbytes", "valid start/end range", &args[0]));
    }
    Ok(Value::Bytes(Rc::from(&b[start as usize..end as usize])))
}

fn b_bytes_concat(args: &[Value]) -> RispResult {
    check_arity("bytes-concat", args, 1)?;
    // `lst` is a PROPER LIST of Bytes; concatenate in order. O(n) — this is the
    // socket read-loop's combiner.
    let items = args[0]
        .list_vec()
        .map_err(|_| RispError::type_error("bytes-concat", "list of bytes", &args[0]))?;
    let mut out = Vec::new();
    for v in &items {
        out.extend_from_slice(as_bytes("bytes-concat", v)?);
    }
    Ok(Value::Bytes(Rc::from(out)))
}

fn b_bytes_index(args: &[Value]) -> RispResult {
    check_arity("bytes-index", args, 2)?;
    let hay = as_bytes("bytes-index", &args[0])?;
    // `needle` may be Bytes OR String (a String is treated as its UTF-8 bytes).
    let needle: &[u8] = match &args[1] {
        Value::Bytes(b) => b,
        Value::Str(s) => s.as_bytes(),
        other => return Err(RispError::type_error("bytes-index", "bytes or string", other)),
    };
    // ponytail: naive O(n*m) scan — fine for header-sized data (finding \r\n\r\n).
    if needle.is_empty() {
        return Ok(Value::Int(0));
    }
    let idx = hay
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i as i64)
        .unwrap_or(-1);
    Ok(Value::Int(idx))
}

fn b_bytes_to_string(args: &[Value]) -> RispResult {
    check_arity("bytes->string", args, 1)?;
    let b = as_bytes("bytes->string", &args[0])?;
    Ok(Value::Str(Rc::from(String::from_utf8_lossy(b).as_ref())))
}

fn b_string_to_bytes(args: &[Value]) -> RispResult {
    check_arity("string->bytes", args, 1)?;
    let s = as_str("string->bytes", &args[0])?;
    Ok(Value::Bytes(Rc::from(s.as_bytes())))
}

fn b_bytesp(args: &[Value]) -> RispResult {
    check_arity("bytes?", args, 1)?;
    Ok(Value::Bool(matches!(args[0], Value::Bytes(_))))
}

// --- strings (char-indexed) ------------------------------------------------

fn b_string_length(args: &[Value]) -> RispResult {
    check_arity("string-length", args, 1)?;
    Ok(Value::Int(as_str("string-length", &args[0])?.chars().count() as i64))
}

fn b_substring(args: &[Value]) -> RispResult {
    check_arity("substring", args, 3)?;
    let s = as_str("substring", &args[0])?;
    let start = args[1].as_int()?;
    let end = args[2].as_int()?;
    let len = s.chars().count() as i64;
    // Half-open CHAR indices, bounds-checked.
    if start < 0 || end < start || end > len {
        return Err(RispError::type_error("substring", "valid start/end range", &args[0]));
    }
    let out: String = s
        .chars()
        .skip(start as usize)
        .take((end - start) as usize)
        .collect();
    Ok(Value::Str(Rc::from(out.as_str())))
}

fn b_string_index(args: &[Value]) -> RispResult {
    check_arity("string-index", args, 2)?;
    let s = as_str("string-index", &args[0])?;
    let needle = as_str("string-index", &args[1])?;
    // Find the first BYTE match, then convert to a CHAR index so the result is in
    // the same units as `substring`. ponytail: O(n*m) but fine for short strings.
    match s.find(needle) {
        Some(byte_off) => Ok(Value::Int(s[..byte_off].chars().count() as i64)),
        None => Ok(Value::Int(-1)),
    }
}

fn b_string_append(args: &[Value]) -> RispResult {
    // Variadic concat (>=0 args), all String.
    let mut out = String::new();
    for a in args {
        out.push_str(as_str("string-append", a)?);
    }
    Ok(Value::Str(Rc::from(out.as_str())))
}

fn b_string_to_number(args: &[Value]) -> RispResult {
    check_arity("string->number", args, 1)?;
    let s = as_str("string->number", &args[0])?;
    // Int if it parses as i64, else Float if it parses as f64, else Nil.
    if let Ok(n) = s.parse::<i64>() {
        Ok(Value::Int(n))
    } else if let Ok(x) = s.parse::<f64>() {
        Ok(Value::Float(x))
    } else {
        Ok(Value::Nil)
    }
}

fn b_number_to_string(args: &[Value]) -> RispResult {
    check_arity("number->string", args, 1)?;
    // Reuse the existing Display formatting so floats look like risp floats.
    match &args[0] {
        Value::Int(_) | Value::Float(_) => Ok(Value::Str(Rc::from(args[0].to_string().as_str()))),
        other => Err(RispError::type_error("number->string", "number", other)),
    }
}

fn b_string_downcase(args: &[Value]) -> RispResult {
    check_arity("string-downcase", args, 1)?;
    let s = as_str("string-downcase", &args[0])?;
    Ok(Value::Str(Rc::from(s.to_lowercase().as_str())))
}

// --- net -------------------------------------------------------------------

/// Borrow the `Rc<RefCell<TcpKind>>` inside a `Tcp`, or raise a type error.
fn as_tcp<'a>(op: &'static str, v: &'a Value) -> Result<&'a Rc<RefCell<TcpKind>>, RispError> {
    match v {
        Value::Tcp(t) => Ok(t),
        other => Err(RispError::type_error(op, "tcp", other)),
    }
}

/// View a borrowed [`TcpKind`] as a byte-stream (`Read` + `Write`), or raise a
/// type error for a listener. Plain streams (`&mut TcpStream` is `Read`/`Write`)
/// and TLS streams (`&mut StreamOwned`) both satisfy the trait objects.
fn kind_as_io<'a>(
    op: &'static str,
    k: &'a mut TcpKind,
) -> Result<&'a mut (dyn ReadWrite + 'a), RispError> {
    match k {
        TcpKind::Stream(s) => Ok(s),
        #[cfg(feature = "tls")]
        TcpKind::Tls(t) => Ok(&mut **t),
        TcpKind::Listener(_) => Err(RispError::type_error(op, "tcp stream", &Value::Nil)),
    }
}

/// The combined I/O trait used for stream dispatch over the different
/// [`TcpKind`] variants (a plain `TcpStream` and a rustls `StreamOwned` both
/// implement `Read` + `Write`).
trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

fn b_tcp_connect(args: &[Value]) -> RispResult {
    check_arity("tcp-connect", args, 2)?;
    let host = as_str("tcp-connect", &args[0])?;
    let port = args[1].as_int()?;
    let stream = connect_timeout("tcp-connect", host, port as u16)?;
    Ok(Value::Tcp(Rc::new(RefCell::new(TcpKind::Stream(stream)))))
}

/// PRODUCTION connect: resolve `(host, port)` to one or more socket addresses
/// and try each with a 30s connect-timeout, returning the first success. A 30s
/// default prevents an unreachable host from hanging the interpreter forever.
fn connect_timeout(op: &'static str, host: &str, port: u16) -> Result<TcpStream, RispError> {
    let addrs = (host, port)
        .to_socket_addrs()
        .map_err(|e| io_error(op, e))?;
    let timeout = Duration::from_secs(30);
    let mut last_err: Option<std::io::Error> = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(s) => return Ok(s),
            Err(e) => last_err = Some(e),
        }
    }
    Err(match last_err {
        Some(e) => io_error(op, e),
        None => RispError::Custom(format!("{op}: could not resolve {host}:{port}")),
    })
}

fn b_tcp_read(args: &[Value]) -> RispResult {
    check_arity("tcp-read", args, 2)?;
    let tcp = as_tcp("tcp-read", &args[0])?;
    let n = args[1].as_int()?;
    let n = n.max(0) as usize;
    // Read UP TO `n` bytes (one `read` call). Empty Bytes signals EOF.
    let mut buf = vec![0u8; n];
    let mut k = tcp.borrow_mut();
    let io = kind_as_io("tcp-read", &mut k)?;
    let got = io.read(&mut buf).map_err(|e| io_error("tcp-read", e))?;
    buf.truncate(got);
    Ok(Value::Bytes(Rc::from(buf)))
}

fn b_tcp_write(args: &[Value]) -> RispResult {
    check_arity("tcp-write", args, 2)?;
    let tcp = as_tcp("tcp-write", &args[0])?;
    let data = as_bytes("tcp-write", &args[1])?;
    let mut k = tcp.borrow_mut();
    let io = kind_as_io("tcp-write", &mut k)?;
    io.write_all(data).map_err(|e| io_error("tcp-write", e))?;
    Ok(Value::Int(data.len() as i64))
}

fn b_tcp_close(args: &[Value]) -> RispResult {
    check_arity("tcp-close", args, 1)?;
    let tcp = as_tcp("tcp-close", &args[0])?;
    let k = tcp.borrow_mut();
    // ponytail: ignore "not connected"/already-closed errors — close is idempotent.
    match &*k {
        TcpKind::Stream(s) => {
            let _ = s.shutdown(Shutdown::Both);
            Ok(Value::Nil)
        }
        #[cfg(feature = "tls")]
        TcpKind::Tls(t) => {
            let _ = t.sock.shutdown(Shutdown::Both);
            Ok(Value::Nil)
        }
        TcpKind::Listener(_) => Err(RispError::type_error("tcp-close", "tcp stream", &args[0])),
    }
}

fn b_tcp_listen(args: &[Value]) -> RispResult {
    check_arity("tcp-listen", args, 2)?;
    let host = as_str("tcp-listen", &args[0])?;
    let port = args[1].as_int()?;
    let listener = TcpListener::bind((host, port as u16)).map_err(|e| io_error("tcp-listen", e))?;
    Ok(Value::Tcp(Rc::new(RefCell::new(TcpKind::Listener(listener)))))
}

fn b_tcp_accept(args: &[Value]) -> RispResult {
    check_arity("tcp-accept", args, 1)?;
    let tcp = as_tcp("tcp-accept", &args[0])?;
    let k = tcp.borrow_mut();
    let listener = match &*k {
        TcpKind::Listener(l) => l,
        _ => return Err(RispError::type_error("tcp-accept", "tcp listener", &args[0])),
    };
    // Blocks until a connection arrives; the peer address is discarded.
    let (stream, _) = listener.accept().map_err(|e| io_error("tcp-accept", e))?;
    Ok(Value::Tcp(Rc::new(RefCell::new(TcpKind::Stream(stream)))))
}

// --- net (production) ------------------------------------------------------

fn b_tls_connect(args: &[Value]) -> RispResult {
    check_arity("tls-connect", args, 2)?;
    let host = as_str("tls-connect", &args[0])?;
    let port = args[1].as_int()?;
    tls_connect_impl(host, port as u16)
}

#[cfg(feature = "tls")]
fn tls_connect_impl(host: &str, port: u16) -> RispResult {
    use std::sync::Arc;

    // Trust the system/webpki root set. `TLS_SERVER_ROOTS` is a `&[TrustAnchor]`
    // in webpki-roots 0.26; `RootCertStore::extend` takes owned anchors.
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());

    // Build the config with the RING provider EXPLICITLY (no global default
    // installer) so the std-only/cmake-free charter holds.
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| RispError::Custom(format!("tls-connect: {e}")))?
    .with_root_certificates(roots)
    .with_no_client_auth();

    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|e| RispError::Custom(format!("tls-connect: invalid server name {host:?}: {e}")))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), server_name)
        .map_err(|e| RispError::Custom(format!("tls-connect: {e}")))?;

    let sock = connect_timeout("tls-connect", host, port)?;
    let tls = rustls::StreamOwned::new(conn, sock);
    Ok(Value::Tcp(Rc::new(RefCell::new(TcpKind::Tls(Box::new(tls))))))
}

#[cfg(not(feature = "tls"))]
fn tls_connect_impl(_host: &str, _port: u16) -> RispResult {
    Err(RispError::Custom(
        "tls-connect: TLS not enabled — rebuild with --features tls".into(),
    ))
}

/// `(tcp-set-timeout sock millis)` — set BOTH read and write timeouts on the
/// underlying `TcpStream` (`millis = 0` clears them). Listener → type error.
fn b_tcp_set_timeout(args: &[Value]) -> RispResult {
    check_arity("tcp-set-timeout", args, 2)?;
    let tcp = as_tcp("tcp-set-timeout", &args[0])?;
    let millis = args[1].as_int()?;
    let dur = if millis <= 0 {
        None
    } else {
        Some(Duration::from_millis(millis as u64))
    };
    let k = tcp.borrow_mut();
    let sock: &TcpStream = match &*k {
        TcpKind::Stream(s) => s,
        #[cfg(feature = "tls")]
        TcpKind::Tls(t) => &t.sock,
        TcpKind::Listener(_) => {
            return Err(RispError::type_error("tcp-set-timeout", "tcp stream", &args[0]));
        }
    };
    sock.set_read_timeout(dur)
        .map_err(|e| io_error("tcp-set-timeout", e))?;
    sock.set_write_timeout(dur)
        .map_err(|e| io_error("tcp-set-timeout", e))?;
    Ok(Value::Nil)
}

/// `(tcp-local-port sock)` — the local port of a stream or listener. Useful for
/// binding port 0 then learning the OS-assigned port.
fn b_tcp_local_port(args: &[Value]) -> RispResult {
    check_arity("tcp-local-port", args, 1)?;
    let tcp = as_tcp("tcp-local-port", &args[0])?;
    let k = tcp.borrow_mut();
    let addr = match &*k {
        TcpKind::Stream(s) => s.local_addr(),
        TcpKind::Listener(l) => l.local_addr(),
        #[cfg(feature = "tls")]
        TcpKind::Tls(t) => t.sock.local_addr(),
    }
    .map_err(|e| io_error("tcp-local-port", e))?;
    Ok(Value::Int(i64::from(addr.port())))
}

/// `(tcp-read-until sock delim max)` — read into a growing buffer until `delim`
/// (Bytes or String) appears, returning the WHOLE buffer (delimiter included),
/// or erroring if it would exceed `max` bytes, or returning early on EOF. O(n):
/// only the freshly-read region (plus a `delim.len()-1` backstop for a split
/// match) is scanned each round, so this replaces the risp O(n²) re-concat loop.
fn b_tcp_read_until(args: &[Value]) -> RispResult {
    check_arity("tcp-read-until", args, 3)?;
    let tcp = as_tcp("tcp-read-until", &args[0])?;
    let delim: Vec<u8> = match &args[1] {
        Value::Bytes(b) => b.to_vec(),
        Value::Str(s) => s.as_bytes().to_vec(),
        other => return Err(RispError::type_error("tcp-read-until", "bytes or string", other)),
    };
    if delim.is_empty() {
        return Err(RispError::type_error(
            "tcp-read-until",
            "non-empty delimiter",
            &args[1],
        ));
    }
    let max = args[2].as_int()?.max(0) as usize;

    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    // Where to begin scanning for `delim`; back up by `delim.len()-1` so a match
    // straddling the previous/next read is not missed.
    let mut search_from = 0usize;
    let mut k = tcp.borrow_mut();
    let io = kind_as_io("tcp-read-until", &mut k)?;
    loop {
        let got = io.read(&mut chunk).map_err(|e| io_error("tcp-read-until", e))?;
        if got == 0 {
            // EOF before the delimiter — return whatever was read.
            return Ok(Value::Bytes(Rc::from(buf)));
        }
        buf.extend_from_slice(&chunk[..got]);
        if buf.len() > max {
            return Err(RispError::Custom(format!("response exceeded {max} bytes")));
        }
        if let Some(pos) = buf[search_from..]
            .windows(delim.len())
            .position(|w| w == delim.as_slice())
        {
            // `pos` is relative to `search_from`; the buffer up to and including
            // the delimiter is what we return.
            let _end = search_from + pos + delim.len();
            return Ok(Value::Bytes(Rc::from(buf)));
        }
        search_from = buf.len().saturating_sub(delim.len() - 1);
    }
}

/// `(tcp-read-exact sock n)` — read exactly `n` bytes, looping `read`; stop early
/// on EOF (returns ≤ n bytes). O(n).
fn b_tcp_read_exact(args: &[Value]) -> RispResult {
    check_arity("tcp-read-exact", args, 2)?;
    let tcp = as_tcp("tcp-read-exact", &args[0])?;
    let n = args[1].as_int()?.max(0) as usize;
    let mut buf: Vec<u8> = Vec::with_capacity(n);
    let mut chunk = [0u8; 4096];
    let mut k = tcp.borrow_mut();
    let io = kind_as_io("tcp-read-exact", &mut k)?;
    while buf.len() < n {
        let want = (n - buf.len()).min(chunk.len());
        let got = io
            .read(&mut chunk[..want])
            .map_err(|e| io_error("tcp-read-exact", e))?;
        if got == 0 {
            break; // EOF: return what we have.
        }
        buf.extend_from_slice(&chunk[..got]);
    }
    Ok(Value::Bytes(Rc::from(buf)))
}

// --- util (error handling + URL) -------------------------------------------

/// Whether a value can be applied as a procedure.
fn is_procedure(v: &Value) -> bool {
    matches!(
        v,
        Value::Builtin(_) | Value::Closure(_) | Value::Compiled(_)
    )
}

/// `(error-guard thunk handler)` — risp's try/catch, implemented at the builtin
/// layer (no CEK / special-form surgery) so it works in BOTH engines. Calls
/// `(thunk)`; on success returns its value, on any `RispError` calls
/// `(handler msg)` with `msg` the error's display string and returns that.
fn b_error_guard(args: &[Value]) -> RispResult {
    check_arity("error-guard", args, 2)?;
    let thunk = &args[0];
    let handler = &args[1];
    if !is_procedure(thunk) {
        return Err(RispError::type_error("error-guard", "procedure", thunk));
    }
    if !is_procedure(handler) {
        return Err(RispError::type_error("error-guard", "procedure", handler));
    }
    match eval::apply(thunk, Vec::new()) {
        Ok(v) => Ok(v),
        Err(e) => {
            let msg = Value::Str(Rc::from(e.to_string().as_str()));
            eval::apply(handler, vec![msg])
        }
    }
}

/// An unreserved byte per RFC 3986 §2.3 (never percent-encoded).
fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// `(url-encode s)` — percent-encode `s` per RFC 3986: unreserved bytes pass
/// through, everything else becomes `%XX` (uppercase hex) over the UTF-8 bytes.
fn b_url_encode(args: &[Value]) -> RispResult {
    check_arity("url-encode", args, 1)?;
    let s = as_str("url-encode", &args[0])?;
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from_digit((b >> 4) as u32, 16).unwrap().to_ascii_uppercase());
            out.push(char::from_digit((b & 0xf) as u32, 16).unwrap().to_ascii_uppercase());
        }
    }
    Ok(Value::Str(Rc::from(out.as_str())))
}

/// `(url-decode s)` — reverse of [`b_url_encode`]: `%XX` → byte, `+` stays `+`
/// (path-style, not form-style), an invalid `%` sequence is a runtime error. The
/// resulting bytes are decoded UTF-8-lossily.
fn b_url_decode(args: &[Value]) -> RispResult {
    check_arity("url-decode", args, 1)?;
    let s = as_str("url-decode", &args[0])?;
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(RispError::Custom(
                    "url-decode: truncated % escape".into(),
                ));
            }
            let hi = (bytes[i + 1] as char).to_digit(16);
            let lo = (bytes[i + 2] as char).to_digit(16);
            match (hi, lo) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                }
                _ => {
                    return Err(RispError::Custom(
                        "url-decode: invalid % escape".into(),
                    ));
                }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Ok(Value::Str(Rc::from(String::from_utf8_lossy(&out).as_ref())))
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

    #[test]
    fn error_guard() {
        // The handler receives the error's message string and its result is the
        // value of the whole form.
        assert_eq!(
            ev("(error-guard (lambda () (error \"boom\")) (lambda (m) m))"),
            "\"boom\""
        );
        // No error => the thunk's value passes straight through.
        assert_eq!(ev("(error-guard (lambda () 42) (lambda (m) 0))"), "42");
        // A non-procedure argument is a type error.
        assert!(matches!(
            er("(error-guard 1 (lambda (m) m))"),
            RispError::TypeError { .. }
        ));
    }

    #[test]
    fn url_encode_decode() {
        // Round-trip through encode -> decode is the identity (covers a space, a
        // reserved `/` and `?`/`=`, and a multibyte UTF-8 char `é`).
        assert_eq!(
            ev("(url-decode (url-encode \"a b/c?d=é\"))"),
            "\"a b/c?d=é\""
        );
        // Spot-check exact encoding of a space and slash.
        assert_eq!(ev("(url-encode \"a b\")"), "\"a%20b\"");
        assert_eq!(ev("(url-encode \"a/b\")"), "\"a%2Fb\"");
        // Unreserved RFC-3986 marks stay literal.
        assert_eq!(ev("(url-encode \"~-._\")"), "\"~-._\"");
        // An invalid percent escape is a runtime error.
        assert!(matches!(er("(url-decode \"%zz\")"), RispError::Custom(_)));
    }
}

#[cfg(all(test, feature = "tls"))]
mod tls_tests {
    use super::*;
    use std::sync::Arc;

    // ponytail: a BAKED self-signed test cert+key for `localhost` / `127.0.0.1`
    // (ECDSA P-256, NAMED-curve PKCS#8 so ring recognizes it, ~3650-day
    // validity). Generated once with:
    //   openssl ecparam -name prime256v1 -genkey -noout -out ec.pem
    //   openssl pkcs8 -topk8 -nocrypt -in ec.pem -out key.pem
    //   openssl req -x509 -new -key key.pem -out cert.pem -days 3650 \
    //     -subj /CN=localhost -addext subjectAltName=DNS:localhost,IP:127.0.0.1
    // and pasted as literals so the hermetic test needs NO cert-gen crate and NO
    // network. It trusts ONLY this cert (a test root store, not webpki-roots).
    const TEST_CERT_PEM: &[u8] = b"-----BEGIN CERTIFICATE-----
MIIBOzCB46ADAgECAgkA6i6FdIxdRc4wCgYIKoZIzj0EAwIwFDESMBAGA1UEAwwJ
bG9jYWxob3N0MB4XDTI2MDYxODE1MzMyNVoXDTM2MDYxNTE1MzMyNVowFDESMBAG
A1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEIWjgyA9W
ifR81x3fUAq6lVCCUNi4HKAQFbLwTr08gUY2U2udUgmfIs2NoCQKmmR2U6B5NkXp
hd8L65eshwDoSKMeMBwwGgYDVR0RBBMwEYIJbG9jYWxob3N0hwR/AAABMAoGCCqG
SM49BAMCA0cAMEQCIHp/8mJ5al0Y5T1pJe8R/RItVEd3qQTImoRz7kMVaGPXAiBG
J3rWvKBdZ35DMXG62fSbZoJSJQ++jNyr0jpnd7P2FA==
-----END CERTIFICATE-----
";
    const TEST_KEY_PEM: &[u8] = b"-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgn0jjlgYQR1VBMuAT
NFvawFFX98wgCL19tpKyos1PRUWhRANCAAQhaODID1aJ9HzXHd9QCrqVUIJQ2Lgc
oBAVsvBOvTyBRjZTa51SCZ8izY2gJAqaZHZToHk2RemF3wvrl6yHAOhI
-----END PRIVATE KEY-----
";

    /// Hermetic end-to-end proof of the TLS read/write DISPATCH: a real rustls
    /// handshake over a localhost socket (no public network), then bytes driven
    /// through the actual `tcp-write` / `tcp-read` builtin fns against a
    /// `Value::Tcp(Tls(..))`. This exercises the `kind_as_io` Tls arm.
    #[test]
    fn tls_read_write_dispatch_hermetic() {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};

        // --- server config from the baked cert/key ---
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(TEST_CERT_PEM)
            .collect::<Result<_, _>>()
            .expect("parse test cert PEM");
        let key = PrivateKeyDer::from_pem_slice(TEST_KEY_PEM).expect("parse test key PEM");
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs.clone(), key)
            .unwrap(),
        );

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();

        // --- server thread: accept, handshake, echo a canned reply ---
        let server = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().expect("accept");
            let conn = rustls::ServerConnection::new(server_cfg).expect("server conn");
            let mut tls = rustls::StreamOwned::new(conn, tcp);
            // Read the client's 5-byte "PING!" then reply.
            let mut buf = [0u8; 5];
            tls.read_exact(&mut buf).expect("server read");
            assert_eq!(&buf, b"PING!");
            tls.write_all(b"PONG!").expect("server write");
            tls.flush().ok();
            // Keep the stream alive briefly so the client can finish its read.
            std::thread::sleep(Duration::from_millis(50));
        });

        // --- client side: build a ClientConnection trusting ONLY the test cert ---
        let mut roots = rustls::RootCertStore::empty();
        roots.add(certs[0].clone()).expect("trust test cert");
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let server_name = rustls::pki_types::ServerName::try_from("localhost").unwrap();
        let conn = rustls::ClientConnection::new(client_cfg, server_name).expect("client conn");
        let tcp = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        let tls = rustls::StreamOwned::new(conn, tcp);

        // Wrap exactly as `tls-connect` does, then drive the BUILTIN fns.
        let sock = Value::Tcp(Rc::new(RefCell::new(TcpKind::Tls(Box::new(tls)))));

        // tcp-write goes through the Tls arm of kind_as_io.
        let wrote = b_tcp_write(&[sock.clone(), Value::Bytes(Rc::from(&b"PING!"[..]))])
            .expect("builtin tcp-write over tls");
        assert_eq!(wrote.to_string(), "5");

        // tcp-read pulls the decrypted reply back through the Tls arm.
        let got = b_tcp_read(&[sock.clone(), Value::Int(5)]).expect("builtin tcp-read over tls");
        match got {
            Value::Bytes(b) => assert_eq!(&*b, b"PONG!"),
            other => panic!("expected bytes, got {other}"),
        }

        // tcp-close should drive the Tls shutdown arm without erroring.
        b_tcp_close(&[sock]).expect("builtin tcp-close over tls");

        server.join().expect("server thread");
    }

    /// LIVE smoke test (ignored by default; run with `--ignored` when a public
    /// network is available): `tls-connect` to example.com:443, send a minimal
    /// GET, and confirm the decrypted reply starts with `HTTP/`.
    #[test]
    #[ignore = "requires public network; run with --ignored"]
    fn tls_connect_live() {
        let sock = b_tls_connect(&[
            Value::Str(Rc::from("example.com")),
            Value::Int(443),
        ])
        .expect("tls-connect to example.com");
        // Set a generous timeout so a network hiccup can't hang CI.
        b_tcp_set_timeout(&[sock.clone(), Value::Int(10_000)]).expect("set timeout");
        let req = b"GET / HTTP/1.1\r\nHost: example.com\r\nConnection: close\r\n\r\n";
        b_tcp_write(&[sock.clone(), Value::Bytes(Rc::from(&req[..]))]).expect("write GET");
        let got = b_tcp_read(&[sock, Value::Int(64)]).expect("read response");
        match got {
            Value::Bytes(b) => assert!(
                b.starts_with(b"HTTP/"),
                "response should start with HTTP/, got {:?}",
                String::from_utf8_lossy(&b)
            ),
            other => panic!("expected bytes, got {other}"),
        }
    }
}
