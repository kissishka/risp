//! Bytecode for the risp compiler/VM fast path.
//!
//! A [`Function`] is a compiled lambda body: a flat `Vec<Op>`, a constant pool,
//! and slot/upvalue metadata. Variables are resolved to ARRAY INDICES at compile
//! time — local slots, captured cells, upvalues, or global ids — so the VM never
//! hashes a string to read a variable (the single biggest win over tree-walking).

use std::cell::{Cell as StdCell, RefCell};
use std::rc::Rc;

use crate::value::Value;

/// A shared, mutable variable cell — used for locals captured by a closure and
/// for upvalues, so mutation (`set!`) is visible across the capture.
pub type Cell = Rc<RefCell<Value>>;

/// A pointer to native machine code compiled by the optional Cranelift JIT
/// (`--features jit`), installed onto a [`Function`] when its body fits the
/// integer subset. The pointer is TYPE-ERASED — no Cranelift types leak into the
/// default build, which never sets this — and the VM transmutes it to the right
/// `extern "C"` arity at the call boundary. Always `None` in a default build.
#[derive(Debug, Clone, Copy)]
pub struct JitEntry {
    /// Entry address of the finalized native function. Owned by the JIT module,
    /// which the JIT runner keeps alive for the whole run; never dereferenced
    /// after the module is dropped.
    pub ptr: *const u8,
    /// Fixed arity: the number of `i64` value params, excluding the hidden
    /// leading context pointer.
    pub arity: u8,
    /// Whether the native function yields a risp `Bool` (`0`/`1`) rather than an
    /// `Int`, so the call boundary reboxes the returned `i64` correctly.
    pub ret_bool: bool,
}

/// How a closure obtains one upvalue when it is created: either from one of the
/// enclosing frame's captured cells, or by forwarding one of the enclosing
/// closure's own upvalues.
#[derive(Debug, Clone, Copy)]
pub enum Capture {
    /// Take the enclosing frame's local cell at this index.
    Local(u32),
    /// Forward the enclosing closure's upvalue at this index.
    Upvalue(u32),
}

/// A compiled function template (shared; one per `lambda` in the source).
#[derive(Debug)]
pub struct Function {
    /// Display name, if known (for arity errors). `None` for anonymous lambdas.
    pub name: RefCell<Option<Rc<str>>>,
    /// Fixed positional arity.
    pub arity: usize,
    /// Whether a trailing variadic `rest` parameter collects the remaining args.
    pub variadic: bool,
    /// Number of plain (uncaptured) local slots the frame needs.
    pub n_slots: usize,
    /// Number of captured-local cells the frame needs.
    pub n_cells: usize,
    /// One entry per upvalue this function closes over (how to capture it).
    pub upvalues: Vec<Capture>,
    /// The constant pool.
    pub consts: Vec<Value>,
    /// Nested function templates (referenced by [`Op::MakeClosure`]).
    pub protos: Vec<Rc<Function>>,
    /// The instruction stream.
    pub code: Vec<Op>,
    /// Native JIT entry, installed after construction when this function is
    /// compiled by the optional Cranelift JIT. Interior-mutable so the JIT can
    /// stamp it onto an already-built proto. Always `None` in a default build.
    pub jit: StdCell<Option<JitEntry>>,
}

/// A runtime closure: a function template plus the cells it captured.
#[derive(Debug)]
pub struct ClosureObj {
    pub func: Rc<Function>,
    pub upvalues: Vec<Cell>,
}

/// One VM instruction. Operand widths are kept small; indices are compile-time.
/// `Copy` so the dispatch loop fetches an op without a clone call.
#[derive(Debug, Clone, Copy)]
pub enum Op {
    /// Push `consts[idx]`.
    Const(u32),
    /// Discard the top of stack.
    Pop,
    /// Duplicate the top of stack.
    Dup,

    /// Push the value in local slot `i`.
    LoadLocal(u32),
    /// Pop and store into local slot `i`.
    SetLocal(u32),

    /// Push the contents of captured-cell `i`.
    LoadCell(u32),
    /// Pop and store into captured-cell `i`.
    SetCell(u32),
    /// Pop and move into a FRESH cell at cell-index `i` (binds a captured local).
    InitCell(u32),

    /// Push the contents of upvalue `i`.
    LoadUpval(u32),
    /// Pop and store into upvalue `i`.
    SetUpval(u32),

    /// Push global `i`.
    LoadGlobal(u32),
    /// Pop and store into global `i`.
    SetGlobal(u32),

    /// Unconditional jump to instruction index.
    Jump(u32),
    /// Pop; jump if it is falsy.
    JumpIfFalse(u32),
    /// Peek; jump if falsy (leaving it), else fall through (for `and`).
    JumpIfFalseKeep(u32),
    /// Peek; jump if truthy (leaving it), else fall through (for `or`).
    JumpIfTrueKeep(u32),

    /// Call the callable below `argc` args. Non-tail.
    Call(u16),
    /// Tail call: reuse the current frame.
    TailCall(u16),
    /// Return the top of stack to the caller.
    Return,

    /// Build a closure from `protos[idx]`, capturing upvalues per its spec.
    MakeClosure(u32),

    /// Raise a pre-formatted error: `consts[idx]` is a [`Value::Str`] holding the
    /// full display text. Used to DEFER a malformed-but-unreached `cond` clause's
    /// error to runtime, so the VM errors exactly when (and only when) the
    /// tree-walker would reach that clause — never at compile time for a clause
    /// the program never evaluates.
    Raise(u32),

    // --- inline binary primitives (pop b, pop a, push result) ---------------
    // Each fast-paths the Int/Int case and delegates to the matching builtin for
    // floats, mixed types, errors, and overflow — so semantics are identical.
    /// `(+ a b)`
    Add,
    /// `(- a b)`
    Sub,
    /// `(* a b)`
    Mul,
    /// `(< a b)`
    Lt,
    /// `(> a b)`
    Gt,
    /// `(<= a b)`
    Le,
    /// `(>= a b)`
    Ge,
    /// `(= a b)`
    NumEq,
}
