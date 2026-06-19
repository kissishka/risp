//! Optional Cranelift-backed native JIT for the **integer subset**.
//!
//! Compiled only under `--features jit`. This is the engine behind `risp --jit
//! FILE`: it runs the program on the [bytecode VM](crate::vm), but first compiles
//! every eligible *integer* function to native machine code with Cranelift and
//! stamps the entry onto its [`Function`] proto. At a call boundary the VM, when
//! the callee has native code and every argument is an `Int`, jumps straight into
//! machine code — a recursive integer function then runs entirely natively, never
//! re-entering the interpreter loop.
//!
//! ## What is eligible
//!
//! To keep the JIT *provably* equivalent to the tree-walker, the eligible subset
//! is deliberately small and **self-contained**: a top-level `(def NAME (lambda
//! (p…) BODY))` qualifies when
//!
//! * it is non-variadic and bound exactly once (never `set!`),
//! * `BODY` is built only from: integer/boolean literals, parameters and
//!   `let`-locals, 3-armed `if`, the 2-ary primitives `+ - *` (checked-overflow)
//!   and `< > <= >= =`, `let` (parallel `Int` bindings), `cond` (with a final
//!   `else` and all-`Bool` tests), `and`/`or` (all-`Bool` operands), and **calls
//!   to itself**,
//! * and the body type-checks in `{Int, Bool}` (parameters and `let`-locals are
//!   `Int`).
//!
//! Anything else — cross-function calls, lists, strings, closures, redefined
//! operators, a `cond` without `else` or with an `Int` test, an `and`/`or` over
//! non-`Bool` operands — makes the function ineligible, and it simply runs on the
//! VM/tree-walker as before. The integer subset is closed under `i64`, so the JIT
//! never has to box a value mid-execution.
//!
//! ## Semantics preserved
//!
//! * **Checked arithmetic.** `+ - *` are emitted with inline signed-overflow
//!   detection; on overflow the native code records a trap and the boundary
//!   raises the *same* `"integer overflow"` error the builtin would — never a
//!   silent wrap.
//! * **Constant-space tail recursion.** A function tail-calling *itself* compiles
//!   to a loop back-edge, so it runs in constant native stack (matching the VM's
//!   tail-call optimisation), while non-tail self-recursion uses ordinary native
//!   calls (like `fib`).

use std::collections::HashSet;
use std::mem;
use std::rc::Rc;

use cranelift::codegen::Context;
use cranelift::codegen::ir::{BlockArg, FuncRef, UserFuncName};
use cranelift::prelude::{
    AbiParam, Block, Configurable, FunctionBuilder, FunctionBuilderContext, InstBuilder, IntCC,
    MemFlags, Value as ClValue, Variable, settings, types,
};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};

use crate::bytecode::{Function, JitEntry};
use crate::compiler;
use crate::error::{RispError, RispResult};
use crate::parser;
use crate::specials::parse_params;
use crate::value::Value;
use crate::vm;

/// Trap code stored in [`JitCtx::errkind`] for an `i64` overflow.
const ERR_OVERFLOW: i64 = 1;
/// Trap code meaning "native recursion got too deep — re-run this call on the
/// heap-stack VM" (a deopt, not an error). See [`invoke`] / the depth guard.
const ERR_DEOPT: i64 = 2;

/// Native recursion-depth ceiling before a function with a non-tail self-call
/// deopts to the VM. Far below the point where the C stack overflows (~250k
/// frames on a default 8 MiB stack), with a wide margin for larger frames, yet
/// deep enough that ordinary non-tail recursion stays native. Only *guarded*
/// functions (those that recurse non-tail) pay for this check at all.
const DEPTH_LIMIT: i64 = 10_000;

/// The per-call context the native code reads/writes. `#[repr(C)]` so its field
/// offsets (`trapped` @ 0, `errkind` @ 8, `depth` @ 16) match the byte offsets the
/// compiled code loads/stores.
#[repr(C)]
struct JitCtx {
    trapped: i64,
    errkind: i64,
    depth: i64,
}

// =============================================================================
// Call boundary (invoked from the VM)
// =============================================================================

/// Invoke a JIT-compiled function from the VM. The caller guarantees `args` are
/// all [`Value::Int`] and `args.len() == entry.arity`.
///
/// Returns `Ok(Some(value))` on success, `Err` for a trap (overflow), or
/// `Ok(None)` for a **deopt** — native recursion exceeded [`DEPTH_LIMIT`], so the
/// caller must re-run this call on the heap-stack VM instead (the native result
/// is meaningless). Deopt keeps the JIT behaviorally identical to the tree-walker
/// even for unbounded non-tail recursion, which the C stack cannot hold.
pub(crate) fn invoke(entry: JitEntry, args: &[Value]) -> Result<Option<Value>, RispError> {
    let int = |i: usize| -> i64 {
        match &args[i] {
            Value::Int(n) => *n,
            // The VM checks int-ness before ever calling here.
            _ => unreachable!("jit boundary invoked with a non-int argument"),
        }
    };
    let mut ctx = JitCtx {
        trapped: 0,
        errkind: 0,
        depth: 0,
    };
    let cx = &mut ctx as *mut JitCtx;
    let p = entry.ptr;
    // SAFETY: `p` is a finalized native function compiled by `compile_one` with
    // exactly the ABI `extern "C" fn(*mut JitCtx, i64 × arity) -> i64`, kept alive
    // by the `JITModule` that the running `run_str` owns; `arity` matches.
    let r: i64 = unsafe {
        match entry.arity {
            0 => mem::transmute::<*const u8, extern "C" fn(*mut JitCtx) -> i64>(p)(cx),
            1 => mem::transmute::<*const u8, extern "C" fn(*mut JitCtx, i64) -> i64>(p)(cx, int(0)),
            2 => mem::transmute::<*const u8, extern "C" fn(*mut JitCtx, i64, i64) -> i64>(p)(
                cx,
                int(0),
                int(1),
            ),
            3 => mem::transmute::<*const u8, extern "C" fn(*mut JitCtx, i64, i64, i64) -> i64>(p)(
                cx,
                int(0),
                int(1),
                int(2),
            ),
            4 => {
                mem::transmute::<*const u8, extern "C" fn(*mut JitCtx, i64, i64, i64, i64) -> i64>(
                    p,
                )(cx, int(0), int(1), int(2), int(3))
            }
            _ => unreachable!("jit arity is capped at 4 during eligibility"),
        }
    };
    if ctx.trapped != 0 {
        return match ctx.errkind {
            // Recursion got too deep for the C stack: signal the VM to re-run
            // this call on its heap stack (NOT an error — the tree-walker would
            // succeed here).
            ERR_DEOPT => Ok(None),
            // Otherwise an i64 overflow; match the builtin's exact typed error.
            _ => Err(RispError::Custom("integer overflow".into())),
        };
    }
    Ok(Some(if entry.ret_bool {
        Value::Bool(r != 0)
    } else {
        Value::Int(r)
    }))
}

// =============================================================================
// Entry points (`risp --jit`)
// =============================================================================

/// Read and run a `.lisp` file on the JIT-accelerated VM (file semantics: output
/// only via explicit I/O builtins; the final value is discarded).
pub fn run_file(path: &str) -> Result<(), RispError> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| RispError::Custom(format!("cannot read {path}: {e}")))?;
    run_str(&src)?;
    Ok(())
}

/// Parse, compile, JIT the integer functions, and run `src`, returning the last
/// value.
pub fn run_str(src: &str) -> RispResult {
    let forms = parser::parse_all(src)?;
    // Expand user macros up front (the compiler/JIT do not implement `defmacro`),
    // so the eligibility analysis and codegen below see the SAME macro-free tree
    // the tree-walker would. This is what lets a fusion macro that expands into a
    // self-contained integer loop be JIT-compiled to native code.
    let forms = vm::expand_program(&forms)?;
    // Load the prelude (compiled to bytecode) into globals first, so `--jit`
    // programs can use `fold`/`map`/`filter` and the string helpers. The same
    // `Globals` is then threaded through the user program, so intern ids stay
    // consistent. The prelude is list code (not integer-eligible), so it is left
    // as bytecode; only the USER forms below are offered to the JIT.
    let mut globals = vm::globals_with_prelude()?;
    let main = compiler::compile_program(&forms, &mut globals)?;
    // Compile eligible integer functions to native code and stamp the entries
    // onto the matching protos. `_module` owns the executable memory the entries
    // point into; it must outlive `vm::run`.
    let _module = compile_all(&forms, &main)?;
    vm::run(main, &mut globals)
}

// =============================================================================
// Eligibility analysis (per function, self-contained integer subset)
// =============================================================================

/// Static type of an integer-subset expression.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Ty {
    Int,
    Bool,
}

/// A top-level function chosen for JIT compilation.
struct FnDef {
    name: Rc<str>,
    params: Vec<Rc<str>>,
    body: Value,
    /// Return type (so the boundary reboxes the `i64` as `Int` or `Bool`).
    ret: Ty,
    /// Whether the body contains a self-call in NON-tail position (which compiles
    /// to a native `call` and grows the C stack). Such functions get a runtime
    /// recursion-depth guard that deopts to the VM; tail-only / non-recursive
    /// functions skip it entirely (no per-call overhead).
    guarded: bool,
}

const ARITH_OPS: [&str; 3] = ["+", "-", "*"];
const CMP_OPS: [&str; 5] = ["<", ">", "<=", ">=", "="];

fn is_arith(h: &str) -> bool {
    ARITH_OPS.contains(&h)
}
fn is_cmp(h: &str) -> bool {
    CMP_OPS.contains(&h)
}

/// Decompose a form into `(head-symbol, args)` when its head is a symbol.
fn as_call(v: &Value) -> Option<(Rc<str>, Vec<Value>)> {
    let parts = v.list_vec().ok()?;
    let (head, rest) = parts.split_first()?;
    if let Value::Symbol(s) = head {
        Some((s.clone(), rest.to_vec()))
    } else {
        None
    }
}

/// Collect the names that are `def`'d more than once or `set!` anywhere (walking
/// the whole AST). Such names are not safely specializable.
fn unstable_names(forms: &[Value]) -> HashSet<String> {
    let mut def_count: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut mutated: HashSet<String> = HashSet::new();
    let mut work: Vec<Value> = forms.to_vec();
    while let Some(v) = work.pop() {
        if let Value::Pair(p) = &v {
            if let Value::Symbol(head) = &p.car
                && let Value::Pair(rest) = &p.cdr
                && let Value::Symbol(name) = &rest.car
            {
                if &**head == "def" {
                    *def_count.entry(name.to_string()).or_insert(0) += 1;
                } else if &**head == "set!" {
                    mutated.insert(name.to_string());
                }
            }
            work.push(p.car.clone());
            work.push(p.cdr.clone());
        }
    }
    let mut out = mutated;
    out.extend(
        def_count
            .into_iter()
            .filter(|(_, c)| *c > 1)
            .map(|(n, _)| n),
    );
    out
}

/// The inline operators the program redefines (`def`/`set!`), which therefore
/// must NOT be treated as primitives by the JIT (mirrors the bytecode compiler).
fn redefined_ops(forms: &[Value]) -> HashSet<String> {
    let mut found = HashSet::new();
    let mut work: Vec<Value> = forms.to_vec();
    while let Some(v) = work.pop() {
        if let Value::Pair(p) = &v {
            if let Value::Symbol(head) = &p.car
                && (&**head == "def" || &**head == "set!")
                && let Value::Pair(rest) = &p.cdr
                && let Value::Symbol(name) = &rest.car
                && (is_arith(name) || is_cmp(name))
            {
                found.insert(name.to_string());
            }
            work.push(p.car.clone());
            work.push(p.cdr.clone());
        }
    }
    found
}

/// Collect every `(def NAME (lambda …))` form that binds a GLOBAL, descending
/// through the positions that do NOT open a new scope: a `begin` body and the
/// operands of an ordinary call. This is exactly where the VM emits `SetGlobal`,
/// so a `def` found here names a global proto that [`stamp_protos`] can attach
/// native code to — whether it was written at top level or produced by a fusion
/// macro that expands into `(begin (def <loop> …) (<loop> …))` and was then used
/// as an argument, e.g. `(print (sum-of …))`.
///
/// The walk deliberately STOPS at scope-introducing forms — it does not descend
/// into a `lambda` body, a `let`/`let`-binding, or a `quote` — so a `def` that
/// the VM would make a LOCAL (inside a closure) is never mistaken for a global
/// and offered to the JIT. Recurses on AST nesting depth only.
fn collect_global_defs(forms: &[Value], out: &mut Vec<Value>) {
    for form in forms {
        let Some((head, args)) = as_call(form) else {
            continue;
        };
        match &*head {
            // A binding of a global: record it, then look INSIDE its value too
            // (the value is still global-scope here), so an immediately-invoked
            // def chain is fully collected.
            "def" if args.len() == 2 => {
                out.push(form.clone());
                collect_global_defs(&args[1..2], out);
            }
            // Scope-introducing or data forms: do not descend (their inner `def`s
            // would be locals, not globals — never JIT globals).
            "lambda" | "fn" | "let" | "quote" | "quasiquote" | "defmacro" | "set!" => {}
            // `begin` and any ordinary call: every argument is evaluated in the
            // SAME (global) scope, so descend into all of them.
            _ => collect_global_defs(&args, out),
        }
    }
}

/// Per-function eligibility + return type. Returns the [`FnDef`]s to JIT.
fn analyze(forms: &[Value]) -> Vec<FnDef> {
    // Gather every global-binding `(def NAME (lambda …))` reachable without
    // crossing a new scope, so a fusion macro's loop `def` is found wherever the
    // macro was used (top level, inside a `begin`, or as a call argument). The
    // name-stability and redefined-operator scans already walk the WHOLE AST, so
    // they keep operating on the original forms.
    let mut candidates: Vec<Value> = Vec::new();
    collect_global_defs(forms, &mut candidates);
    let unstable = unstable_names(forms);
    let redefined = redefined_ops(forms);
    let mut out = Vec::new();
    for form in &candidates {
        let Some((head, args)) = as_call(form) else {
            continue;
        };
        if &*head != "def" || args.len() != 2 {
            continue;
        }
        let Value::Symbol(name) = &args[0] else {
            continue;
        };
        // The value must be a directly-written lambda.
        let Some((lh, largs)) = as_call(&args[1]) else {
            continue;
        };
        if &*lh != "lambda" && &*lh != "fn" {
            continue;
        }
        if largs.is_empty() {
            continue;
        }
        let Ok((params, rest)) = parse_params("lambda", &largs[0]) else {
            continue;
        };
        // Constraints: fixed arity ≤ 4, single-expression body, stable binding.
        if rest.is_some() || params.len() > 4 || largs.len() != 2 {
            continue;
        }
        if unstable.contains(&**name) {
            continue;
        }
        let body = largs[1].clone();
        let checker = Checker {
            self_name: name,
            arity: params.len(),
            redefined: &redefined,
        };
        // Try each return type as a fixed point for self-calls; accept the first
        // under which the body type-checks to exactly that type. The initial
        // scope is the parameters (all `Int`).
        let ret = [Ty::Int, Ty::Bool]
            .into_iter()
            .find(|&guess| checker.check(&body, guess, &mut params.clone()) == Some(guess));
        if let Some(ret) = ret {
            let guarded = has_nontail_selfcall(&body, name, true);
            out.push(FnDef {
                name: name.clone(),
                params,
                body,
                ret,
                guarded,
            });
        }
    }
    out
}

/// Whether `expr` (evaluated in `tail` position or not) contains a self-call to
/// `self_name` that lands in NON-tail position — i.e. a recursive call that
/// compiles to a native `call` and grows the C stack, rather than a tail-call
/// loop. Mirrors the tail/value split in [`Cg::tail`]/[`Cg::value`]: only the
/// branches of a tail `if` stay tail; everything else (operands, call arguments)
/// is value position.
fn has_nontail_selfcall(expr: &Value, self_name: &str, tail: bool) -> bool {
    let Some((head, args)) = as_call(expr) else {
        return false;
    };
    let nontail_any = |items: &[Value]| {
        items
            .iter()
            .any(|a| has_nontail_selfcall(a, self_name, false))
    };
    let head = &*head;
    if head == "if" && args.len() == 3 {
        // Condition is always value position; both branches inherit `tail`.
        has_nontail_selfcall(&args[0], self_name, false)
            || has_nontail_selfcall(&args[1], self_name, tail)
            || has_nontail_selfcall(&args[2], self_name, tail)
    } else if head == "let" && !args.is_empty() {
        // Binding values are value position; the body inherits `tail`.
        let bindings = args[0].list_vec().unwrap_or_default();
        bindings.iter().any(|b| {
            b.list_vec()
                .ok()
                .and_then(|p| p.into_iter().nth(1))
                .is_some_and(|v| has_nontail_selfcall(&v, self_name, false))
        }) || args[1..]
            .iter()
            .enumerate()
            .any(|(i, f)| has_nontail_selfcall(f, self_name, tail && i == args.len() - 2))
    } else if head == "cond" {
        // Each clause: the test (non-`else` clauses) is value position; the body's
        // last form inherits `tail`. `parts[1..]` is the body for both `(test
        // body...)` and `(else body...)`.
        args.iter().any(|clause| {
            let parts = clause.list_vec().unwrap_or_default();
            let is_else = matches!(parts.first(), Some(Value::Symbol(s)) if &**s == "else");
            let test_bad = !is_else
                && parts
                    .first()
                    .is_some_and(|t| has_nontail_selfcall(t, self_name, false));
            let body = if parts.is_empty() {
                &parts[..]
            } else {
                &parts[1..]
            };
            test_bad
                || body
                    .iter()
                    .enumerate()
                    .any(|(i, f)| has_nontail_selfcall(f, self_name, tail && i + 1 == body.len()))
        })
    } else if head == "and" || head == "or" {
        // `and`/`or` are compiled in value position, so every operand is non-tail.
        nontail_any(&args)
    } else if head == self_name {
        // A self-call in non-tail position is the hazard; its arguments are value
        // position and may themselves contain non-tail self-calls.
        !tail || nontail_any(&args)
    } else {
        // Primitive op (or anything else): all arguments are value position.
        nontail_any(&args)
    }
}

/// Type-checks one function body under a guessed self-return type. Returns the
/// body's type, or `None` if it uses anything outside the integer subset.
///
/// `scope` is the list of in-scope `Int` locals (parameters, then any active
/// `let` bindings); it is pushed/popped around `let` bodies so binding values are
/// checked in the OUTER scope (parallel binding) and shadowing resolves to the
/// innermost name.
struct Checker<'a> {
    self_name: &'a Rc<str>,
    arity: usize,
    redefined: &'a HashSet<String>,
}

impl Checker<'_> {
    /// Whether `head` is a usable primitive (not redefined, not shadowed by a
    /// local).
    fn is_primitive(&self, head: &str, scope: &[Rc<str>]) -> bool {
        (is_arith(head) || is_cmp(head))
            && !self.redefined.contains(head)
            && !scope.iter().any(|s| &**s == head)
    }

    fn check(&self, expr: &Value, self_ret: Ty, scope: &mut Vec<Rc<str>>) -> Option<Ty> {
        match expr {
            Value::Int(_) => Some(Ty::Int),
            Value::Bool(_) => Some(Ty::Bool),
            // Every in-scope local (param or `let` binding) is an `Int`.
            Value::Symbol(s) => scope.iter().any(|l| l == s).then_some(Ty::Int),
            Value::Pair(_) => {
                let (head, args) = as_call(expr)?;
                let head = &*head;
                match head {
                    "if" => {
                        if args.len() != 3 || self.check(&args[0], self_ret, scope)? != Ty::Bool {
                            return None;
                        }
                        let t = self.check(&args[1], self_ret, scope)?;
                        let e = self.check(&args[2], self_ret, scope)?;
                        (t == e).then_some(t)
                    }
                    "and" | "or" => self.check_and_or(&args, self_ret, scope),
                    "cond" => self.check_cond(&args, self_ret, scope),
                    "let" => self.check_let(&args, self_ret, scope),
                    _ if self.is_primitive(head, scope) => {
                        if args.len() != 2 {
                            return None;
                        }
                        for a in &args {
                            if self.check(a, self_ret, scope)? != Ty::Int {
                                return None;
                            }
                        }
                        Some(if is_arith(head) { Ty::Int } else { Ty::Bool })
                    }
                    _ if head == &**self.self_name && !scope.iter().any(|s| &**s == head) => {
                        // A call to ourselves: arity must match; args must be Int.
                        if args.len() != self.arity {
                            return None;
                        }
                        for a in &args {
                            if self.check(a, self_ret, scope)? != Ty::Int {
                                return None;
                            }
                        }
                        Some(self_ret)
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `(and ...)` / `(or ...)`: every operand must be `Bool` (so the JIT can
    /// branch on it — risp truthiness makes `Int(0)` truthy, which a raw `brif`
    /// would misread). Result is `Bool`. Empty is rejected (the empty identity is
    /// `#t`/`()`, not worth a special case — it falls back to the VM).
    fn check_and_or(&self, args: &[Value], self_ret: Ty, scope: &mut Vec<Rc<str>>) -> Option<Ty> {
        if args.is_empty() {
            return None;
        }
        for a in args {
            if self.check(a, self_ret, scope)? != Ty::Bool {
                return None;
            }
        }
        Some(Ty::Bool)
    }

    /// `(cond (test body...) ... (else body...))`: requires a final `else` (so the
    /// value is always typed, never the untyped `()` of an exhausted `cond`),
    /// every test `Bool`, every body non-empty, and all clause result types equal.
    fn check_cond(&self, clauses: &[Value], self_ret: Ty, scope: &mut Vec<Rc<str>>) -> Option<Ty> {
        let mut result: Option<Ty> = None;
        let mut saw_else = false;
        for clause in clauses {
            let parts = clause.list_vec().ok()?;
            if parts.is_empty() {
                return None;
            }
            let ty = if matches!(&parts[0], Value::Symbol(s) if &**s == "else") {
                saw_else = true;
                self.check_seq(&parts[1..], self_ret, scope)?
            } else {
                if self.check(&parts[0], self_ret, scope)? != Ty::Bool || parts.len() < 2 {
                    return None; // test must be Bool; test-only clauses unsupported
                }
                self.check_seq(&parts[1..], self_ret, scope)?
            };
            match result {
                None => result = Some(ty),
                Some(prev) if prev != ty => return None, // clause types must unify
                _ => {}
            }
            if saw_else {
                break; // later clauses are unreachable
            }
        }
        if saw_else { result } else { None }
    }

    /// `(let ((name val)...) body...)`: each value must be `Int` and is checked in
    /// the OUTER scope (parallel binding); the names then enter scope as `Int` for
    /// the body. Result is the body's type.
    fn check_let(&self, args: &[Value], self_ret: Ty, scope: &mut Vec<Rc<str>>) -> Option<Ty> {
        if args.is_empty() {
            return None;
        }
        let bindings = args[0].list_vec().ok()?;
        let mut names = Vec::with_capacity(bindings.len());
        for b in &bindings {
            let pair = b.list_vec().ok()?;
            if pair.len() != 2 {
                return None;
            }
            let name = pair[0].as_sym().ok()?.clone();
            // Parallel binding: value is checked in the scope WITHOUT the new names.
            if self.check(&pair[1], self_ret, scope)? != Ty::Int {
                return None;
            }
            names.push(name);
        }
        let depth = scope.len();
        scope.extend(names);
        let ty = self.check_seq(&args[1..], self_ret, scope);
        scope.truncate(depth);
        ty
    }

    /// Check an implicit-`begin` body: every form must type-check; the result type
    /// is the LAST form's (earlier forms are pure in this subset). Empty → `None`
    /// (an empty body yields `()`, which is untyped here).
    fn check_seq(&self, forms: &[Value], self_ret: Ty, scope: &mut Vec<Rc<str>>) -> Option<Ty> {
        let (last, init) = forms.split_last()?;
        for f in init {
            self.check(f, self_ret, scope)?;
        }
        self.check(last, self_ret, scope)
    }
}

// =============================================================================
// Cranelift codegen
// =============================================================================

fn jit_err<E: std::fmt::Display>(e: E) -> RispError {
    RispError::Custom(format!("jit: {e}"))
}

/// Compile every eligible function and stamp the native entries onto `main`'s
/// matching protos. Returns the owning module (kept alive for the whole run), or
/// `None` if nothing was eligible.
fn compile_all(forms: &[Value], main: &Rc<Function>) -> Result<Option<JITModule>, RispError> {
    let defs = analyze(forms);
    if defs.is_empty() {
        return Ok(None);
    }

    // Build the JIT module for the host.
    let mut flags = settings::builder();
    flags
        .set("use_colocated_libcalls", "false")
        .map_err(jit_err)?;
    flags.set("is_pic", "false").map_err(jit_err)?;
    flags.set("opt_level", "speed").map_err(jit_err)?;
    let isa_builder = cranelift_native::builder()
        .map_err(|m| RispError::Custom(format!("jit: host machine unsupported: {m}")))?;
    let isa = isa_builder
        .finish(settings::Flags::new(flags))
        .map_err(jit_err)?;
    let mut module = JITModule::new(JITBuilder::with_isa(isa, default_libcall_names()));
    let ptr_ty = module.target_config().pointer_type();

    let mut ctx = module.make_context();
    let mut fctx = FunctionBuilderContext::new();
    // (name, FuncId, arity, ret_bool); the code pointer is resolved post-finalize.
    let mut pending: Vec<(Rc<str>, FuncId, u8, bool)> = Vec::with_capacity(defs.len());

    for def in &defs {
        // Signature: extern "C" (ctx: ptr, params: i64…) -> i64.
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(ptr_ty));
        for _ in &def.params {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));

        let id = module
            .declare_function(&def.name, Linkage::Local, &sig)
            .map_err(jit_err)?;

        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());
        compile_one(&mut module, &mut ctx, &mut fctx, def, id)?;
        module.define_function(id, &mut ctx).map_err(jit_err)?;
        module.clear_context(&mut ctx);

        pending.push((
            def.name.clone(),
            id,
            def.params.len() as u8,
            def.ret == Ty::Bool,
        ));
    }

    module.finalize_definitions().map_err(jit_err)?;

    // Resolve each entry's real code pointer now that the module is finalized.
    let resolved: Vec<(Rc<str>, JitEntry)> = pending
        .into_iter()
        .map(|(name, id, arity, ret_bool)| {
            let ptr = module.get_finalized_function(id);
            (
                name,
                JitEntry {
                    ptr,
                    arity,
                    ret_bool,
                },
            )
        })
        .collect();
    stamp_protos(main, &resolved);

    Ok(Some(module))
}

/// Recursively install JIT entries onto the protos whose bound name matches.
fn stamp_protos(func: &Rc<Function>, entries: &[(Rc<str>, JitEntry)]) {
    for proto in &func.protos {
        if let Some(name) = proto.name.borrow().as_ref()
            && let Some((_, entry)) = entries.iter().find(|(n, _)| n == name)
        {
            proto.jit.set(Some(*entry));
        }
        stamp_protos(proto, entries);
    }
}

/// Codegen one eligible function into `ctx.func`.
fn compile_one(
    module: &mut JITModule,
    ctx: &mut Context,
    fctx: &mut FunctionBuilderContext,
    def: &FnDef,
    own_id: FuncId,
) -> Result<(), RispError> {
    let mut b = FunctionBuilder::new(&mut ctx.func, fctx);

    // A reference to ourselves for non-tail self-calls (e.g. `fib`).
    let self_ref = module.declare_func_in_func(own_id, b.func);

    let entry = b.create_block();
    b.append_block_params_for_function_params(entry);
    b.switch_to_block(entry);
    let block_params = b.block_params(entry).to_vec();
    let ctx_val = block_params[0];

    // Each parameter becomes a mutable Variable (so a self-tail-call can rebind
    // it and loop). Seeded from the entry block's ABI params.
    let mut vars = Vec::with_capacity(def.params.len());
    for (i, _p) in def.params.iter().enumerate() {
        let v = b.declare_var(types::I64);
        b.def_var(v, block_params[i + 1]);
        vars.push(v);
    }

    // Loop header (target of self-tail-calls), and two terminator blocks.
    let header = b.create_block();
    let trap_block = b.create_block();
    let bail_block = b.create_block();

    // Recursion-depth guard — emitted ONLY for functions that recurse non-tail
    // (those compile to a native `call` that grows the C stack). On entry, bump
    // ctx.depth; if it now exceeds DEPTH_LIMIT, deopt to the VM rather than risk a
    // C-stack overflow. `depth_entry` is this frame's pre-bump depth, restored at
    // every normal return so the counter tracks DEPTH, not call count.
    let depth_entry = if def.guarded {
        let d = b.ins().load(types::I64, MemFlags::trusted(), ctx_val, 16);
        let inc = b.ins().iconst(types::I64, 1);
        let d1 = b.ins().iadd(d, inc);
        b.ins().store(MemFlags::trusted(), d1, ctx_val, 16);
        let over = b.ins().icmp_imm(IntCC::SignedGreaterThan, d1, DEPTH_LIMIT);
        let deopt_block = b.create_block();
        brif(&mut b, over, deopt_block, header);
        // deopt_block: record a deopt and return a sentinel 0 (the VM re-runs us).
        b.switch_to_block(deopt_block);
        let one = b.ins().iconst(types::I64, 1);
        b.ins().store(MemFlags::trusted(), one, ctx_val, 0);
        let ek = b.ins().iconst(types::I64, ERR_DEOPT);
        b.ins().store(MemFlags::trusted(), ek, ctx_val, 8);
        let z = b.ins().iconst(types::I64, 0);
        b.ins().return_(&[z]);
        Some(d)
    } else {
        jump(&mut b, header);
        None
    };

    // trap_block: record an overflow trap into ctx and return a sentinel 0.
    b.switch_to_block(trap_block);
    let one = b.ins().iconst(types::I64, 1);
    b.ins().store(MemFlags::trusted(), one, ctx_val, 0);
    let ek = b.ins().iconst(types::I64, ERR_OVERFLOW);
    b.ins().store(MemFlags::trusted(), ek, ctx_val, 8);
    let z = b.ins().iconst(types::I64, 0);
    b.ins().return_(&[z]);

    // bail_block: a callee already set ctx.trapped; just propagate (return 0).
    b.switch_to_block(bail_block);
    let z = b.ins().iconst(types::I64, 0);
    b.ins().return_(&[z]);

    // Codegen the body in tail position, starting at the loop header. The initial
    // scope maps each parameter name to its Variable; `let` pushes/pops more.
    b.switch_to_block(header);
    let scope: Vec<(Rc<str>, Variable)> = def.params.iter().cloned().zip(vars.clone()).collect();
    let mut cg = Cg {
        b: &mut b,
        self_ref,
        self_name: &def.name,
        arity: def.params.len(),
        param_vars: &vars,
        scope,
        ctx_val,
        header,
        trap_block,
        bail_block,
        depth_entry,
    };
    cg.tail(&def.body)?;

    b.seal_all_blocks();
    b.finalize();
    Ok(())
}

/// Codegen state for one function body.
struct Cg<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    self_ref: FuncRef,
    self_name: &'a str,
    /// Fixed parameter count (for the self-tail-call arity check).
    arity: usize,
    /// The parameter Variables, rebound on a self-tail-call to loop.
    param_vars: &'a [Variable],
    /// In-scope locals (params, then active `let` bindings), innermost last.
    scope: Vec<(Rc<str>, Variable)>,
    ctx_val: ClValue,
    header: Block,
    trap_block: Block,
    bail_block: Block,
    /// This frame's pre-bump `ctx.depth` (Some iff the function is depth-guarded);
    /// restored at every normal return so the guard counts depth, not call count.
    depth_entry: Option<ClValue>,
}

impl Cg<'_, '_> {
    /// Resolve a name to its Variable (innermost binding wins, for `let` shadowing).
    fn lookup(&self, name: &str) -> Option<Variable> {
        self.scope
            .iter()
            .rev()
            .find(|(n, _)| &**n == name)
            .map(|(_, v)| *v)
    }

    /// Emit a normal return, first restoring `ctx.depth` for a guarded function so
    /// the recursion counter tracks live depth rather than total calls.
    fn emit_return(&mut self, v: ClValue) {
        if let Some(d) = self.depth_entry {
            self.b.ins().store(MemFlags::trusted(), d, self.ctx_val, 16);
        }
        self.b.ins().return_(&[v]);
    }

    /// Codegen `expr` in TAIL position: every path ends in a terminator (return,
    /// or a back-edge to the loop header for a self-tail-call).
    fn tail(&mut self, expr: &Value) -> Result<(), RispError> {
        if let Some((head, args)) = as_call(expr) {
            match &*head {
                "if" if args.len() == 3 => {
                    let cond = self.value(&args[0])?;
                    let then_b = self.b.create_block();
                    let else_b = self.b.create_block();
                    brif(self.b, cond, then_b, else_b);
                    self.b.switch_to_block(then_b);
                    self.tail(&args[1])?;
                    self.b.switch_to_block(else_b);
                    self.tail(&args[2])?;
                    return Ok(());
                }
                "let" => return self.let_form(&args, None),
                "cond" => return self.cond_tail(&args),
                // `and`/`or` are computed as a value, then returned.
                "and" => {
                    let v = self.and_or_value(&args, true)?;
                    self.emit_return(v);
                    return Ok(());
                }
                "or" => {
                    let v = self.and_or_value(&args, false)?;
                    self.emit_return(v);
                    return Ok(());
                }
                // Self tail-call → rebind params and loop (constant native stack).
                _ if &*head == self.self_name
                    && args.len() == self.arity
                    && self.lookup(&head).is_none() =>
                {
                    let mut newvals = Vec::with_capacity(args.len());
                    for a in &args {
                        newvals.push(self.value(a)?);
                    }
                    for (i, nv) in newvals.into_iter().enumerate() {
                        self.b.def_var(self.param_vars[i], nv);
                    }
                    jump(self.b, self.header);
                    return Ok(());
                }
                _ => {}
            }
        }
        // Any other tail expression: evaluate it and return the value.
        let v = self.value(expr)?;
        self.emit_return(v);
        Ok(())
    }

    /// Codegen `expr` in VALUE position, yielding one `i64` SSA value (booleans
    /// are represented as `0`/`1`).
    fn value(&mut self, expr: &Value) -> Result<ClValue, RispError> {
        match expr {
            Value::Int(n) => Ok(self.b.ins().iconst(types::I64, *n)),
            Value::Bool(bv) => Ok(self.b.ins().iconst(types::I64, i64::from(*bv))),
            Value::Symbol(s) => {
                let var = self
                    .lookup(s)
                    .expect("eligibility guarantees an in-scope local reference");
                Ok(self.b.use_var(var))
            }
            Value::Pair(_) => {
                let (head, args) = as_call(expr).expect("pair with symbol head");
                match &*head {
                    "if" => self.value_if(&args),
                    "cond" => self.cond_value(&args),
                    "and" => self.and_or_value(&args, true),
                    "or" => self.and_or_value(&args, false),
                    "let" => {
                        let mut out = None;
                        self.let_form(&args, Some(&mut out))?;
                        Ok(out.expect("let value produced"))
                    }
                    h if is_arith(h) => self.arith(h, &args),
                    h if is_cmp(h) => self.cmp(h, &args),
                    // The only remaining eligible form is a self-call.
                    _ => self.self_call(&args),
                }
            }
            _ => unreachable!("eligibility rejects this value"),
        }
    }

    /// Compile an implicit-`begin` body in VALUE position: evaluate every form (in
    /// order, for parity with the tree-walker), yielding the LAST form's value.
    fn value_body(&mut self, forms: &[Value]) -> Result<ClValue, RispError> {
        let (last, init) = forms.split_last().expect("eligibility: non-empty body");
        for f in init {
            self.value(f)?;
        }
        self.value(last)
    }

    /// Compile an implicit-`begin` body in TAIL position: all but the last for
    /// effect, the last in tail position (so it returns or self-tail-calls).
    fn tail_body(&mut self, forms: &[Value]) -> Result<(), RispError> {
        let (last, init) = forms.split_last().expect("eligibility: non-empty body");
        for f in init {
            self.value(f)?;
        }
        self.tail(last)
    }

    /// Compile `(let ((name val)...) body...)`. Values are evaluated in the OUTER
    /// scope (parallel binding) and bound to fresh Variables. With `out = None` the
    /// body is compiled in TAIL position; with `Some`, in VALUE position and the
    /// result is written through `out`.
    fn let_form(
        &mut self,
        args: &[Value],
        out: Option<&mut Option<ClValue>>,
    ) -> Result<(), RispError> {
        let bindings = args[0].list_vec()?;
        let mut new = Vec::with_capacity(bindings.len());
        for b in &bindings {
            let pair = b.list_vec()?;
            let name = pair[0].as_sym()?.clone();
            let val = self.value(&pair[1])?; // OUTER scope (names not yet visible)
            let var = self.b.declare_var(types::I64);
            self.b.def_var(var, val);
            new.push((name, var));
        }
        let depth = self.scope.len();
        self.scope.extend(new);
        let body = &args[1..];
        match out {
            None => self.tail_body(body)?,
            Some(slot) => *slot = Some(self.value_body(body)?),
        }
        self.scope.truncate(depth);
        Ok(())
    }

    /// `cond` in VALUE position: a result Variable merged from each clause. The
    /// checker guarantees a final `else`, so every path defines the result.
    fn cond_value(&mut self, clauses: &[Value]) -> Result<ClValue, RispError> {
        let rv = self.b.declare_var(types::I64);
        let merge = self.b.create_block();
        for clause in clauses {
            let parts = clause.list_vec()?;
            if matches!(&parts[0], Value::Symbol(s) if &**s == "else") {
                let v = self.value_body(&parts[1..])?;
                self.b.def_var(rv, v);
                jump(self.b, merge);
                break;
            }
            let test = self.value(&parts[0])?;
            let then_b = self.b.create_block();
            let next_b = self.b.create_block();
            brif(self.b, test, then_b, next_b);
            self.b.switch_to_block(then_b);
            let v = self.value_body(&parts[1..])?;
            self.b.def_var(rv, v);
            jump(self.b, merge);
            self.b.switch_to_block(next_b);
        }
        self.b.switch_to_block(merge);
        Ok(self.b.use_var(rv))
    }

    /// `cond` in TAIL position: each truthy clause's body returns/self-tail-calls;
    /// the final `else` body is the fall-through.
    fn cond_tail(&mut self, clauses: &[Value]) -> Result<(), RispError> {
        for clause in clauses {
            let parts = clause.list_vec()?;
            if matches!(&parts[0], Value::Symbol(s) if &**s == "else") {
                self.tail_body(&parts[1..])?;
                break;
            }
            let test = self.value(&parts[0])?;
            let then_b = self.b.create_block();
            let next_b = self.b.create_block();
            brif(self.b, test, then_b, next_b);
            self.b.switch_to_block(then_b);
            self.tail_body(&parts[1..])?;
            self.b.switch_to_block(next_b);
        }
        Ok(())
    }

    /// `(and ...)` / `(or ...)` in VALUE position over `Bool` operands, with
    /// short-circuit branches. Result is `0`/`1`: `and` yields `0` at the first
    /// false operand (else the last), `or` yields `1` at the first true (else the
    /// last). The short-circuited operands are never evaluated — matching the
    /// tree-walker (and not triggering a skipped operand's recursion/overflow).
    fn and_or_value(&mut self, args: &[Value], is_and: bool) -> Result<ClValue, RispError> {
        let rv = self.b.declare_var(types::I64);
        let merge = self.b.create_block();
        let last = args.len() - 1;
        for (i, op) in args.iter().enumerate() {
            if i == last {
                let v = self.value(op)?;
                self.b.def_var(rv, v);
                jump(self.b, merge);
                break;
            }
            let v = self.value(op)?;
            let cont = self.b.create_block();
            let short = self.b.create_block();
            // `and`: false short-circuits; `or`: true short-circuits.
            if is_and {
                brif(self.b, v, cont, short);
            } else {
                brif(self.b, v, short, cont);
            }
            self.b.switch_to_block(short);
            let decided = self.b.ins().iconst(types::I64, i64::from(!is_and));
            self.b.def_var(rv, decided);
            jump(self.b, merge);
            self.b.switch_to_block(cont);
        }
        self.b.switch_to_block(merge);
        Ok(self.b.use_var(rv))
    }

    /// `if` in value position: a result Variable merged from both branches.
    fn value_if(&mut self, args: &[Value]) -> Result<ClValue, RispError> {
        let cond = self.value(&args[0])?;
        let then_b = self.b.create_block();
        let else_b = self.b.create_block();
        let merge = self.b.create_block();
        let rv = self.b.declare_var(types::I64);
        brif(self.b, cond, then_b, else_b);

        self.b.switch_to_block(then_b);
        let tv = self.value(&args[1])?;
        self.b.def_var(rv, tv);
        jump(self.b, merge);

        self.b.switch_to_block(else_b);
        let ev = self.value(&args[2])?;
        self.b.def_var(rv, ev);
        jump(self.b, merge);

        self.b.switch_to_block(merge);
        Ok(self.b.use_var(rv))
    }

    /// Checked integer arithmetic: compute, detect signed overflow, branch to the
    /// trap block on overflow, and continue with the result otherwise.
    fn arith(&mut self, head: &str, args: &[Value]) -> Result<ClValue, RispError> {
        let a = self.value(&args[0])?;
        let c = self.value(&args[1])?;
        let (result, overflow) = match head {
            "+" => {
                let r = self.b.ins().iadd(a, c);
                let t1 = self.b.ins().bxor(a, r);
                let t2 = self.b.ins().bxor(c, r);
                let t3 = self.b.ins().band(t1, t2);
                let ov = self.b.ins().icmp_imm(IntCC::SignedLessThan, t3, 0);
                (r, ov)
            }
            "-" => {
                let r = self.b.ins().isub(a, c);
                let t1 = self.b.ins().bxor(a, c);
                let t2 = self.b.ins().bxor(a, r);
                let t3 = self.b.ins().band(t1, t2);
                let ov = self.b.ins().icmp_imm(IntCC::SignedLessThan, t3, 0);
                (r, ov)
            }
            "*" => {
                // Full 128-bit product; overflow iff it does not fit in i64.
                let a128 = self.b.ins().sextend(types::I128, a);
                let b128 = self.b.ins().sextend(types::I128, c);
                let p = self.b.ins().imul(a128, b128);
                let lo = self.b.ins().ireduce(types::I64, p);
                let lo128 = self.b.ins().sextend(types::I128, lo);
                let ov = self.b.ins().icmp(IntCC::NotEqual, lo128, p);
                (lo, ov)
            }
            _ => unreachable!("arith head"),
        };
        let cont = self.b.create_block();
        brif(self.b, overflow, self.trap_block, cont);
        self.b.switch_to_block(cont);
        Ok(result)
    }

    /// Integer comparison → `0`/`1` `i64`.
    fn cmp(&mut self, head: &str, args: &[Value]) -> Result<ClValue, RispError> {
        let a = self.value(&args[0])?;
        let c = self.value(&args[1])?;
        let cc = match head {
            "<" => IntCC::SignedLessThan,
            ">" => IntCC::SignedGreaterThan,
            "<=" => IntCC::SignedLessThanOrEqual,
            ">=" => IntCC::SignedGreaterThanOrEqual,
            "=" => IntCC::Equal,
            _ => unreachable!("cmp head"),
        };
        let bit = self.b.ins().icmp(cc, a, c);
        Ok(self.b.ins().uextend(types::I64, bit))
    }

    /// Non-tail self-call (e.g. the two `fib` calls): a native `call`, then
    /// propagate a trap the callee may have raised.
    fn self_call(&mut self, args: &[Value]) -> Result<ClValue, RispError> {
        let mut vals = Vec::with_capacity(args.len() + 1);
        vals.push(self.ctx_val);
        for a in args {
            vals.push(self.value(a)?);
        }
        let call = self.b.ins().call(self.self_ref, &vals);
        let result = self.b.inst_results(call)[0];
        // If the callee trapped, bail out (its ctx.trapped is already set).
        let trapped = self
            .b
            .ins()
            .load(types::I64, MemFlags::trusted(), self.ctx_val, 0);
        let bad = self.b.ins().icmp_imm(IntCC::NotEqual, trapped, 0);
        let cont = self.b.create_block();
        brif(self.b, bad, self.bail_block, cont);
        self.b.switch_to_block(cont);
        Ok(result)
    }
}

/// `brif cond → then/else` with no block arguments.
fn brif(b: &mut FunctionBuilder, cond: ClValue, then_b: Block, else_b: Block) {
    let none: &[BlockArg] = &[];
    b.ins().brif(cond, then_b, none, else_b, none);
}

/// `jump → block` with no block arguments.
fn jump(b: &mut FunctionBuilder, block: Block) {
    let none: &[BlockArg] = &[];
    b.ins().jump(block, none);
}
