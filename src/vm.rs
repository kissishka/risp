//! The bytecode virtual machine: a flat dispatch loop over [`Op`]s.
//!
//! Variables are array indices (local stack slots, captured cells, upvalues,
//! global ids) — no string hashing on the hot path. Locals live ON the operand
//! `stack` behind a frame `base`, so a call's evaluated arguments become the
//! callee's locals in place (no per-call frame vector). The call stack lives on
//! the heap (the operand `stack` plus a `Vec` of suspended callers), so deep
//! recursion grows the heap, never the Rust stack; a tail call reuses the
//! current `base`, so tail recursion is constant space.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::bytecode::{Capture, Cell, ClosureObj, Function, Op};
use crate::error::{RispError, RispResult};
use crate::value::{Builtin, Value};

/// The global environment for the VM: names interned to ids, value slots indexed
/// by id, and a per-id macro flag. Shared by the compiler (to resolve names) and
/// the VM (to read/write slots) across the compile-and-go top-level loop.
pub struct Globals {
    pub names: Vec<Rc<str>>,
    pub index: HashMap<Rc<str>, u32>,
    pub slots: Vec<Option<Value>>,
    pub is_macro: Vec<bool>,
}

impl Globals {
    pub fn new() -> Self {
        Globals {
            names: Vec::new(),
            index: HashMap::new(),
            slots: Vec::new(),
            is_macro: Vec::new(),
        }
    }

    /// A fresh global environment with the native builtins installed.
    pub fn with_builtins() -> Self {
        let mut g = Globals::new();
        for &(name, func) in crate::builtins::builtin_entries() {
            g.define(
                &Rc::from(name),
                Value::Builtin(Rc::new(Builtin { name, func })),
            );
        }
        g
    }

    /// Intern `name`, returning its (stable) id; reserves an empty slot if new.
    pub fn intern(&mut self, name: &Rc<str>) -> u32 {
        if let Some(&id) = self.index.get(name) {
            return id;
        }
        let id = self.names.len() as u32;
        self.names.push(name.clone());
        self.index.insert(name.clone(), id);
        self.slots.push(None);
        self.is_macro.push(false);
        id
    }

    /// Bind `name` to `v` (interning if needed).
    pub fn define(&mut self, name: &Rc<str>, v: Value) {
        let id = self.intern(name) as usize;
        self.slots[id] = Some(v);
    }
}

impl Default for Globals {
    fn default() -> Self {
        Globals::new()
    }
}

/// A global environment with the native builtins AND the risp prelude installed
/// (compiled to bytecode), so `--vm`/`--jit` programs can use `fold`/`map`/`filter`
/// and the string helpers — not just the tree-walker. http.lisp is NOT loaded here
/// (it needs sockets etc. and isn't relevant to the VM/JIT subset).
pub fn globals_with_prelude() -> Result<Globals, RispError> {
    let mut globals = Globals::with_builtins();
    const PRELUDE: &str = include_str!("prelude.lisp");
    let forms = crate::parser::parse_all(PRELUDE)?;
    // The prelude now defines macros (e.g. `sum-of`) the bytecode compiler can't
    // compile directly. Expand them away first — macro definitions are
    // compile-time only and no prelude FORM uses them, so this just registers
    // them (for completeness) and strips the `defmacro`s, leaving the ordinary
    // `def`s the VM compiles. (`expand_program` runs the tree-walker to host the
    // macros; it never re-enters the VM, so there is no recursion here.)
    let forms = expand_program(&forms)?;
    let main = crate::compiler::compile_program(&forms, &mut globals)?;
    run(main, &mut globals)?; // executes the defs -> Compiled closures in globals
    Ok(globals)
}

/// A suspended caller, saved while a callee runs. The ACTIVE frame is kept in
/// the VM loop's local registers, not here, so the hot path never indexes a
/// frame stack. Locals live on the operand stack at `[base .. base + n_slots]`,
/// so a frame is identified by its `base`, not a separate vector.
struct Saved {
    closure: Rc<ClosureObj>,
    ip: usize,
    base: usize,
    cells: Vec<Cell>,
}

/// Fresh captured-local cells for a new activation. For the common
/// non-capturing function (`n == 0`) this allocates nothing.
fn make_cells(n: usize) -> Vec<Cell> {
    (0..n).map(|_| Rc::new(RefCell::new(Value::Nil))).collect()
}

/// Check a call's argument count against `func`'s arity (building the allocating
/// error name only on the failure path).
fn check_arity(func: &Function, argc: usize) -> Result<(), RispError> {
    let ok = if func.variadic {
        argc >= func.arity
    } else {
        argc == func.arity
    };
    if ok {
        return Ok(());
    }
    let name = func
        .name
        .borrow()
        .as_deref()
        .unwrap_or("lambda")
        .to_string();
    let expected = if func.variadic {
        format!("at least {}", func.arity)
    } else {
        func.arity.to_string()
    };
    Err(RispError::arity(name, expected, argc))
}

/// Capture the upvalue cells for a new closure from the active frame.
fn capture_upvalues(func: &Function, closure: &ClosureObj, cells: &[Cell]) -> Vec<Cell> {
    func.upvalues
        .iter()
        .map(|cap| match cap {
            Capture::Local(i) => cells[*i as usize].clone(),
            Capture::Upvalue(i) => closure.upvalues[*i as usize].clone(),
        })
        .collect()
}

/// Expand every macro in a top-level program so the bytecode compiler — which
/// does not implement `defmacro` — receives a macro-free tree, exactly the forms
/// the tree-walker would evaluate AFTER expansion.
///
/// `defmacro` is a compile-time-only construct: a macro never survives into
/// running code (the tree-walker builds the macro value but only ever uses it to
/// rewrite later forms). So we mirror that here — register each top-level
/// `defmacro` into a host tree-walking environment (which already has the
/// builtins and prelude a macro body may call at expansion time, e.g. `gensym`,
/// `cond`, list builders, quasiquote), [`expand_all`](crate::eval::expand_all)
/// every OTHER top-level form against those macros, and drop the `defmacro` forms
/// from the output. A program with no macros is returned essentially unchanged
/// (each form is structurally re-walked but nothing rewrites).
///
/// This makes `--vm`/`--jit` honour user macros for the first time, and — because
/// expansion happens BEFORE compilation — a macro that expands into a
/// self-contained integer loop becomes eligible for the JIT.
pub fn expand_program(forms: &[Value]) -> Result<Vec<Value>, RispError> {
    // A host tree-walker, used ONLY to hold macro definitions and run their
    // bodies at expansion time. It carries the full prelude, so a macro body can
    // call any standard helper. (Building it is the same work the tree-walker
    // does at startup; it happens once per program run.)
    let host = crate::interp::Interpreter::new();
    let mut out: Vec<Value> = Vec::with_capacity(forms.len());
    for form in forms {
        // Is this top-level form a `(defmacro …)`? Register it in the host and
        // drop it from the compiled stream (it produces no runtime code).
        if let Value::Pair(p) = form
            && let Value::Symbol(head) = &p.car
            && &**head == "defmacro"
        {
            host.eval_form(form)?;
            continue;
        }
        // Any other form: fully expand its macros against the host env. (A
        // top-level `def`/`set!` of a non-macro is expanded and kept; the host
        // never sees it, which is fine — macro bodies do not call user runtime
        // functions, only compile-time helpers.)
        out.push(crate::eval::expand_all(form, &host.global)?);
    }
    Ok(out)
}

/// Parse, compile, and run `src` on the bytecode VM, returning the last value.
pub fn run_str(src: &str) -> RispResult {
    let forms = crate::parser::parse_all(src)?;
    let forms = expand_program(&forms)?;
    let mut globals = globals_with_prelude()?;
    let main = crate::compiler::compile_program(&forms, &mut globals)?;
    run(main, &mut globals)
}

/// Read and run a `.lisp` file on the bytecode VM (file semantics: output only
/// via explicit I/O builtins; the final value is discarded).
pub fn run_file(path: &str) -> Result<(), RispError> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| RispError::Custom(format!("cannot read {path}: {e}")))?;
    run_str(&src)?;
    Ok(())
}

/// Run a top-level `main` function (arity 0) to a value.
///
/// Locals live ON the operand `stack` at `[base .. base + n_slots]`, so the
/// evaluated arguments of a call simply BECOME the callee's locals in place — no
/// per-call frame vector. The active frame is held in registers
/// (`closure`/`ip`/`base`/`cells`); suspended callers live in `callers`. A
/// non-tail call saves the registers and switches `base` to the args; a tail
/// call shifts the args down onto the current `base` (constant space); a return
/// truncates the callee's frame and restores the top caller.
pub fn run(main: Rc<Function>, globals: &mut Globals) -> RispResult {
    let mut closure = Rc::new(ClosureObj {
        func: main,
        upvalues: Vec::new(),
    });
    // `main` has arity 0 / n_slots 0, so its frame is just `base = 0` with no
    // locals; operands are pushed from index 0.
    let mut base: usize = 0;
    let mut cells: Vec<Cell> = make_cells(closure.func.n_cells);
    let mut ip: usize = 0;
    let mut callers: Vec<Saved> = Vec::new();
    // `main` runs at `base = 0`; reserve its locals region up front (usually
    // empty, but a top-level `let` gives it `n_slots > 0`). Operands push above.
    let mut stack: Vec<Value> = Vec::new();
    stack.resize(closure.func.n_slots, Value::Nil);
    // Latched off the first time a JIT call deopts (deep non-tail recursion), so
    // the re-run on the bytecode path — and the rest of that recursion — stays on
    // the heap stack instead of bouncing back into native code.
    #[cfg(feature = "jit")]
    let mut jit_enabled = true;

    loop {
        // SAFETY: `ip` is always a valid index. Every function's code ends in
        // `Return` (emitted by the compiler), so execution never advances past
        // the last instruction, and every jump targets a compiler-emitted
        // instruction index. The VM↔tree-walker differential tests guard this.
        let op = unsafe { *closure.func.code.get_unchecked(ip) };
        ip += 1;

        // SAFETY (for the `get_unchecked` accesses below): the compiler emits
        // only in-range indices — const/proto pool indices, local slot indices
        // `< n_slots`, and global ids `< globals.slots.len()` (globals only
        // grow). The VM↔tree-walker differential tests guard these invariants.
        match op {
            Op::Const(i) => {
                let v = unsafe { closure.func.consts.get_unchecked(i as usize) }.clone();
                stack.push(v);
            }
            Op::Pop => {
                stack.pop();
            }
            Op::Dup => {
                let v = stack.last().cloned().unwrap_or(Value::Nil);
                stack.push(v);
            }
            Op::LoadLocal(i) => {
                // SAFETY: `base + i` indexes this frame's locals on the stack;
                // `i < n_slots` (compiler) and the frame reserved n_slots above base.
                let v = unsafe { stack.get_unchecked(base + i as usize) }.clone();
                stack.push(v);
            }
            Op::SetLocal(i) => {
                let v = stack.pop().unwrap_or(Value::Nil);
                unsafe { *stack.get_unchecked_mut(base + i as usize) = v };
            }
            Op::LoadCell(i) => {
                let v = cells[i as usize].borrow().clone();
                stack.push(v);
            }
            Op::SetCell(i) => *cells[i as usize].borrow_mut() = stack.pop().unwrap_or(Value::Nil),
            Op::InitCell(i) => {
                let v = stack.pop().unwrap_or(Value::Nil);
                cells[i as usize] = Rc::new(RefCell::new(v));
            }
            Op::LoadUpval(i) => {
                let v = closure.upvalues[i as usize].borrow().clone();
                stack.push(v);
            }
            Op::SetUpval(i) => {
                *closure.upvalues[i as usize].borrow_mut() = stack.pop().unwrap_or(Value::Nil);
            }
            Op::LoadGlobal(i) => {
                let id = i as usize;
                match unsafe { globals.slots.get_unchecked(id) } {
                    Some(v) => stack.push(v.clone()),
                    None => return Err(RispError::UnboundSymbol(globals.names[id].to_string())),
                }
            }
            Op::SetGlobal(i) => globals.slots[i as usize] = Some(stack.pop().unwrap_or(Value::Nil)),
            Op::Jump(t) => ip = t as usize,
            Op::JumpIfFalse(t) => {
                if !stack.pop().unwrap_or(Value::Nil).is_truthy() {
                    ip = t as usize;
                }
            }
            Op::JumpIfFalseKeep(t) => {
                if !stack.last().map(Value::is_truthy).unwrap_or(false) {
                    ip = t as usize;
                }
            }
            Op::JumpIfTrueKeep(t) => {
                if stack.last().map(Value::is_truthy).unwrap_or(false) {
                    ip = t as usize;
                }
            }
            Op::MakeClosure(i) => {
                let func = closure.func.protos[i as usize].clone();
                let upvalues = capture_upvalues(&func, &closure, &cells);
                stack.push(Value::Compiled(Rc::new(ClosureObj { func, upvalues })));
            }
            Op::Raise(i) => {
                // A deferred error from a malformed `cond` clause, reached only on
                // the same control path the tree-walker would take to it. The
                // const holds the full display text (so stderr is byte-identical).
                let msg = match unsafe { closure.func.consts.get_unchecked(i as usize) } {
                    Value::Str(s) => s.to_string(),
                    _ => unreachable!("Op::Raise const is always a string"),
                };
                return Err(RispError::Custom(msg));
            }
            Op::Call(argc) => {
                let argc = argc as usize;
                let callee = stack.len() - argc - 1;
                // Move the callable out (it is below the new frame and reclaimed
                // on return) to avoid a refcount bump per call.
                let callable = std::mem::replace(&mut stack[callee], Value::Nil);
                match callable {
                    Value::Builtin(b) => {
                        let r = (b.func)(&stack[callee + 1..])?;
                        stack.truncate(callee);
                        stack.push(r);
                    }
                    Value::Compiled(c) => {
                        // JIT fast path: if this function has native code and every
                        // argument is an int, run the native body and push its
                        // result — the whole call subtree stays in machine code. A
                        // `None` result is a deopt (recursion too deep for the C
                        // stack): disable the JIT and fall through to the bytecode
                        // path, which recurses on the heap stack.
                        #[cfg(feature = "jit")]
                        if jit_enabled
                            && let Some(entry) = c.func.jit.get()
                            && entry.arity as usize == argc
                            && stack[callee + 1..]
                                .iter()
                                .all(|v| matches!(v, Value::Int(_)))
                        {
                            match crate::jit::invoke(entry, &stack[callee + 1..])? {
                                Some(r) => {
                                    stack.truncate(callee);
                                    stack.push(r);
                                    continue;
                                }
                                None => jit_enabled = false,
                            }
                        }
                        let f = &c.func;
                        check_arity(f, argc)?;
                        // The args already sit at [callee+1 ..]; that IS the new
                        // frame's locals. No copy.
                        let new_base = callee + 1;
                        if f.variadic {
                            let rest = Value::list(stack.split_off(new_base + f.arity));
                            stack.push(rest);
                        }
                        // Reserve any extra (let) locals; truncates back for the
                        // exact-arity case (no-op when n_slots == arity).
                        stack.resize(new_base + f.n_slots, Value::Nil);
                        let nc = make_cells(f.n_cells);
                        callers.push(Saved {
                            closure: std::mem::replace(&mut closure, c),
                            ip,
                            base: std::mem::replace(&mut base, new_base),
                            cells: std::mem::replace(&mut cells, nc),
                        });
                        ip = 0;
                    }
                    other => return Err(RispError::NotCallable(other.to_string())),
                }
            }
            Op::TailCall(argc) => {
                let argc = argc as usize;
                let callee = stack.len() - argc - 1;
                let callable = std::mem::replace(&mut stack[callee], Value::Nil);
                match callable {
                    Value::Builtin(b) => {
                        // A tail call's result returns to the CURRENT frame's caller.
                        let r = (b.func)(&stack[callee + 1..])?;
                        match callers.pop() {
                            None => return Ok(r),
                            Some(s) => {
                                stack.truncate(base - 1);
                                stack.push(r);
                                closure = s.closure;
                                ip = s.ip;
                                base = s.base;
                                cells = s.cells;
                            }
                        }
                    }
                    Value::Compiled(c) => {
                        // JIT fast path in tail position: run native, then return
                        // the result to the CURRENT frame's caller (as a tail call
                        // does), reusing the bytecode tail-return machinery. A
                        // `None` result is a deopt: disable the JIT and fall through
                        // to the bytecode tail-call (heap-stack recursion).
                        #[cfg(feature = "jit")]
                        if jit_enabled
                            && let Some(entry) = c.func.jit.get()
                            && entry.arity as usize == argc
                            && stack[callee + 1..]
                                .iter()
                                .all(|v| matches!(v, Value::Int(_)))
                        {
                            match crate::jit::invoke(entry, &stack[callee + 1..])? {
                                Some(r) => {
                                    match callers.pop() {
                                        None => return Ok(r),
                                        Some(s) => {
                                            stack.truncate(base - 1);
                                            stack.push(r);
                                            closure = s.closure;
                                            ip = s.ip;
                                            base = s.base;
                                            cells = s.cells;
                                        }
                                    }
                                    continue;
                                }
                                None => jit_enabled = false,
                            }
                        }
                        let f = &c.func;
                        check_arity(f, argc)?;
                        // Reuse the current frame: shift the args down onto `base`
                        // (constant space — the tail-call optimisation). Safe
                        // because `base <= callee`, so each destination is below all
                        // not-yet-read sources, and the args are already evaluated
                        // to detached values.
                        for i in 0..argc {
                            let v = std::mem::replace(&mut stack[callee + 1 + i], Value::Nil);
                            stack[base + i] = v;
                        }
                        // Re-establish the callee's frame as exactly its locals
                        // region. `truncate` drops the old operands (and any stale
                        // `let`-locals above the args); `resize` then (re)allocates
                        // the `let`-locals as `Nil`. Doing it in this order is both
                        // in-bounds (no write past the current top) and correct for
                        // `n_slots > arity` — unlike a manual `stack[base+j]=Nil`
                        // reset, which would index past the end on a tail call into a
                        // larger-slot function.
                        if f.variadic {
                            stack.truncate(base + argc);
                            let rest = Value::list(stack.split_off(base + f.arity));
                            stack.push(rest);
                            stack.resize(base + f.n_slots, Value::Nil);
                        } else {
                            stack.truncate(base + argc);
                            stack.resize(base + f.n_slots, Value::Nil);
                        }
                        // A self-recursive loop tail-calling itself keeps the same
                        // closure and (empty) cells — skip that register churn on
                        // the hot path. The `n_cells == 0` part is load-bearing: a
                        // capturing self-call still needs FRESH cells per activation.
                        if !(Rc::ptr_eq(&c, &closure) && f.n_cells == 0) {
                            cells = make_cells(f.n_cells);
                            closure = c; // `base`/caller unchanged
                        }
                        ip = 0;
                    }
                    other => return Err(RispError::NotCallable(other.to_string())),
                }
            }
            Op::Return => {
                let r = stack.pop().unwrap_or(Value::Nil);
                match callers.pop() {
                    None => return Ok(r),
                    Some(s) => {
                        // The callee's frame occupies [base-1 ..] (base-1 held the
                        // callable); its result replaces the whole frame.
                        stack.truncate(base - 1);
                        stack.push(r);
                        closure = s.closure;
                        ip = s.ip;
                        base = s.base;
                        cells = s.cells;
                    }
                }
            }

            Op::Add => bin_arith(&mut stack, i64::checked_add, crate::builtins::b_add)?,
            Op::Sub => bin_arith(&mut stack, i64::checked_sub, crate::builtins::b_sub)?,
            Op::Mul => bin_arith(&mut stack, i64::checked_mul, crate::builtins::b_mul)?,
            Op::Lt => bin_cmp(&mut stack, |x, y| x < y, crate::builtins::b_lt)?,
            Op::Gt => bin_cmp(&mut stack, |x, y| x > y, crate::builtins::b_gt)?,
            Op::Le => bin_cmp(&mut stack, |x, y| x <= y, crate::builtins::b_le)?,
            Op::Ge => bin_cmp(&mut stack, |x, y| x >= y, crate::builtins::b_ge)?,
            Op::NumEq => bin_cmp(&mut stack, |x, y| x == y, crate::builtins::b_num_eq)?,
        }
    }
}

/// Fast-path an integer binary arithmetic op; delegate to `builtin` for floats,
/// mixed types, and overflow (so the result — including the typed overflow
/// error — is exactly what the builtin would produce).
fn bin_arith(
    stack: &mut Vec<Value>,
    int_fast: fn(i64, i64) -> Option<i64>,
    builtin: fn(&[Value]) -> RispResult,
) -> Result<(), RispError> {
    // SAFETY: a binary op is emitted only after its two operands are pushed.
    let b = unsafe { stack.pop().unwrap_unchecked() };
    let a = unsafe { stack.pop().unwrap_unchecked() };
    if let (Value::Int(x), Value::Int(y)) = (&a, &b)
        && let Some(z) = int_fast(*x, *y)
    {
        stack.push(Value::Int(z));
        return Ok(());
    }
    let r = builtin(&[a, b])?;
    stack.push(r);
    Ok(())
}

/// Fast-path an integer comparison; delegate to `builtin` otherwise.
fn bin_cmp(
    stack: &mut Vec<Value>,
    int_fast: fn(i64, i64) -> bool,
    builtin: fn(&[Value]) -> RispResult,
) -> Result<(), RispError> {
    // SAFETY: a binary op is emitted only after its two operands are pushed.
    let b = unsafe { stack.pop().unwrap_unchecked() };
    let a = unsafe { stack.pop().unwrap_unchecked() };
    if let (Value::Int(x), Value::Int(y)) = (&a, &b) {
        stack.push(Value::Bool(int_fast(*x, *y)));
        return Ok(());
    }
    let r = builtin(&[a, b])?;
    stack.push(r);
    Ok(())
}
