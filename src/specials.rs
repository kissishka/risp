//! Special-form helpers used by the evaluator: keyword classification, parameter
//! parsing, closure/macro construction, and quasiquote expansion.
//!
//! The CONTROL FLOW of special forms (`if`/`cond`/`let`/`and`/`or`/`begin` and
//! application) lives in the explicit-stack machine in `eval.rs`. This module
//! holds the pieces that build a value or are pure syntactic transforms.

use std::rc::Rc;

use crate::env::Env;
use crate::error::RispError;
use crate::eval::eval;
use crate::value::{Closure, Value};

/// A parsed lambda parameter spec: fixed positional parameters plus an optional
/// variadic rest binding.
type ParamSpec = (Vec<Rc<str>>, Option<Rc<str>>);

/// Whether `name` is a reserved special-form keyword. Checked before macro use
/// and ordinary application, so these names cannot be shadowed as operators.
pub fn is_special(name: &str) -> bool {
    matches!(
        name,
        "quote"
            | "quasiquote"
            | "if"
            | "cond"
            | "def"
            | "set!"
            | "lambda"
            | "fn"
            | "defmacro"
            | "macroexpand"
            | "let"
            | "and"
            | "or"
            | "begin"
    )
}

/// `(lambda (params...) body...)`, `(lambda (a b . rest) body...)`, or
/// `(lambda all-args body...)` → a closure value capturing `env`.
pub fn make_closure(args: &[Value], env: &Env) -> Result<Value, RispError> {
    if args.is_empty() {
        return Err(RispError::bad_form(
            "lambda",
            "expects (lambda (params) body...)",
        ));
    }
    let (params, rest) = parse_params("lambda", &args[0])?;
    let body: Vec<Value> = args[1..].to_vec();
    if body.is_empty() {
        return Err(RispError::bad_form("lambda", "body must not be empty"));
    }
    Ok(Value::Closure(Rc::new(Closure {
        name: None,
        params,
        rest,
        body: Rc::new(body),
        env: env.clone(),
    })))
}

/// `(defmacro name (params) body...)` → builds a macro (a closure invoked on its
/// UNEVALUATED operands at expansion time), binds it in `env`, and returns it.
pub fn make_macro(args: &[Value], env: &Env) -> Result<Value, RispError> {
    if args.len() < 3 {
        return Err(RispError::bad_form(
            "defmacro",
            "expects (defmacro name (params) body...)",
        ));
    }
    let name = args[0]
        .as_sym()
        .map_err(|_| RispError::bad_form("defmacro", "name must be a symbol"))?
        .clone();
    let (params, rest) = parse_params("defmacro", &args[1])?;
    let body: Vec<Value> = args[2..].to_vec();

    let closure = Closure {
        name: Some(name.clone()),
        params,
        rest,
        body: Rc::new(body),
        env: env.clone(),
    };
    let macro_val = Value::Macro(Rc::new(closure));
    env.borrow_mut().define(name, macro_val.clone());
    Ok(macro_val)
}

/// Parse a lambda/defmacro parameter list into `(fixed params, optional rest)`.
///
/// Accepts a proper list `(a b c)`, a dotted list `(a b . rest)` (the reader
/// produces an improper list), or a bare symbol `args` (binds ALL arguments).
pub fn parse_params(form: &'static str, spec: &Value) -> Result<ParamSpec, RispError> {
    let mut params: Vec<Rc<str>> = Vec::new();
    let mut rest: Option<Rc<str>> = None;
    let mut cur = spec.clone();
    loop {
        match cur {
            Value::Nil => break,
            Value::Pair(p) => {
                let s = p.car.as_sym().map_err(|_| {
                    RispError::bad_form(
                        form,
                        format!("parameter must be a symbol, got {}", p.car.type_name()),
                    )
                })?;
                params.push(s.clone());
                cur = p.cdr.clone();
            }
            Value::Symbol(s) => {
                // Dotted/whole-list rest binding.
                rest = Some(s);
                break;
            }
            other => {
                return Err(RispError::bad_form(
                    form,
                    format!("parameter list must be symbols, got {}", other.type_name()),
                ));
            }
        }
    }
    Ok((params, rest))
}

/// Build the value of a quasiquote template at unquote `depth` (1 at the
/// outermost `quasiquote`): `,x` is replaced by the value of `x`, `,@x` splices
/// the elements of the list `x`, and nested quasiquotes raise the depth so only
/// the innermost-matching unquotes fire.
pub fn quasi(template: &Value, depth: usize, env: &Env) -> Result<Value, RispError> {
    // Atoms are literal.
    if !matches!(template, Value::Pair(_)) {
        return Ok(template.clone());
    }

    // `,x` — fire at depth 1, otherwise peel one level and rebuild.
    if let Some(inner) = tagged(template, "unquote") {
        return if depth == 1 {
            eval(&inner, env)
        } else {
            Ok(retag("unquote", quasi(&inner, depth - 1, env)?))
        };
    }
    // Nested `` `x `` raises the depth.
    if let Some(inner) = tagged(template, "quasiquote") {
        return Ok(retag("quasiquote", quasi(&inner, depth + 1, env)?));
    }

    // A general list: walk the spine, handling `,@x` in element position and an
    // unquote/quasiquote form appearing as a dotted tail.
    let mut out: Vec<Value> = Vec::new();
    let mut cur = template.clone();
    loop {
        // A dotted tail that is itself `,x` / `` `x ``.
        if tagged(&cur, "unquote").is_some() || tagged(&cur, "quasiquote").is_some() {
            let tail = quasi(&cur, depth, env)?;
            return Ok(Value::list_with_tail(out, tail));
        }
        // `,@x` in dotted-tail (or top-level) position: splicing is only defined
        // in a list ELEMENT position, so it is an error at the active level and
        // is merely peeled one level deeper.
        if let Some(inner) = tagged(&cur, "unquote-splicing") {
            if depth == 1 {
                return Err(RispError::bad_form(
                    "quasiquote",
                    "unquote-splicing is only valid in a list element position",
                ));
            }
            let tail = retag("unquote-splicing", quasi(&inner, depth - 1, env)?);
            return Ok(Value::list_with_tail(out, tail));
        }
        match cur {
            Value::Pair(p) => {
                let car = p.car.clone();
                if let Some(inner) = tagged(&car, "unquote-splicing") {
                    if depth == 1 {
                        let spliced = eval(&inner, env)?;
                        let elems = spliced.list_vec().map_err(|_| {
                            RispError::bad_form("quasiquote", "unquote-splicing expects a list")
                        })?;
                        out.extend(elems);
                    } else {
                        out.push(retag("unquote-splicing", quasi(&inner, depth - 1, env)?));
                    }
                } else {
                    out.push(quasi(&car, depth, env)?);
                }
                cur = p.cdr.clone();
            }
            Value::Nil => return Ok(Value::list(out)),
            other => return Ok(Value::list_with_tail(out, quasi(&other, depth, env)?)),
        }
    }
}

/// If `v` is the two-element form `(tag inner)`, return `inner`.
fn tagged(v: &Value, tag: &str) -> Option<Value> {
    if let Value::Pair(p) = v
        && let Value::Symbol(s) = &p.car
        && &**s == tag
        && let Value::Pair(p2) = &p.cdr
        && matches!(p2.cdr, Value::Nil)
    {
        return Some(p2.car.clone());
    }
    None
}

/// Rebuild `(tag inner)` (used when a nested quasiquote keeps an unquote form).
fn retag(tag: &str, inner: Value) -> Value {
    Value::list(vec![Value::Symbol(Rc::from(tag)), inner])
}
