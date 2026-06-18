//! Compiler: risp `Value` AST -> bytecode [`Function`].
//!
//! Compiles the core needed to run real programs fast — literals, variable
//! references (resolved to local slots or global ids), `if`, `def`, `set!`,
//! `lambda`, `begin`, `quote`, `let` (lexically-addressed locals), `cond`,
//! `and`/`or` (short-circuit), and calls with tail-call detection. The remaining
//! forms (macros: `quasiquote`/`defmacro`/`macroexpand`, and closures that
//! capture an enclosing local) return a clear error, so callers can fall back to
//! the tree-walking evaluator.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use crate::bytecode::{Function, Op};
use crate::error::RispError;
use crate::specials::parse_params;
use crate::value::Value;
use crate::vm::Globals;

/// One function being compiled: its slot names (params, then an optional rest,
/// then any in-scope `let`-locals) and the code/consts/protos accumulated so far.
struct FnCtx {
    /// Currently in-scope locals: params (+ rest) first, then active `let`
    /// bindings. Pushed/popped as `let` scopes open and close.
    slots: Vec<Rc<str>>,
    /// High-water mark of `slots.len()` across the whole body — the number of
    /// local slots the frame must reserve (`Function::n_slots`). `let` bindings
    /// raise it; popping a `let` scope frees the names for reuse but not the mark.
    max_slots: usize,
    arity: usize,
    variadic: bool,
    code: Vec<Op>,
    consts: Vec<Value>,
    protos: Vec<Rc<Function>>,
}

/// Compile a whole top-level program into one arity-0 [`Function`].
pub fn compile_program(forms: &[Value], globals: &mut Globals) -> Result<Rc<Function>, RispError> {
    let mut c = Compiler {
        g: globals,
        fns: vec![FnCtx {
            slots: Vec::new(),
            max_slots: 0,
            arity: 0,
            variadic: false,
            code: Vec::new(),
            consts: Vec::new(),
            protos: Vec::new(),
        }],
        // An operator the program `def`s or `set!`s anywhere must NOT be inlined
        // (the user rebound it), so inline arithmetic stays faithful to the
        // tree-walker.
        redefined_ops: scan_redefined_ops(forms),
    };
    if forms.is_empty() {
        let k = c.konst(Value::Nil);
        c.emit(Op::Const(k));
    }
    for (i, form) in forms.iter().enumerate() {
        c.compile(form, false)?;
        if i + 1 != forms.len() {
            c.emit(Op::Pop);
        }
    }
    c.emit(Op::Return);
    Ok(c.finish_main())
}

struct Compiler<'g> {
    g: &'g mut Globals,
    fns: Vec<FnCtx>,
    redefined_ops: HashSet<Rc<str>>,
}

/// Whether `name` is one of the operators that has an inline fast-path opcode.
fn is_inline_op(name: &str) -> bool {
    matches!(name, "+" | "-" | "*" | "<" | ">" | "<=" | ">=" | "=")
}

/// Collect the inline-able operators that the program `def`s or `set!`s anywhere
/// (so they have been rebound and must go through the normal call path instead of
/// the inline opcode). Walks the whole AST; being conservative (e.g. counting a
/// quoted `(def + …)`) only forgoes an optimization, never correctness.
fn scan_redefined_ops(forms: &[Value]) -> HashSet<Rc<str>> {
    let mut found = HashSet::new();
    let mut work: Vec<Value> = forms.to_vec();
    while let Some(v) = work.pop() {
        if let Value::Pair(p) = &v {
            if let Value::Symbol(head) = &p.car
                && (&**head == "def" || &**head == "set!")
                && let Value::Pair(rest) = &p.cdr
                && let Value::Symbol(name) = &rest.car
                && is_inline_op(name)
            {
                found.insert(name.clone());
            }
            work.push(p.car.clone());
            work.push(p.cdr.clone());
        }
    }
    found
}

/// Where a symbol resolves.
enum Resolved {
    Local(u32),
    Global(u32),
    /// A reference to an enclosing function's local — capture, not yet supported.
    Capture,
}

impl Compiler<'_> {
    fn top(&mut self) -> &mut FnCtx {
        self.fns.last_mut().unwrap()
    }

    fn emit(&mut self, op: Op) -> usize {
        let code = &mut self.top().code;
        code.push(op);
        code.len() - 1
    }

    fn konst(&mut self, v: Value) -> u32 {
        let consts = &mut self.top().consts;
        consts.push(v);
        (consts.len() - 1) as u32
    }

    /// Patch a previously-emitted jump at `idx` to target the current position.
    fn patch(&mut self, idx: usize) {
        let target = self.top().code.len() as u32;
        match &mut self.top().code[idx] {
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                *t = target
            }
            _ => unreachable!("patch target is not a jump"),
        }
    }

    fn resolve(&mut self, name: &Rc<str>) -> Resolved {
        let last = self.fns.len() - 1;
        // `rposition`, not `position`: a shadowing `let` binding sits at a HIGHER
        // slot than what it shadows, so the innermost (most recently bound) name
        // must win — e.g. `(let ((x 5)) (let ((x 9)) x))` is `9`.
        if let Some(i) = self.fns[last].slots.iter().rposition(|s| s == name) {
            return Resolved::Local(i as u32);
        }
        // An enclosing function's local would be a capture (not yet supported).
        for f in &self.fns[..last] {
            if f.slots.iter().any(|s| s == name) {
                return Resolved::Capture;
            }
        }
        Resolved::Global(self.g.intern(name))
    }

    fn finish_main(mut self) -> Rc<Function> {
        let ctx = self.fns.pop().unwrap();
        Rc::new(Function {
            name: RefCell::new(None),
            arity: 0,
            variadic: false,
            // A top-level `let` gives `main` its own locals; reserve the peak.
            n_slots: ctx.max_slots,
            n_cells: 0,
            upvalues: Vec::new(),
            consts: ctx.consts,
            protos: ctx.protos,
            code: ctx.code,
            jit: std::cell::Cell::new(None),
        })
    }

    fn compile(&mut self, expr: &Value, tail: bool) -> Result<(), RispError> {
        match expr {
            Value::Symbol(s) => match self.resolve(s) {
                Resolved::Local(i) => {
                    self.emit(Op::LoadLocal(i));
                }
                Resolved::Global(i) => {
                    self.emit(Op::LoadGlobal(i));
                }
                Resolved::Capture => {
                    return Err(unsupported("closures that capture an enclosing variable"));
                }
            },
            Value::Pair(p) => {
                if let Value::Symbol(head) = &p.car {
                    match &**head {
                        "quote" => return self.compile_quote(&p.cdr),
                        "if" => return self.compile_if(&p.cdr, tail),
                        "def" => return self.compile_def(&p.cdr),
                        "set!" => return self.compile_set(&p.cdr),
                        "lambda" | "fn" => return self.compile_lambda(&p.cdr),
                        "begin" => return self.compile_begin(&p.cdr, tail),
                        "let" => return self.compile_let(&p.cdr, tail),
                        "cond" => return self.compile_cond(&p.cdr, tail),
                        "and" => return self.compile_and_or(&p.cdr, tail, true),
                        "or" => return self.compile_and_or(&p.cdr, tail, false),
                        "quasiquote" | "defmacro" | "macroexpand" => {
                            return Err(unsupported(head));
                        }
                        _ => {}
                    }
                }
                return self.compile_call(expr, tail);
            }
            // Self-evaluating atom.
            other => {
                let k = self.konst(other.clone());
                self.emit(Op::Const(k));
            }
        }
        Ok(())
    }

    fn compile_quote(&mut self, args: &Value) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.len() != 1 {
            return Err(RispError::bad_form("quote", "expects exactly one argument"));
        }
        let k = self.konst(items[0].clone());
        self.emit(Op::Const(k));
        Ok(())
    }

    fn compile_if(&mut self, args: &Value, tail: bool) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.len() != 2 && items.len() != 3 {
            return Err(RispError::bad_form(
                "if",
                "expects (if test then) or (if test then else)",
            ));
        }
        self.compile(&items[0], false)?;
        let jf = self.emit(Op::JumpIfFalse(0));
        self.compile(&items[1], tail)?;
        let jmp = self.emit(Op::Jump(0));
        self.patch(jf);
        if items.len() == 3 {
            self.compile(&items[2], tail)?;
        } else {
            let k = self.konst(Value::Nil);
            self.emit(Op::Const(k));
        }
        self.patch(jmp);
        Ok(())
    }

    fn compile_def(&mut self, args: &Value) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.len() != 2 {
            return Err(RispError::bad_form("def", "expects (def name value)"));
        }
        let name = items[0]
            .as_sym()
            .map_err(|_| RispError::bad_form("def", "name must be a symbol"))?
            .clone();
        self.compile(&items[1], false)?;
        self.name_if_lambda(&items[1], &name);
        self.emit(Op::Dup);
        let id = self.g.intern(&name);
        self.emit(Op::SetGlobal(id));
        Ok(())
    }

    /// If `value` is a directly-written `(lambda …)`/`(fn …)` form, stamp the
    /// bound `name` onto the proto just produced, mirroring the tree-walker's
    /// `maybe_name_closure`. Without this the VM reports arity errors against the
    /// generic name "lambda" instead of the function's bound name (the
    /// tree-walker reports the bound name, and `tests/integration.rs` asserts it).
    fn name_if_lambda(&self, value: &Value, name: &Rc<str>) {
        if let Value::Pair(p) = value
            && let Value::Symbol(head) = &p.car
            && matches!(&**head, "lambda" | "fn")
            && let Some(proto) = self.fns.last().unwrap().protos.last()
        {
            let mut slot = proto.name.borrow_mut();
            if slot.is_none() {
                *slot = Some(name.clone());
            }
        }
    }

    fn compile_set(&mut self, args: &Value) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.len() != 2 {
            return Err(RispError::bad_form("set!", "expects (set! name value)"));
        }
        let name = items[0]
            .as_sym()
            .map_err(|_| RispError::bad_form("set!", "name must be a symbol"))?
            .clone();
        self.compile(&items[1], false)?;
        self.name_if_lambda(&items[1], &name);
        self.emit(Op::Dup);
        match self.resolve(&name) {
            Resolved::Local(i) => {
                self.emit(Op::SetLocal(i));
            }
            Resolved::Global(i) => {
                self.emit(Op::SetGlobal(i));
            }
            Resolved::Capture => return Err(unsupported("set! on a captured variable")),
        }
        Ok(())
    }

    fn compile_begin(&mut self, args: &Value, tail: bool) -> Result<(), RispError> {
        let items = args.list_vec()?;
        self.compile_body(&items, tail)
    }

    /// Compile a slice of forms as an implicit `begin`: every form but the last
    /// is evaluated for effect (and its value popped); the last is the result and
    /// inherits `tail` position. An empty body yields `()`.
    fn compile_body(&mut self, forms: &[Value], tail: bool) -> Result<(), RispError> {
        if forms.is_empty() {
            let k = self.konst(Value::Nil);
            self.emit(Op::Const(k));
            return Ok(());
        }
        let last = forms.len() - 1;
        for (i, form) in forms.iter().enumerate() {
            if i == last {
                self.compile(form, tail)?;
            } else {
                self.compile(form, false)?;
                self.emit(Op::Pop);
            }
        }
        Ok(())
    }

    /// Reserve one local slot named `name` and raise the frame's slot high-water
    /// mark (so [`Function::n_slots`] reserves room for it).
    fn push_local(&mut self, name: Rc<str>) {
        let ctx = self.top();
        ctx.slots.push(name);
        if ctx.slots.len() > ctx.max_slots {
            ctx.max_slots = ctx.slots.len();
        }
    }

    /// Compile `(and ...)` / `(or ...)` with short-circuit evaluation. Each
    /// operand but the last is tested with a *keep* jump (`JumpIfFalseKeep` for
    /// `and`, `JumpIfTrueKeep` for `or`), so the deciding operand's VALUE becomes
    /// the result (matching the tree-walker — `(and 1 2)` is `2`, `(or #f 3)` is
    /// `3`). The last operand is the fall-through result and inherits `tail`
    /// position. Empty `(and)` is `#t`; empty `(or)` is `()`.
    fn compile_and_or(&mut self, args: &Value, tail: bool, is_and: bool) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.is_empty() {
            let k = self.konst(if is_and {
                Value::Bool(true)
            } else {
                Value::Nil
            });
            self.emit(Op::Const(k));
            return Ok(());
        }
        let last = items.len() - 1;
        let mut end_jumps = Vec::new();
        for (i, form) in items.iter().enumerate() {
            if i == last {
                // The last operand is the result; it inherits tail position and
                // both the short-circuit and fall-through paths converge after it.
                self.compile(form, tail)?;
            } else {
                self.compile(form, false)?;
                let j = self.emit(if is_and {
                    Op::JumpIfFalseKeep(0)
                } else {
                    Op::JumpIfTrueKeep(0)
                });
                end_jumps.push(j);
                self.emit(Op::Pop); // not decided here: discard and test the next
            }
        }
        for j in end_jumps {
            self.patch(j);
        }
        Ok(())
    }

    /// Compile `(cond (test body...) ... (else body...))`. A clause whose test is
    /// truthy yields its body (implicit `begin`, in `tail` position); a test-only
    /// clause `(test)` yields the test value itself; an `else` clause is the
    /// unconditional final result. With no clause matching and no `else`, the
    /// value is `()`.
    fn compile_cond(&mut self, args: &Value, tail: bool) -> Result<(), RispError> {
        let clauses = args.list_vec()?;
        let mut end_jumps = Vec::new();
        let mut saw_else = false;
        let mut raised = false;
        for clause in &clauses {
            // The tree-walker validates clauses LAZILY — it only inspects a clause
            // it actually reaches. So a malformed clause does not fail at compile
            // time; instead we emit a `Raise` at its position, reached on exactly
            // the control path (all prior tests falsy) that the tree-walker would
            // take to it. A reached malformed clause errors identically; an
            // unreached one (a prior clause matched) is jumped over.
            let parts = match clause.list_vec() {
                Ok(p) if !p.is_empty() => p,
                bad => {
                    let msg = if matches!(&bad, Ok(p) if p.is_empty()) {
                        "bad special form (cond): empty clause"
                    } else {
                        "bad special form (cond): each clause must be a list (test body...)"
                    };
                    let k = self.konst(Value::Str(Rc::from(msg)));
                    self.emit(Op::Raise(k));
                    // Reaching this clause is terminal (error); later clauses are
                    // unreachable, exactly as in the tree-walker.
                    raised = true;
                    break;
                }
            };
            if matches!(&parts[0], Value::Symbol(s) if &**s == "else") {
                // Unconditional terminal clause; later clauses are unreachable
                // (the tree-walker stops here too).
                self.compile_body(&parts[1..], tail)?;
                saw_else = true;
                break;
            }
            if parts.len() == 1 {
                // Test-only clause: keep the test value when it is truthy.
                self.compile(&parts[0], false)?;
                let j = self.emit(Op::JumpIfTrueKeep(0));
                end_jumps.push(j);
                self.emit(Op::Pop); // falsy: discard and try the next clause
            } else {
                self.compile(&parts[0], false)?;
                let jf = self.emit(Op::JumpIfFalse(0));
                self.compile_body(&parts[1..], tail)?;
                let j = self.emit(Op::Jump(0));
                end_jumps.push(j);
                self.patch(jf); // falsy test falls through to the next clause
            }
        }
        if !saw_else && !raised {
            // Exhausted every clause with none truthy: an unmatched `cond` is `()`.
            // (Skipped after a `Raise`: reaching the tail there is already an error.)
            let k = self.konst(Value::Nil);
            self.emit(Op::Const(k));
        }
        for j in end_jumps {
            self.patch(j);
        }
        Ok(())
    }

    /// Compile `(let ((name val)...) body...)`. Bindings are PARALLEL: every
    /// value is evaluated in the OUTER scope (the new names are invisible until
    /// the body), matching the tree-walker. Each binding takes a fresh local slot
    /// reserved BEFORE the values compile — under a sentinel name no reader can
    /// produce — so a nested `let` inside a value can't reuse the slot and the
    /// real names are installed only for the body.
    fn compile_let(&mut self, args: &Value, tail: bool) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.is_empty() {
            return Err(RispError::bad_form(
                "let",
                "expects (let ((name val)...) body...)",
            ));
        }
        let bindings = items[0]
            .list_vec()
            .map_err(|_| RispError::bad_form("let", "binding list must be a list"))?;
        let body = &items[1..];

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
            let name = pair[0]
                .as_sym()
                .map_err(|_| RispError::bad_form("let", "binding name must be a symbol"))?
                .clone();
            names.push(name);
            value_exprs.push(pair[1].clone());
        }

        let n = names.len();
        let base = self.top().slots.len();
        // A name with a space can never come from the reader, so these reserved
        // slots are invisible to `resolve` while the value expressions compile.
        let sentinel: Rc<str> = Rc::from(" let ");
        for _ in 0..n {
            self.push_local(sentinel.clone());
        }
        // Evaluate each value in the OUTER scope and store it into its slot.
        for (k, e) in value_exprs.iter().enumerate() {
            self.compile(e, false)?;
            self.emit(Op::SetLocal((base + k) as u32));
        }
        // Install the real names at their reserved slots — visible to the body.
        for (k, name) in names.iter().enumerate() {
            self.top().slots[base + k] = name.clone();
        }
        self.compile_body(body, tail)?;
        // Close the scope (the high-water mark is already recorded in max_slots).
        self.top().slots.truncate(base);
        Ok(())
    }

    fn compile_lambda(&mut self, args: &Value) -> Result<(), RispError> {
        let items = args.list_vec()?;
        if items.is_empty() {
            return Err(RispError::bad_form(
                "lambda",
                "expects (lambda (params) body...)",
            ));
        }
        let (params, rest) = parse_params("lambda", &items[0])?;
        if items.len() < 2 {
            return Err(RispError::bad_form("lambda", "body must not be empty"));
        }
        let arity = params.len();
        let mut slots = params;
        let variadic = rest.is_some();
        if let Some(r) = rest {
            slots.push(r);
        }
        let n_params = slots.len();

        self.fns.push(FnCtx {
            slots,
            max_slots: n_params,
            arity,
            variadic,
            code: Vec::new(),
            consts: Vec::new(),
            protos: Vec::new(),
        });

        let body = &items[1..];
        let last = body.len() - 1;
        for (i, form) in body.iter().enumerate() {
            if i == last {
                self.compile(form, true)?;
            } else {
                self.compile(form, false)?;
                self.emit(Op::Pop);
            }
        }
        self.emit(Op::Return);

        let ctx = self.fns.pop().unwrap();
        // `let` bindings inside the body raise the slot high-water mark above the
        // parameters; the frame must reserve the peak.
        let n_slots = ctx.max_slots;
        let func = Rc::new(Function {
            name: RefCell::new(None),
            arity: ctx.arity,
            variadic: ctx.variadic,
            n_slots,
            n_cells: 0,
            upvalues: Vec::new(),
            consts: ctx.consts,
            protos: ctx.protos,
            code: ctx.code,
            jit: std::cell::Cell::new(None),
        });
        let idx = self.top().protos.len() as u32;
        self.top().protos.push(func);
        self.emit(Op::MakeClosure(idx));
        Ok(())
    }

    fn compile_call(&mut self, expr: &Value, tail: bool) -> Result<(), RispError> {
        let parts = expr.list_vec()?;
        // Inline binary primitives: `(<op> a b)` where <op> is one of the core
        // arithmetic/comparison operators and is NOT shadowed by a local.
        if parts.len() == 3
            && let Value::Symbol(op) = &parts[0]
        {
            let fast = match &**op {
                "+" => Some(Op::Add),
                "-" => Some(Op::Sub),
                "*" => Some(Op::Mul),
                "<" => Some(Op::Lt),
                ">" => Some(Op::Gt),
                "<=" => Some(Op::Le),
                ">=" => Some(Op::Ge),
                "=" => Some(Op::NumEq),
                _ => None,
            };
            if let Some(fop) = fast
                && !self.redefined_ops.contains(&**op)
                && matches!(self.resolve(op), Resolved::Global(_))
            {
                self.compile(&parts[1], false)?;
                self.compile(&parts[2], false)?;
                self.emit(fop);
                return Ok(());
            }
        }
        // parts[0] is the operator; the rest are operands.
        self.compile(&parts[0], false)?;
        for arg in &parts[1..] {
            self.compile(arg, false)?;
        }
        let argc = (parts.len() - 1) as u16;
        if tail {
            self.emit(Op::TailCall(argc));
        } else {
            self.emit(Op::Call(argc));
        }
        Ok(())
    }
}

fn unsupported(what: impl std::fmt::Display) -> RispError {
    RispError::Custom(format!("vm: {what} not yet supported by the compiler"))
}
