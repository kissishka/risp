//! The central vocabulary: the [`Value`] enum, which serves as BOTH the parsed
//! AST and the runtime value — homoiconicity made literal.
//!
//! Lists are classic **cons cells**: a [`Value::Pair`] is a two-slot box holding
//! a `car` and a `cdr`, and a proper list `(1 2 3)` is a chain of pairs ending in
//! [`Value::Nil`]. Because the `cdr` may be ANY value (not just another list),
//! `risp` supports dotted/improper pairs like `(1 . 2)` and `(a b . rest)`.
//!
//! Every heavy payload sits behind an [`Rc`], so `Value: Clone` is O(1) (a single
//! pointer is what gets cloned; the structure itself is shared). The one hazard of
//! a cons-cell representation — overflowing the Rust stack while *dropping* a long
//! or deeply nested `Rc` graph — is defused by a hand-written, iterative teardown
//! ([`dismantle`]) that both [`Pair`] and the environment frame delegate to:
//! reclaiming a list spine, a deep `car` nest, a deep lexical `parent` chain, or a
//! deep chain of frame-capturing closures all run in constant stack. Equality,
//! length, and list rendering are likewise iterative.

use std::collections::HashSet;
use std::fmt;
use std::rc::Rc;

use crate::bytecode::ClosureObj;
use crate::env::Env;
use crate::error::{RispError, RispResult};

/// The one enum that is both AST and runtime value.
#[derive(Clone, Debug)]
pub enum Value {
    /// The empty list `()`; a distinct variant, falsy, and the terminator of a
    /// proper list.
    Nil,
    /// `#t` / `#f` (the reader also accepts `true`/`false`).
    Bool(bool),
    /// Exact integers.
    Int(i64),
    /// IEEE-754 doubles.
    Float(f64),
    /// Immutable string; `Rc<str>` gives one indirection and O(1) clone.
    Str(Rc<str>),
    /// Identifiers and quoted symbols; `Rc<str>` makes env keys cheap.
    Symbol(Rc<str>),
    /// A cons cell: the building block of lists AND of program forms. A proper
    /// list ends in [`Value::Nil`]; any other `cdr` makes an improper/dotted pair.
    Pair(Rc<Pair>),
    /// A native function pointer plus metadata, boxed so `Value` stays small.
    Builtin(Rc<Builtin>),
    /// A user lambda capturing its defining environment.
    Closure(Rc<Closure>),
    /// A macro: like a closure, but invoked on its UNEVALUATED arguments at
    /// expansion time; its result is code that is then evaluated.
    Macro(Rc<Closure>),
    /// A COMPILED closure produced by the bytecode compiler/VM fast path: a
    /// function template plus its captured cells.
    Compiled(Rc<ClosureObj>),
    /// An immutable byte buffer (`Rc<[u8]>` gives one indirection and O(1)
    /// clone). Opaque and self-evaluating, like [`Value::Builtin`]; the reader
    /// never produces it. The raw payload behind strings/sockets for HTTP.
    Bytes(Rc<[u8]>),
    /// A TCP socket handle (stream, listener, or TLS stream), opaque and
    /// self-evaluating. Wrapped in a [`RefCell`](std::cell::RefCell) for interior
    /// mutability: rustls's `StreamOwned` requires `&mut` for I/O, and plain
    /// streams go through the same `borrow_mut()` path so the dispatch is uniform.
    Tcp(Rc<std::cell::RefCell<TcpKind>>),
}

/// The kinds of TCP handle a [`Value::Tcp`] can hold.
pub enum TcpKind {
    /// A connected stream (client- or server-side).
    Stream(std::net::TcpStream),
    /// A bound listener awaiting connections.
    Listener(std::net::TcpListener),
    /// A TLS-wrapped client stream (only under `--features tls`). Boxed so the
    /// large `StreamOwned` does not bloat the other variants.
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>),
}

impl fmt::Debug for TcpKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TcpKind::Stream(_) => f.write_str("TcpKind::Stream"),
            TcpKind::Listener(_) => f.write_str("TcpKind::Listener"),
            #[cfg(feature = "tls")]
            TcpKind::Tls(_) => f.write_str("TcpKind::Tls"),
        }
    }
}

/// A cons cell — two slots, `car` and `cdr`.
///
/// `Pair` carries a bespoke [`Drop`] so that reclaiming a long proper list (a
/// deep `cdr` spine) or a deeply left-nested structure (a deep `car` spine) runs
/// in constant Rust stack rather than recursing once per cell and overflowing.
pub struct Pair {
    /// The first slot (the element / the operator of a form).
    pub car: Value,
    /// The second slot (the rest of the list / the operands).
    pub cdr: Value,
}

impl fmt::Debug for Pair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pair")
            .field("car", &self.car)
            .field("cdr", &self.cdr)
            .finish()
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        // Seed the shared iterative teardown with this cell's two slots so a long
        // `cdr` spine or deep `car` nest is reclaimed without recursing.
        dismantle(vec![
            Teardown::Val(std::mem::replace(&mut self.car, Value::Nil)),
            Teardown::Val(std::mem::replace(&mut self.cdr, Value::Nil)),
        ]);
    }
}

/// A pending item for the iterative graph teardown: either a [`Value`] or an
/// environment frame (closures capture environments, so reclaiming a value graph
/// means reclaiming scope chains too).
pub(crate) enum Teardown {
    Val(Value),
    Env(Env),
}

/// Reclaim a graph of `Rc`-linked cons cells, closures, and environment frames
/// using an explicit heap work-stack, so no chain — a long list spine, a deep
/// `car` nest, a deep lexical-scope `parent` chain, or a deep chain of
/// frame-capturing closures — can overflow the Rust stack.
///
/// We descend into a node only when we hold its LAST reference
/// (`Rc::try_unwrap`); a still-shared node is left for its final owner. Each
/// unwrapped node has its onward links moved onto the work-stack BEFORE it
/// drops, so its own `Drop` finds an empty frame and returns in O(1).
pub(crate) fn dismantle(mut stack: Vec<Teardown>) {
    while let Some(item) = stack.pop() {
        match item {
            Teardown::Val(Value::Pair(rc)) => {
                if let Ok(mut p) = Rc::try_unwrap(rc) {
                    stack.push(Teardown::Val(std::mem::replace(&mut p.car, Value::Nil)));
                    stack.push(Teardown::Val(std::mem::replace(&mut p.cdr, Value::Nil)));
                }
            }
            Teardown::Val(Value::Closure(rc)) | Teardown::Val(Value::Macro(rc)) => {
                if let Ok(c) = Rc::try_unwrap(rc) {
                    // Move the captured environment onto the work-stack; the body
                    // code (and any pairs in it) drops via the `Pair` path.
                    let Closure { env, .. } = c;
                    stack.push(Teardown::Env(env));
                }
            }
            // All other values (atoms, builtins) hold no deep links.
            Teardown::Val(_) => {}
            Teardown::Env(e) => {
                if let Ok(cell) = Rc::try_unwrap(e) {
                    let mut env = cell.into_inner();
                    let (parent, vals) = env.take_children();
                    if let Some(p) = parent {
                        stack.push(Teardown::Env(p));
                    }
                    stack.extend(vals.into_iter().map(Teardown::Val));
                    // `env` drops here with empty children -> O(1) re-entry.
                }
            }
        }
    }
}

/// A native builtin: a zero-cost `fn` pointer plus a name for printing/errors.
#[derive(Clone)]
pub struct Builtin {
    /// Name, used for printing and error messages.
    pub name: &'static str,
    /// The native implementation.
    pub func: fn(&[Value]) -> RispResult,
}

impl fmt::Debug for Builtin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Builtin").field("name", &self.name).finish()
    }
}

/// A user-defined closure: parameters, optional variadic rest, an
/// implicit-begin body, and the captured defining environment. Also the payload
/// of a [`Value::Macro`] (the only difference is when and how it is applied).
///
/// Note: a closure that captures the very environment frame it is later bound
/// into (e.g. a top-level `(def f (lambda () ... f ...))`, or the README's
/// `make-counter` pattern) forms a strong `Rc` cycle between `Closure.env` and
/// the binding stored in that frame. This cycle is not reclaimed by reference
/// counting; it is a known v1 limitation. For a short-lived REPL/file run the
/// leak is bounded by program lifetime and is intentionally not addressed here.
#[derive(Debug)]
pub struct Closure {
    /// The bound name, if known (set by `def`/`defmacro`); used for error
    /// messages. Anonymous lambdas leave this `None`.
    pub name: Option<Rc<str>>,
    /// Fixed positional parameters.
    pub params: Vec<Rc<str>>,
    /// Variadic tail: `(lambda (a b . rest) ...)` or `(lambda args ...)`.
    pub rest: Option<Rc<str>>,
    /// Implicit-begin body; the last form is the result.
    pub body: Rc<Vec<Value>>,
    /// The captured DEFINING environment (lexical scope).
    pub env: Env,
}

impl Value {
    /// The canonical empty list.
    pub fn nil() -> Value {
        Value::Nil
    }

    /// Construct a cons cell.
    pub fn cons(car: Value, cdr: Value) -> Value {
        Value::Pair(Rc::new(Pair { car, cdr }))
    }

    /// Build a PROPER list from a `Vec`: folds the items into a `cdr` chain
    /// ending in [`Value::Nil`]. An empty `Vec` collapses to [`Value::Nil`].
    pub fn list(items: Vec<Value>) -> Value {
        Value::list_with_tail(items, Value::Nil)
    }

    /// Build a (possibly improper) list: the items form the spine and `tail`
    /// becomes the final `cdr`. `list_with_tail(vec![1,2], 3)` is `(1 2 . 3)`;
    /// with `tail = Nil` it is an ordinary proper list.
    pub fn list_with_tail(items: Vec<Value>, tail: Value) -> Value {
        let mut acc = tail;
        for item in items.into_iter().rev() {
            acc = Value::cons(item, acc);
        }
        acc
    }

    /// Construct a boolean value.
    pub fn from_bool(b: bool) -> Value {
        Value::from(b)
    }

    /// Truthiness: only [`Value::Nil`] and `Bool(false)` are falsy. Everything
    /// else — including `Int(0)` and the empty string — is truthy.
    pub fn is_truthy(&self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    /// A short, stable type name for use in error messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Nil => "nil",
            Value::Bool(_) => "bool",
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Str(_) => "string",
            Value::Symbol(_) => "symbol",
            Value::Pair(_) => "pair",
            Value::Builtin(_) => "builtin",
            Value::Closure(_) => "closure",
            Value::Macro(_) => "macro",
            Value::Compiled(_) => "closure",
            Value::Bytes(_) => "bytes",
            Value::Tcp(_) => "tcp",
        }
    }

    /// Collect a PROPER list into an owned `Vec`, walking the `cdr` chain
    /// ITERATIVELY (constant Rust stack). `Nil` yields the empty vector; an
    /// improper list (a non-`Nil`, non-`Pair` `cdr`) is a [`RispError::TypeError`].
    pub fn list_vec(&self) -> Result<Vec<Value>, RispError> {
        let mut out = Vec::new();
        let mut cur = self.clone();
        loop {
            match cur {
                Value::Nil => return Ok(out),
                Value::Pair(p) => {
                    out.push(p.car.clone());
                    cur = p.cdr.clone();
                }
                _ => return Err(RispError::type_error("list", "proper list", self)),
            }
        }
    }

    /// Whether this value is a PROPER list: `Nil`, or a `cdr` chain of pairs that
    /// ends in `Nil`. Walks iteratively. (`risp` has no `set-cdr!`, so cons
    /// structure cannot be circular and this walk always terminates.)
    pub fn is_proper_list(&self) -> bool {
        let mut cur = self.clone();
        loop {
            match cur {
                Value::Nil => return true,
                Value::Pair(p) => cur = p.cdr.clone(),
                _ => return false,
            }
        }
    }

    /// View this value as an `i64`.
    pub fn as_int(&self) -> Result<i64, RispError> {
        match self {
            Value::Int(n) => Ok(*n),
            other => Err(RispError::type_error("int", "int", other)),
        }
    }

    /// View this value as an `f64`, promoting an `Int` if needed.
    pub fn as_float(&self) -> Result<f64, RispError> {
        match self {
            Value::Int(n) => Ok(*n as f64),
            Value::Float(x) => Ok(*x),
            other => Err(RispError::type_error("float", "number", other)),
        }
    }

    /// View this value as a symbol name.
    pub fn as_sym(&self) -> Result<&Rc<str>, RispError> {
        match self {
            Value::Symbol(s) => Ok(s),
            other => Err(RispError::type_error("symbol", "symbol", other)),
        }
    }

    /// Render this value WITHOUT surrounding quotes for strings (used by the
    /// `display` builtin). All other types render the same as [`fmt::Display`].
    pub fn display_str(&self) -> String {
        match self {
            Value::Str(s) => s.to_string(),
            other => other.to_string(),
        }
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

/// Compare an exact integer to a float without losing `i64` precision. The two
/// are equal only when the float has no fractional part AND exactly round-trips
/// through `i64` (so large integers the float cannot represent compare unequal).
fn int_eq_float(x: i64, y: f64) -> bool {
    y.is_finite() && y.fract() == 0.0 && (x as f64) == y && (y as i64) == x
}

/// Shallow equality: numbers compare by value (including across `Int`/`Float`),
/// as do bools, symbols, strings, and `Nil`. Pairs and procedures compare by
/// shallow (pointer) identity.
pub fn risp_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => int_eq_float(*x, *y),
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Symbol(x), Value::Symbol(y)) => x == y,
        (Value::Pair(x), Value::Pair(y)) => Rc::ptr_eq(x, y),
        (Value::Closure(x), Value::Closure(y)) => Rc::ptr_eq(x, y),
        (Value::Macro(x), Value::Macro(y)) => Rc::ptr_eq(x, y),
        (Value::Compiled(x), Value::Compiled(y)) => Rc::ptr_eq(x, y),
        (Value::Builtin(x), Value::Builtin(y)) => std::ptr::fn_addr_eq(x.func, y.func),
        // Bytes compare by content; sockets by pointer identity (like procedures).
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        (Value::Tcp(x), Value::Tcp(y)) => Rc::ptr_eq(x, y),
        _ => false,
    }
}

/// Deep structural equality: like [`risp_eq`] but compares pairs slot-wise.
///
/// Uses an explicit work-stack rather than recursion, so deeply nested
/// structures compare in constant Rust stack space (matching the crate's
/// no-stack-overflow design). A visited-set of compared pointer pairs bounds the
/// work to the number of DISTINCT pairings, so even two independently-built but
/// heavily-shared DAGs compare in linear time instead of exploding exponentially.
/// (Pointer identity is sound here: every value involved is kept alive on the
/// work-stack for the duration, so no address can be reused mid-comparison.)
pub fn risp_equal(a: &Value, b: &Value) -> bool {
    let mut work: Vec<(Value, Value)> = vec![(a.clone(), b.clone())];
    // Empty `HashSet::new()` does not allocate until the first insert, so atom
    // comparisons stay allocation-free.
    let mut visited: HashSet<(usize, usize)> = HashSet::new();
    while let Some((p, q)) = work.pop() {
        match (&p, &q) {
            (Value::Pair(x), Value::Pair(y)) => {
                // Same allocation -> trivially equal.
                if Rc::ptr_eq(x, y) {
                    continue;
                }
                // Already scheduled this exact pairing -> its (eventual) verdict
                // covers this occurrence too; don't re-traverse it.
                let key = (Rc::as_ptr(x) as usize, Rc::as_ptr(y) as usize);
                if !visited.insert(key) {
                    continue;
                }
                work.push((x.car.clone(), y.car.clone()));
                work.push((x.cdr.clone(), y.cdr.clone()));
            }
            _ => {
                if !risp_eq(&p, &q) {
                    return false;
                }
            }
        }
    }
    true
}

/// Escape a string for canonical `write` form (the inverse of the lexer's
/// escape handling).
fn write_escaped(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    f.write_str("\"")?;
    for ch in s.chars() {
        match ch {
            '"' => f.write_str("\\\"")?,
            '\\' => f.write_str("\\\\")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            other => write!(f, "{other}")?,
        }
    }
    f.write_str("\"")
}

/// Format a float so it is always visually distinct from an int (it always has
/// a decimal point or an exponent).
fn format_float(x: f64) -> String {
    if x.is_nan() {
        return "nan".to_string();
    }
    if x.is_infinite() {
        return if x > 0.0 {
            "inf".to_string()
        } else {
            "-inf".to_string()
        };
    }
    let s = format!("{x}");
    if s.contains('.') || s.contains('e') || s.contains('E') {
        s
    } else {
        format!("{s}.0")
    }
}

/// Render a NON-pair value. Pairs are handled by the iterative walker in the
/// [`fmt::Display`] impl, so this helper never recurses.
fn write_atom(f: &mut fmt::Formatter<'_>, v: &Value) -> fmt::Result {
    match v {
        Value::Nil => f.write_str("()"),
        Value::Bool(true) => f.write_str("#t"),
        Value::Bool(false) => f.write_str("#f"),
        Value::Int(n) => write!(f, "{n}"),
        Value::Float(x) => f.write_str(&format_float(*x)),
        Value::Str(s) => write_escaped(f, s),
        Value::Symbol(s) => f.write_str(s),
        Value::Closure(_) => f.write_str("#<closure>"),
        Value::Macro(_) => f.write_str("#<macro>"),
        Value::Compiled(_) => f.write_str("#<closure>"),
        Value::Builtin(b) => write!(f, "#<builtin:{}>", b.name),
        Value::Bytes(b) => write!(f, "#<bytes:{}>", b.len()),
        Value::Tcp(t) => match &*t.borrow() {
            TcpKind::Stream(_) => f.write_str("#<tcp-stream>"),
            TcpKind::Listener(_) => f.write_str("#<tcp-listener>"),
            #[cfg(feature = "tls")]
            TcpKind::Tls(_) => f.write_str("#<tls-stream>"),
        },
        Value::Pair(_) => unreachable!("write_atom is never called on a pair"),
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !matches!(self, Value::Pair(_)) {
            return write_atom(f, self);
        }
        // Pairs (and any nested pairs) render via an explicit work-stack, so
        // neither a long list spine nor deep `car` nesting recurses the Rust
        // stack. Each pair expands to its pieces, pushed in REVERSE order so
        // they pop back out in print order; a non-`Nil` tail prints dotted.
        enum Step {
            Render(Value),
            Raw(&'static str),
        }
        let mut stack = vec![Step::Render(self.clone())];
        while let Some(step) = stack.pop() {
            match step {
                Step::Raw(s) => f.write_str(s)?,
                Step::Render(v) if matches!(v, Value::Pair(_)) => {
                    let mut seq: Vec<Step> = vec![Step::Raw("(")];
                    let mut cur = v;
                    let mut first = true;
                    loop {
                        match cur {
                            Value::Pair(p) => {
                                if !first {
                                    seq.push(Step::Raw(" "));
                                }
                                first = false;
                                seq.push(Step::Render(p.car.clone()));
                                cur = p.cdr.clone();
                            }
                            Value::Nil => break,
                            other => {
                                seq.push(Step::Raw(" . "));
                                seq.push(Step::Render(other));
                                break;
                            }
                        }
                    }
                    seq.push(Step::Raw(")"));
                    stack.extend(seq.into_iter().rev());
                }
                Step::Render(atom) => write_atom(f, &atom)?,
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_of_empty_is_nil() {
        assert!(matches!(Value::list(vec![]), Value::Nil));
        assert!(matches!(Value::list(vec![Value::Int(1)]), Value::Pair(_)));
    }

    #[test]
    fn cons_and_dotted() {
        // A proper list ends in Nil.
        let proper = Value::list(vec![Value::Int(1), Value::Int(2)]);
        assert_eq!(proper.to_string(), "(1 2)");
        assert!(proper.is_proper_list());
        // A dotted pair has a non-Nil tail and renders with a dot.
        let dotted = Value::cons(Value::Int(1), Value::Int(2));
        assert_eq!(dotted.to_string(), "(1 . 2)");
        assert!(!dotted.is_proper_list());
        // list_vec rejects improper lists.
        assert!(dotted.list_vec().is_err());
        assert_eq!(proper.list_vec().unwrap().len(), 2);
    }

    #[test]
    fn truthiness() {
        assert!(!Value::Nil.is_truthy());
        assert!(!Value::Bool(false).is_truthy());
        assert!(Value::Bool(true).is_truthy());
        assert!(Value::Int(0).is_truthy());
        assert!(Value::Str("".into()).is_truthy());
    }

    #[test]
    fn display_forms() {
        assert_eq!(Value::Nil.to_string(), "()");
        assert_eq!(Value::Bool(true).to_string(), "#t");
        assert_eq!(Value::Bool(false).to_string(), "#f");
        assert_eq!(Value::Int(42).to_string(), "42");
        assert_eq!(Value::Float(1.0).to_string(), "1.0");
        assert_eq!(Value::Float(3.5).to_string(), "3.5");
        assert_eq!(Value::Str("a\nb".into()).to_string(), "\"a\\nb\"");
        assert_eq!(Value::Symbol("foo".into()).to_string(), "foo");
        let l = Value::list(vec![Value::Int(1), Value::Int(2)]);
        assert_eq!(l.to_string(), "(1 2)");
        // Improper tail in a longer list.
        let imp = Value::list_with_tail(vec![Value::Int(1), Value::Int(2)], Value::Int(3));
        assert_eq!(imp.to_string(), "(1 2 . 3)");
    }

    #[test]
    fn display_str_unquotes() {
        assert_eq!(Value::Str("hi".into()).display_str(), "hi");
        assert_eq!(Value::Int(7).display_str(), "7");
    }

    #[test]
    fn equality() {
        assert!(risp_eq(&Value::Int(1), &Value::Float(1.0)));
        assert!(risp_equal(
            &Value::list(vec![Value::Int(1), Value::list(vec![Value::Int(2)])]),
            &Value::list(vec![Value::Int(1), Value::list(vec![Value::Int(2)])]),
        ));
        let a = Value::list(vec![Value::Int(1)]);
        let b = Value::list(vec![Value::Int(1)]);
        assert!(!risp_eq(&a, &b));
        // Structural equality distinguishes proper from improper.
        assert!(!risp_equal(
            &Value::cons(Value::Int(1), Value::Int(2)),
            &Value::list(vec![Value::Int(1), Value::Int(2)]),
        ));
    }

    #[test]
    fn cross_type_eq_respects_i64_precision() {
        // 2^53 + 1 cannot be represented as f64, so it must not equal 2^53.0.
        assert!(!risp_eq(
            &Value::Int(9007199254740993),
            &Value::Float(9007199254740992.0)
        ));
        // An exactly representable integer/float pair compares equal.
        assert!(risp_eq(&Value::Int(2), &Value::Float(2.0)));
    }

    #[test]
    fn deep_structures_use_constant_rust_stack() {
        // Prove that building, comparing, AND dropping a deeply nested structure
        // all run iteratively: do it on a thread with a deliberately small
        // (256 KiB) stack. A recursive compare or a recursive `Drop` would
        // overflow it; the iterative work-stack implementations do not.
        fn nest(depth: usize, leaf: Value) -> Value {
            // Left-nested: each level is a pair whose car is the inner structure,
            // exercising the `car`-spine path of the iterative Drop.
            let mut v = leaf;
            for _ in 0..depth {
                v = Value::list(vec![v]);
            }
            v
        }

        let depth = 200_000;
        let outcome = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let a = nest(depth, Value::Int(1));
                let b = nest(depth, Value::Int(1));
                let eq_same = risp_equal(&a, &b);
                let c = nest(depth, Value::Int(2));
                let eq_diff = risp_equal(&a, &c);
                // `a`, `b`, `c` drop here on this small-stack thread; the iterative
                // `Drop for Pair` must reclaim them without overflowing.
                (eq_same, eq_diff)
            })
            .expect("spawn small-stack thread")
            .join()
            .expect("build/compare/drop must not overflow its stack");

        assert!(outcome.0, "identical deep structures should be equal");
        assert!(
            !outcome.1,
            "differing innermost leaf should compare unequal"
        );
    }

    #[test]
    fn dropping_long_spine_does_not_overflow() {
        // A long PROPER list is a deep `cdr` spine; dropping it must be iterative.
        let big = Value::list((0..500_000).map(Value::Int).collect());
        drop(big); // must not overflow the (main-thread) stack
    }
}
