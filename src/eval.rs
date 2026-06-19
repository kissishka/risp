//! The interpreter core: an EXPLICIT-STACK evaluator (a small CEK-style machine).
//!
//! Evaluation never recurses on the Rust stack in proportion to the program's
//! structure. The machine carries an explicit `Vec` of continuation [`Frame`]s:
//! a tail call leaves that stack flat (constant space, as the old trampoline
//! did), while a deeply *nested* non-tail expression such as `(+ 1 (+ 1 (+ 1 …)))`
//! grows the heap `Vec` instead of the Rust call stack — so it cannot overflow.
//!
//! The control-flow special forms (`if`, `cond`, `let`, `and`, `or`, `begin`,
//! application) are realised as frames here; the value-building helpers
//! (`lambda`/`defmacro` construction, quasiquote, parameter parsing) live in
//! `specials.rs`.

use std::rc::Rc;

use crate::env::{Env, child};
use crate::error::{RispError, RispResult};
use crate::specials::{is_special, make_closure, make_macro, quasi};
use crate::value::{Closure, Value};

/// The machine's control register: either an expression to evaluate, or a value
/// being handed back to the top continuation [`Frame`].
enum St {
    Eval(Value, Env),
    Ret(Value),
}

/// A pending continuation. Given the value it was waiting for, each frame
/// decides the next [`St`] and may push further frames.
enum Frame {
    /// An application collecting `[operator, args…]`: `pending` operand
    /// expressions remain, `vals` are the values gathered so far.
    App {
        pending: Vec<Value>,
        vals: Vec<Value>,
        env: Env,
    },
    /// Implicit-begin body: `rest` forms remain; the last runs in tail position.
    Seq {
        rest: Vec<Value>,
        env: Env,
    },
    /// `if`: the branches, chosen once the test value arrives.
    If {
        conseq: Value,
        alt: Option<Value>,
        env: Env,
    },
    /// `def`: bind `name` to the evaluated value.
    Def {
        name: Rc<str>,
        env: Env,
    },
    /// `set!`: assign `name` to the evaluated value.
    Set {
        name: Rc<str>,
        env: Env,
    },
    /// `let`: collect binding values in the OUTER env, then bind and run the body.
    Let {
        names: Vec<Rc<str>>,
        pending: Vec<Value>,
        vals: Vec<Value>,
        body: Vec<Value>,
        env: Env,
    },
    /// `and` / `or`: short-circuit over the remaining operands.
    And {
        rest: Vec<Value>,
        env: Env,
    },
    Or {
        rest: Vec<Value>,
        env: Env,
    },
    /// `cond`: a clause's test is being evaluated; `body` runs if it is truthy.
    Cond {
        body: Vec<Value>,
        test_only: bool,
        rest: Vec<Value>,
        env: Env,
    },
    /// `macroexpand`: expand the evaluated datum without running it.
    MacroExpand {
        env: Env,
    },
}

/// Evaluate `expr` in `env` to a value, iteratively.
pub fn eval(expr: &Value, env: &Env) -> RispResult {
    run_loop(St::Eval(expr.clone(), env.clone()), Vec::new())
}

/// Apply an already-evaluated callable to already-evaluated `args`, iteratively.
/// Used by higher-order builtins (`map`/`filter`/`fold`) so they interoperate
/// with both closures and builtins.
pub fn apply(callable: &Value, args: Vec<Value>) -> RispResult {
    let mut stack = Vec::new();
    let st = apply_value(callable.clone(), args, &mut stack)?;
    run_loop(st, stack)
}

/// Evaluate a sequence of forms, returning the last value (Nil for empty).
pub fn eval_seq(forms: &[Value], env: &Env) -> RispResult {
    let mut result = Value::Nil;
    for form in forms {
        result = eval(form, env)?;
    }
    Ok(result)
}

/// The single drive loop: alternately evaluate an expression or feed a value to
/// the top frame, until the frame stack empties.
fn run_loop(mut st: St, mut stack: Vec<Frame>) -> RispResult {
    loop {
        st = match st {
            St::Eval(expr, env) => step_eval(expr, env, &mut stack)?,
            St::Ret(val) => match stack.pop() {
                None => return Ok(val),
                Some(frame) => step_return(frame, val, &mut stack)?,
            },
        };
    }
}

/// Begin evaluating `expr`: atoms self-evaluate, symbols are looked up, and a
/// list is a special form, a macro use, or an application.
fn step_eval(expr: Value, env: Env, stack: &mut Vec<Frame>) -> Result<St, RispError> {
    match expr {
        Value::Symbol(ref s) => env
            .borrow()
            .get(s)
            .map(St::Ret)
            .ok_or_else(|| RispError::UnboundSymbol(s.to_string())),
        Value::Pair(ref p) => {
            let head = p.car.clone();
            let rest = p.cdr.clone();
            if let Value::Symbol(sym) = &head {
                // Special-form dispatch happens BEFORE argument evaluation.
                if is_special(sym) {
                    let args = rest.list_vec()?;
                    return eval_special(sym, args, env, stack);
                }
                // A macro use expands (on UNEVALUATED operands) and the result
                // is evaluated in its place.
                if let Some(mac) = macro_lookup(sym, &env) {
                    let operands = rest.list_vec()?;
                    let expansion = expand_once(&mac, operands)?;
                    return Ok(St::Eval(expansion, env));
                }
            }
            // Ordinary application: evaluate the operator, then the operands.
            let operands = rest.list_vec()?;
            stack.push(Frame::App {
                pending: operands,
                vals: Vec::new(),
                env: env.clone(),
            });
            Ok(St::Eval(head, env))
        }
        // Everything else self-evaluates.
        other => Ok(St::Ret(other)),
    }
}

/// Hand `val` to a popped continuation `frame`, producing the next step.
fn step_return(frame: Frame, val: Value, stack: &mut Vec<Frame>) -> Result<St, RispError> {
    match frame {
        Frame::App {
            mut pending,
            mut vals,
            env,
        } => {
            vals.push(val);
            if pending.is_empty() {
                let callable = vals.remove(0);
                apply_value(callable, vals, stack)
            } else {
                let next = pending.remove(0);
                stack.push(Frame::App {
                    pending,
                    vals,
                    env: env.clone(),
                });
                Ok(St::Eval(next, env))
            }
        }
        Frame::Seq { mut rest, env } => {
            // `val` is a non-final form's result; discard it.
            let next = rest.remove(0);
            if rest.is_empty() {
                Ok(St::Eval(next, env)) // last form, tail position
            } else {
                stack.push(Frame::Seq {
                    rest,
                    env: env.clone(),
                });
                Ok(St::Eval(next, env))
            }
        }
        Frame::If { conseq, alt, env } => {
            if val.is_truthy() {
                Ok(St::Eval(conseq, env))
            } else if let Some(a) = alt {
                Ok(St::Eval(a, env))
            } else {
                Ok(St::Ret(Value::Nil))
            }
        }
        Frame::Def { name, env } => {
            let v = maybe_name_closure(val, &name);
            env.borrow_mut().define(name, v.clone());
            Ok(St::Ret(v))
        }
        Frame::Set { name, env } => {
            env.borrow_mut().set(&name, val.clone())?;
            Ok(St::Ret(val))
        }
        Frame::Let {
            names,
            mut pending,
            mut vals,
            body,
            env,
        } => {
            vals.push(val);
            if pending.is_empty() {
                // All binding values are in; open the child frame and bind.
                let frame = child(&env);
                {
                    let mut f = frame.borrow_mut();
                    for (n, v) in names.into_iter().zip(vals) {
                        f.define(n, v);
                    }
                }
                Ok(begin_sequence(body, frame, stack))
            } else {
                let next = pending.remove(0);
                stack.push(Frame::Let {
                    names,
                    pending,
                    vals,
                    body,
                    env: env.clone(),
                });
                Ok(St::Eval(next, env)) // binding values evaluate in the OUTER env
            }
        }
        Frame::And { mut rest, env } => {
            if !val.is_truthy() {
                return Ok(St::Ret(val)); // short-circuit
            }
            let next = rest.remove(0);
            if rest.is_empty() {
                Ok(St::Eval(next, env)) // last operand, tail position
            } else {
                stack.push(Frame::And {
                    rest,
                    env: env.clone(),
                });
                Ok(St::Eval(next, env))
            }
        }
        Frame::Or { mut rest, env } => {
            if val.is_truthy() {
                return Ok(St::Ret(val)); // short-circuit
            }
            let next = rest.remove(0);
            if rest.is_empty() {
                Ok(St::Eval(next, env))
            } else {
                stack.push(Frame::Or {
                    rest,
                    env: env.clone(),
                });
                Ok(St::Eval(next, env))
            }
        }
        Frame::Cond {
            body,
            test_only,
            rest,
            env,
        } => {
            if val.is_truthy() {
                if test_only {
                    Ok(St::Ret(val)) // a test-only clause returns the test value
                } else {
                    Ok(begin_sequence(body, env, stack))
                }
            } else {
                start_cond(rest, env, stack)
            }
        }
        Frame::MacroExpand { env } => Ok(St::Ret(macroexpand_full(val, &env)?)),
    }
}

/// Dispatch a special form: push the frames that realise its control flow.
fn eval_special(
    name: &str,
    args: Vec<Value>,
    env: Env,
    stack: &mut Vec<Frame>,
) -> Result<St, RispError> {
    match name {
        "quote" => {
            if args.len() != 1 {
                return Err(RispError::bad_form("quote", "expects exactly one argument"));
            }
            Ok(St::Ret(args.into_iter().next().unwrap()))
        }
        "quasiquote" => {
            if args.len() != 1 {
                return Err(RispError::bad_form(
                    "quasiquote",
                    "expects exactly one argument",
                ));
            }
            Ok(St::Ret(quasi(&args[0], 1, &env)?))
        }
        "if" => {
            if args.len() != 2 && args.len() != 3 {
                return Err(RispError::bad_form(
                    "if",
                    "expects (if test then) or (if test then else)",
                ));
            }
            let mut it = args.into_iter();
            let test = it.next().unwrap();
            let conseq = it.next().unwrap();
            let alt = it.next();
            stack.push(Frame::If {
                conseq,
                alt,
                env: env.clone(),
            });
            Ok(St::Eval(test, env))
        }
        "cond" => start_cond(args, env, stack),
        "def" => {
            if args.len() != 2 {
                return Err(RispError::bad_form("def", "expects (def name value)"));
            }
            let name = args[0]
                .as_sym()
                .map_err(|_| RispError::bad_form("def", "name must be a symbol"))?
                .clone();
            let value_expr = args.into_iter().nth(1).unwrap();
            stack.push(Frame::Def {
                name,
                env: env.clone(),
            });
            Ok(St::Eval(value_expr, env))
        }
        "set!" => {
            if args.len() != 2 {
                return Err(RispError::bad_form("set!", "expects (set! name value)"));
            }
            let name = args[0]
                .as_sym()
                .map_err(|_| RispError::bad_form("set!", "name must be a symbol"))?
                .clone();
            let value_expr = args.into_iter().nth(1).unwrap();
            stack.push(Frame::Set {
                name,
                env: env.clone(),
            });
            Ok(St::Eval(value_expr, env))
        }
        "lambda" | "fn" => Ok(St::Ret(make_closure(&args, &env)?)),
        "defmacro" => Ok(St::Ret(make_macro(&args, &env)?)),
        "macroexpand" => {
            if args.len() != 1 {
                return Err(RispError::bad_form(
                    "macroexpand",
                    "expects exactly one argument",
                ));
            }
            stack.push(Frame::MacroExpand { env: env.clone() });
            Ok(St::Eval(args.into_iter().next().unwrap(), env))
        }
        "let" => start_let(args, env, stack),
        "and" => start_and_or(args, env, stack, true),
        "or" => start_and_or(args, env, stack, false),
        "begin" => Ok(begin_sequence(args, env, stack)),
        _ => unreachable!("is_special gate ensures a known special-form name"),
    }
}

/// Begin a `cond` over `clauses`: evaluate the first clause's test (or run an
/// `else` body directly), arranging a [`Frame::Cond`] to resume on the result.
fn start_cond(mut clauses: Vec<Value>, env: Env, stack: &mut Vec<Frame>) -> Result<St, RispError> {
    if clauses.is_empty() {
        return Ok(St::Ret(Value::Nil));
    }
    let clause = clauses.remove(0);
    let parts = clause
        .list_vec()
        .map_err(|_| RispError::bad_form("cond", "each clause must be a list (test body...)"))?;
    if parts.is_empty() {
        return Err(RispError::bad_form("cond", "empty clause"));
    }
    let is_else = matches!(&parts[0], Value::Symbol(s) if &**s == "else");
    if is_else {
        return Ok(begin_sequence(parts[1..].to_vec(), env, stack));
    }
    let test = parts[0].clone();
    let body = parts[1..].to_vec();
    let test_only = body.is_empty();
    stack.push(Frame::Cond {
        body,
        test_only,
        rest: clauses,
        env: env.clone(),
    });
    Ok(St::Eval(test, env))
}

/// Begin a `let`: evaluate each binding value in the OUTER env (parallel
/// binding), then open the child frame and run the body.
fn start_let(args: Vec<Value>, env: Env, stack: &mut Vec<Frame>) -> Result<St, RispError> {
    if args.is_empty() {
        return Err(RispError::bad_form(
            "let",
            "expects (let ((name val)...) body...)",
        ));
    }
    let bindings = args[0]
        .list_vec()
        .map_err(|_| RispError::bad_form("let", "binding list must be a list"))?;
    let body = args[1..].to_vec();

    let mut names = Vec::with_capacity(bindings.len());
    let mut value_exprs = Vec::with_capacity(bindings.len());
    for binding in &bindings {
        let pair = binding
            .list_vec()
            .map_err(|_| RispError::bad_form("let", "each binding must be (name val)"))?;
        if pair.len() != 2 {
            return Err(RispError::bad_form(
                "let",
                "each binding must be (name val)",
            ));
        }
        names.push(
            pair[0]
                .as_sym()
                .map_err(|_| RispError::bad_form("let", "binding name must be a symbol"))?
                .clone(),
        );
        value_exprs.push(pair[1].clone());
    }

    if value_exprs.is_empty() {
        let frame = child(&env);
        return Ok(begin_sequence(body, frame, stack));
    }
    let first = value_exprs.remove(0);
    stack.push(Frame::Let {
        names,
        pending: value_exprs,
        vals: Vec::new(),
        body,
        env: env.clone(),
    });
    Ok(St::Eval(first, env))
}

/// Begin an `and`/`or`: empty → identity; otherwise evaluate the first operand
/// and arrange the short-circuit frame over the rest.
fn start_and_or(
    mut args: Vec<Value>,
    env: Env,
    stack: &mut Vec<Frame>,
    is_and: bool,
) -> Result<St, RispError> {
    if args.is_empty() {
        return Ok(St::Ret(if is_and {
            Value::Bool(true)
        } else {
            Value::Nil
        }));
    }
    let first = args.remove(0);
    if !args.is_empty() {
        stack.push(if is_and {
            Frame::And {
                rest: args,
                env: env.clone(),
            }
        } else {
            Frame::Or {
                rest: args,
                env: env.clone(),
            }
        });
    }
    Ok(St::Eval(first, env))
}

/// Arrange evaluation of an implicit-begin body: all forms in order, the last in
/// tail position (no frame). Empty body yields `()`.
fn begin_sequence(mut forms: Vec<Value>, env: Env, stack: &mut Vec<Frame>) -> St {
    if forms.is_empty() {
        return St::Ret(Value::Nil);
    }
    let first = forms.remove(0);
    if !forms.is_empty() {
        stack.push(Frame::Seq {
            rest: forms,
            env: env.clone(),
        });
    }
    St::Eval(first, env)
}

/// Apply an already-evaluated callable to evaluated `args`: a builtin returns a
/// value immediately; a closure binds its parameters and runs its body (in tail
/// position, so a tail call leaves the frame stack flat).
fn apply_value(callable: Value, args: Vec<Value>, stack: &mut Vec<Frame>) -> Result<St, RispError> {
    match callable {
        Value::Builtin(b) => (b.func)(&args).map(St::Ret),
        Value::Closure(c) => {
            let frame = child(&c.env);
            bind_params(&c, &args, &frame)?;
            // Fast path for the common single-form body: tail-evaluate it with no
            // sequence frame and no body clone.
            if c.body.len() == 1 {
                Ok(St::Eval(c.body[0].clone(), frame))
            } else {
                Ok(begin_sequence(c.body.to_vec(), frame, stack))
            }
        }
        other => Err(RispError::NotCallable(other.to_string())),
    }
}

/// Bind `args` to a closure's parameters in `frame`, after an arity check.
fn bind_params(c: &Closure, args: &[Value], frame: &Env) -> Result<(), RispError> {
    let name: &str = c.name.as_deref().unwrap_or("lambda");
    let fixed = c.params.len();
    if c.rest.is_some() {
        if args.len() < fixed {
            return Err(RispError::arity(
                name,
                format!("at least {fixed}"),
                args.len(),
            ));
        }
    } else if args.len() != fixed {
        return Err(RispError::arity(name, fixed.to_string(), args.len()));
    }

    let mut f = frame.borrow_mut();
    for (param, value) in c.params.iter().zip(args.iter()) {
        f.define(param.clone(), value.clone());
    }
    if let Some(rest_name) = &c.rest {
        f.define(rest_name.clone(), Value::list(args[fixed..].to_vec()));
    }
    Ok(())
}

/// If `sym` is bound to a macro in `env`, return its [`Closure`].
fn macro_lookup(sym: &str, env: &Env) -> Option<Rc<Closure>> {
    match env.borrow().get(sym) {
        Some(Value::Macro(m)) => Some(m),
        _ => None,
    }
}

/// Give an anonymous closure the `name` it is being bound to (so arity errors
/// can report it); other values pass through unchanged.
fn maybe_name_closure(val: Value, name: &Rc<str>) -> Value {
    if let Value::Closure(c) = &val
        && c.name.is_none()
    {
        return Value::Closure(Rc::new(Closure {
            name: Some(name.clone()),
            params: c.params.clone(),
            rest: c.rest.clone(),
            body: c.body.clone(),
            env: c.env.clone(),
        }));
    }
    val
}

/// Expand a macro use ONCE: bind the macro's parameters to the raw `operands`
/// (unevaluated forms) and run its body to produce the replacement code.
pub fn expand_once(mac: &Closure, operands: Vec<Value>) -> RispResult {
    let frame = child(&mac.env);
    bind_params(mac, &operands, &frame)?;
    eval_seq(&mac.body, &frame)
}

/// Repeatedly expand `form` while its operator is a macro, returning the final
/// macro-free form WITHOUT evaluating it (used by `macroexpand`).
pub fn macroexpand_full(mut form: Value, env: &Env) -> RispResult {
    loop {
        let (head, rest) = match &form {
            Value::Pair(p) => (p.car.clone(), p.cdr.clone()),
            _ => return Ok(form),
        };
        let Value::Symbol(sym) = &head else {
            return Ok(form);
        };
        if is_special(sym) {
            return Ok(form);
        }
        match macro_lookup(sym, env) {
            Some(mac) => {
                let operands = rest.list_vec()?;
                form = expand_once(&mac, operands)?;
            }
            None => return Ok(form),
        }
    }
}

/// FULLY and RECURSIVELY expand every macro use in `form` (head position, at
/// every depth) against the macros bound in `env`, returning a macro-free tree.
///
/// This is the compile-time analogue of the tree-walker's LAZY expansion: the
/// tree-walker only ever expands a macro it actually reaches (always in operator
/// position), so to hand a macro-free tree to the bytecode compiler we walk the
/// whole AST and expand each operator-position macro to a fixed point before
/// descending into its result. The walk descends into ordinary subforms but
/// leaves QUOTED data untouched (`(quote …)` and the reader's `'…`), because the
/// tree-walker never evaluates — and so never macroexpands — quoted data. A
/// `quasiquote` is likewise left intact for the tree-walker's `quasi` to handle
/// (and the bytecode compiler rejects a surviving `quasiquote` exactly as before).
///
/// Recurses on AST nesting depth only (like the compiler itself), not on list
/// length: the spine of each list is walked iteratively.
pub fn expand_all(form: &Value, env: &Env) -> RispResult {
    // Not a list -> nothing to expand (atoms, including symbols, are literal here).
    let Value::Pair(_) = form else {
        return Ok(form.clone());
    };

    // Expand the operator position to a fixed point FIRST, so a macro that
    // expands into another macro use is fully resolved before we descend.
    let mut cur = form.clone();
    loop {
        let Value::Pair(p) = &cur else {
            // A macro expanded into a non-list (e.g. an atom); done.
            return expand_atom_or_self(&cur, env);
        };
        let head = p.car.clone();
        let Value::Symbol(sym) = &head else {
            break; // operator is not a symbol -> not a macro use; go descend
        };
        // `quote` shields its datum from any expansion (so does the reader's `'`).
        if &**sym == "quote" {
            return Ok(cur);
        }
        if is_special(sym) {
            break; // a special form is never a macro; descend into its subforms
        }
        match macro_lookup(sym, env) {
            Some(mac) => {
                let operands = p.cdr.list_vec()?;
                cur = expand_once(&mac, operands)?;
            }
            None => break, // ordinary application; descend into operator + operands
        }
    }

    // `cur` is now a list whose operator is NOT a macro use: descend into every
    // element (operator and operands), expanding macros nested inside them. The
    // spine is walked iteratively so a long body/argument list does not recurse.
    let Value::Pair(_) = &cur else {
        return expand_atom_or_self(&cur, env);
    };
    let mut elems: Vec<Value> = Vec::new();
    let mut spine = cur.clone();
    let tail = loop {
        match spine {
            Value::Pair(p) => {
                elems.push(expand_all(&p.car, env)?);
                spine = p.cdr.clone();
            }
            Value::Nil => break Value::Nil,
            // Improper tail (e.g. a dotted form): expand it too, keep it dotted.
            other => break expand_all(&other, env)?,
        }
    };
    Ok(Value::list_with_tail(elems, tail))
}

/// Helper for [`expand_all`]: a non-pair produced by expansion is itself literal
/// here, returned as-is (kept as a separate fn so the recursion reads cleanly).
fn expand_atom_or_self(v: &Value, _env: &Env) -> RispResult {
    Ok(v.clone())
}
