# How the risp bytecode VM was made faster than CPython — a detailed log

This is the engineering story behind the numbers in [`README.md`](./README.md):
*why* each optimization worked, mechanically, and what it tells you about where
time goes in an interpreter. Every step was profile-guided in the sense that
each change removed the current bottleneck and **revealed the next one** — the
arc runs dispatch → environment → allocation → bounds-checks → call setup.

All times are best-of-N wall clock on Apple Silicon, CPython 3.14.4. The three
workloads: `fib(30)` (non-tail recursion, call-bound), `sum 1..1e6` (a tail
loop), and an arithmetic-dense tail loop (`acc += i*i - 3*i`).

## The sequence at a glance

| # | change | fib | tailsum | arith | what it removed |
|--:|--------|----:|--------:|------:|-----------------|
| 0 | tree-walker (baseline) | 1682 ms | 760 ms | 2459 ms | — |
| 1 | bytecode VM (naïve) | 270 ms | 90 ms | — | AST re-analysis + string-hashed env |
| 2 | inline integer arithmetic | 235 ms | 78 ms | — | generic builtin dispatch for `+ - < =` |
| 3 | arity-error name off hot path | 210 ms | 70 ms | — | a `String` alloc per call |
| 4 | register-cached frame | 170 ms | 60 ms | — | frame-stack indexing + `Rc` bump per call |
| 5 | slot-vector pool | 150 ms | 50 ms | — | a `Vec` alloc per call |
| 6 | LTO + `target-cpu=native` | 130 ms | 40 ms | 130 ms | missed cross-crate inlining |
| 7 | box `Builtin`, `Op: Copy` | 128 ms | 42 ms | 129 ms | `Value` 32→24 B; per-op `clone()` |
| 8 | **unchecked hot path** | 108 ms | 35 ms | 94 ms | **bounds-check branches per op** |
| 9 | move-not-clone callable | 108 ms | 34 ms | 94 ms | a refcount bump per call |
| 10 | **self-tail-call in place** | 106 ms | **25 ms** | **72 ms** | **the whole frame setup per loop iteration** |
| 11 | **stack-based locals** | **95 ms** | 28 ms | **78 ms** | **the per-call frame vector + `build_locals`** |
| 12 | **Cranelift JIT** (`--features jit`) | **6.3 ms** | **2.4 ms** | **4.1 ms** | **the interpreter loop itself — runs native machine code** |
| — | CPython 3.14 | 61 ms | 31 ms | 96 ms | |

Steps 1–11 are the *pure-VM* arc (no dependencies): they took `fib` from 1682 ms
to 95 ms and made risp **beat CPython on the loop/arithmetic benchmarks** — but
left it 1.55× behind on call-bound `fib`, the one shape a portable bytecode loop
can't win against CPython's specialised call path. Step 12 closes it for good: an
optional Cranelift JIT compiles integer functions to native code and **beats
CPython by ~10–23× across the board**, `fib` included. Two pure-VM steps did the
heavy lifting before that (in **bold**): unchecked indexing and the
self-tail-call; the rest were the groundwork that exposed them as the bottleneck.

---

## Step 1 — Compile to bytecode (1682 → 270 ms on fib, ~6×)

**What the tree-walker did on every single evaluation of a node.** For `(+ a b)`
it re-asked, each time it ran: is the head a symbol? is it a special form?
(a string-compare against 14 keywords) is it a macro? (a walk up the scope chain
*hashing a string* at each frame) — then it allocated a `Vec` to collect the
operand expressions, then recursed. Reading the variable `a` meant hashing the
string `"a"` and probing a `HashMap` in each scope frame until found.

**Why bytecode is faster.** All of that analysis is a function of the *program
text*, not the *runtime values* — so it can be done **once**, at compile time.
After compilation:

- "is this a special form / macro / call" is decided once; the VM just runs the
  resulting opcodes.
- Reading `a` becomes `LoadLocal(0)` — an **array index into the frame's slot
  vector**, no hashing, no map probe. This is the single biggest win and it is
  exactly why CPython's `LOAD_FAST` (also an array index) is fast.

The interpreter's job shifts from "re-derive the meaning of this tree" to "run a
flat instruction stream," which is an order of magnitude less work per step.

## Step 2 — Inline integer arithmetic (270 → 235 ms fib; bigger on loops)

**The bottleneck.** After step 1, `(+ a b)` still went through the generic
builtin: push the `+` builtin value, push two args, `Call(2)`, which invoked
`b_add` — a function that coerces each arg through an `as_num` type-dispatch into
a `Num` enum, runs a fold loop over the argument *slice*, and matches on
`(Int,Int)` vs float. A lot of machinery for "add two integers."

**The fix.** The compiler emits dedicated opcodes `Add Sub Mul Lt Gt Le Ge NumEq`
for the two-argument case. The VM handles the `(Int, Int)` case in a few
instructions — a `checked_add` straight on the unboxed `i64`s — and only falls
back to the real builtin for floats, mixed types, or overflow.

**Why it's both faster *and* still correct.** The fast path is just a couple of
machine instructions instead of a function call + enum coercions + a fold. And
because the slow path *delegates to the actual builtin*, semantics are identical
— including the overflow trap (`(* i64::MAX 2)` still errors, it doesn't wrap).
A program that *redefines* an operator (`(def + …)`) also stays faithful: a
compile-time scan suppresses inlining for any operator the program rebinds, so
the opcode is emitted only when `+` genuinely means the builtin.
This is also the structural reason risp can ever beat CPython: the integers stay
**unboxed**. CPython allocates and refcounts a `PyLong` object for every `+`.

## Step 3 — Build the arity-error name only on failure (210 ms fib)

**A pure profiling find.** The per-call frame setup computed the function's name
for a *possible* arity-error message — `func.name.borrow().as_deref()...
.to_string()` — on **every call**, even when the arity was fine. That
`to_string()` is a heap allocation per call that was thrown away nanoseconds
later.

**The fix:** move the name construction inside the `if !arity_ok` branch. Now the
success path allocates nothing for it. Removing one heap allocation from a path
that runs millions of times is worth ~15%. The lesson: *the most expensive thing
on a hot path is usually an allocation you didn't notice.*

## Step 4 — Register-cache the active frame (170 ms fib)

**The bottleneck.** The VM kept its call frames in a `Vec<Frame>` and, every
instruction, did `frames[fp]` (a bounds-checked index) several times to reach the
ip, the slots, the code. And every call cloned the callee's `Rc<ClosureObj>`
(a refcount bump) to store in the new frame.

**The fix.** Hold the *active* frame entirely in local variables
(`closure`, `ip`, `slots`, `cells`); only *suspended callers* live in a `Vec`.
The hot path now touches locals the compiler can keep in registers, with no
frame-stack indexing per op. And a call moves the registers into a saved record
with `std::mem::replace` instead of cloning the `Rc` — **no refcount traffic** to
switch frames.

**Why it matters.** This is the difference between "the current instruction
pointer is `frames[len-1].ip`, go fetch it" and "the instruction pointer is a
local `usize`." On a loop running tens of millions of ops, removing a few
indexed loads + bounds checks *per op* is large.

## Step 5 — Pool the slot vectors (150 ms fib)

**The bottleneck.** Each call still allocated a fresh `Vec<Value>` for the
callee's locals (and freed it on return). For `fib`, that's a heap alloc/free per
call, ~2.7M times.

**The fix.** A free-list: returned slot vectors are pushed onto a `pool` and
reused by the next call (cleared and re-`reserve`d, not reallocated). After a
brief warm-up the steady state does **zero allocation per call** for locals.

**Why it helps less than you'd hope, and that's the point.** A small `Vec`
alloc/free is ~20–40 ns; at millions of calls that's tens of ms — real, but not
dominant. Removing it (and step 3's `String`) is what made the *non-allocation*
costs — dispatch and bounds checks — become the measurable bottleneck, which
sets up steps 8 and 10.

## Step 6 — LTO + `target-cpu=native` (130 ms fib, 40 ms tailsum)

**The fix.** `lto = true` + `codegen-units = 1` in `[profile.release]`, built with
`-C target-cpu=native`. **Why it works:** LTO lets the optimizer inline *across*
the `builtins` ↔ `vm` ↔ `value` module boundaries (e.g. inline `b_add`'s overflow
check into the VM's fast-path fallback, fold the `Value` match), which it can't do
per-crate; `codegen-units=1` removes parallel-compilation inlining barriers; and
`target-cpu=native` lets it use the host's full instruction set instead of a
conservative baseline. Free 15–30% on tight loops for a config change.

## Step 7 — Shrink `Value`, make `Op` `Copy` (marginal — and informative)

**The hypothesis.** `Value` is moved on every stack push/pop. If it's fat, every
push is a big `memcpy`. Measured: `size_of::<Value>()` was **32 bytes**, dominated
by the `Builtin { name: &str, func: fn }` variant (24 B). Boxing it
(`Rc<Builtin>`, 8 B) dropped `Value` to **24 bytes**. `Op` was made `Copy` so the
fetch is a register copy, not a `.clone()` call.

**Why it barely moved the needle (~2%), and what that told me.** The gain was
small, which was itself the key signal: **data width was not the bottleneck** —
dispatch overhead was. (Getting to 16 B is blocked by the `Rc<str>` fat pointers
in `Str`/`Symbol`; the only way down is interning strings/symbols, and the 2%
said it wasn't worth that large, invasive change.) This redirected the effort to
step 8.

## Step 8 — Unchecked hot-path indexing (108 ms fib, 94 ms arith) — **big**

**The bottleneck (now exposed).** With allocation and frame-indexing gone, what
remained per instruction was the dispatch machinery itself: fetching `code[ip]`
(a bounds-checked index, and `ip` is runtime so the optimizer *cannot* prove it
in-range and elide the check), and the arithmetic ops' `pop().unwrap_or(Nil)` (a
branch on `Option`). A branch per op, tens of millions of times.

**The fix.** Where the **compiler guarantees** the index/operand is valid, use
`unsafe { get_unchecked }` / `unwrap_unchecked`:

- the op fetch `code.get_unchecked(ip)` — every function ends in `Return` and all
  jumps target valid indices, so `ip` is always in range;
- the binary ops pop two operands with `unwrap_unchecked` — the compiler always
  emits two operand-compiles before a binary op;
- `Const` / `LoadLocal` / `LoadGlobal` indices (compile-time constants `<` the
  relevant length).

**Why it's a big win.** Each removed check is a compare-and-branch the CPU was
executing on the hottest path. On the arithmetic loop (~8 binary ops + several
loads per iteration, 2M iterations) that's hundreds of millions of branches
removed — arith went 129 → 94 ms (1.4× → ~1.0× vs Python), fib 128 → 108. The
trade is `unsafe`: a *compiler* bug (not user input) could now cause UB, so the
VM↔tree-walker differential tests exist precisely to guard these invariants, and
the accesses are documented with the invariant each relies on.

## Step 9 — Move, don't clone, the callable (small)

`Call`/`TailCall` read the callable from the stack with `stack[callee].clone()`
(an `Rc` refcount bump) only to match on it — but that stack slot is about to be
truncated away. Replacing it with `std::mem::replace(&mut stack[callee], Nil)`
**moves** the value out (no bump). One fewer atomic-free refcount op per call;
small but free.

## Step 10 — Self-tail-call in place (25 ms tailsum, 72 ms arith) — **decisive**

**The bottleneck.** A tail loop like `(loop (- n 1) (+ acc n))` was, every
iteration, doing a full (if tail-optimized) frame switch: `build_locals`
(pop a vector from the pool, clear, reserve, copy the args in, resize), then
`mem::replace` the registers, push the old slots back to the pool. Correct and
allocation-free, but still a dozen operations of bookkeeping per iteration that
have nothing to do with the actual computation.

**The fix.** Detect the common case at run time: the callee is `ptr_eq` to the
*current* closure (a function tail-calling itself), it captures nothing
(`n_cells == 0`), it's non-variadic, and arity matches. Then there is no need for
a new frame at all — **overwrite the current slots in place** with the new args
(moved off the stack), reset any `let`-locals to `Nil`, truncate, and jump to
`ip = 0`. No `build_locals`, no pool, no register swap.

**Why it's the decisive win for loops.** A self-recursive tail loop is just a
loop; this makes the VM treat it like one. The per-iteration cost drops to "write
the new locals and jump" — essentially what CPython's `FOR_ITER`/`STORE_FAST`
loop body costs, but with risp's unboxed integers underneath. That's what pushed
tailsum 34 → 25 ms (past Python's 30) and arith 94 → 72 ms (past Python's 93).

**Why it's still correct.** The guards are load-bearing: the args are *already
evaluated* on the stack before the tail call, so they no longer alias the old
slots being overwritten; `n_cells == 0` ensures no closure has captured this
activation's locals (which would need a *fresh* cell per iteration); and anything
that isn't a self-call (mutual recursion, different arity) falls through to the
general, allocation-pooled path.

## Step 11 — Stack-based locals (95 ms fib) — the call-bound win

**The bottleneck (measured).** With the loops winning, `fib` was the laggard, and
a profile of it was unambiguous: ~31% of its time was *frame setup + teardown*,
not dispatch — `build_locals` (12%, the pool/clear/copy-args/resize dance per
call), dropping the per-call `Value`s (15%), and even allocating + dropping the
(empty!) `cells` vector every call (4%). A call-bound benchmark pays this on
*every* one of its ~2.7M calls.

**The fix.** Stop giving each call its own `slots` vector. Locals now live
**directly on the operand stack** at `[base .. base + n_slots]`, where `base` is a
register. The decisive consequence: a call's arguments are *already sitting on the
stack* at `[callee+1 ..]` — so they simply **become** the callee's locals in
place. A non-tail call is now: check arity, `resize` to reserve any `let`-locals
(a no-op when `n_slots == arity`), save the caller's `base`/`ip`/`closure`, set
`base = callee+1`. **No vector allocation, no copying the args.** A return
truncates the stack back to `base-1` (reclaiming the whole frame) and restores the
caller. Tail calls shift the args down onto the current `base` (reusing it — the
TCO), and a self-recursive loop is the special case that rewrites its own slots.

**Why it works.** `build_locals` vanishes from the profile entirely, and most of
the `Value`-drop cost goes with it (there's no slots vector to fill and free). fib
dropped 106 → 95 ms (1.77× → 1.55×). The loops kept their wins (the self-tail-call
fast path still applies on top of the stack base). The remaining fib cost is now
genuinely the dispatch loop — which is the next frontier.

---

## Step 12 — The Cranelift JIT (`fib` 95 → 6.3 ms) — beating CPython outright

After step 11, `fib`'s profile was dominated by `vm::run` *itself* — the **opcode
dispatch loop and the non-tail call sequence**. `fib`'s recursion is non-tail
(`(+ (fib (- n 1)) (fib (- n 2)))` keeps both calls' frames live to add their
results), so it never hits the cheap self-tail-call path and pays full call
overhead ~2.7M times. CPython 3.14's *specialised, computed-goto'd* inline call
path (`CALL_PY_EXACT_ARGS`) is extremely tight for exactly this shape, and no
amount of polishing a portable `match`-dispatched bytecode loop was going to beat
real machine code at it. So we stopped interpreting and started **emitting code**.

**What it does.** Under `--features jit`, `risp --jit FILE` runs the same bytecode
VM, but first hands every *self-contained integer function* to
[Cranelift](https://cranelift.dev) and compiles it to a native
`extern "C" fn(*mut JitCtx, i64…) -> i64`. The entry pointer is stamped onto the
function's proto; at a call site the VM, when the callee has native code **and
every argument is an `Int`**, jumps straight into machine code. A recursive
integer function then runs *entirely* natively — `fib` calls `fib` with a native
`call` instruction, register-allocated, never re-entering the interpreter. The
loop is gone; so is the boxing.

**Why it's so much faster.** Three interpreter costs disappear at once:

- **No dispatch.** The body is straight-line machine code, not a `match op` per
  step. The ~2.7M opcode fetches/branches of `fib` become a handful of native
  instructions per call.
- **No frame plumbing.** Arguments are passed in registers per the C ABI; there is
  no operand stack, no `base`, no save/restore of VM registers, no `Rc` traffic on
  the closure. `fib`'s recursion is two real `call`s and an `add`.
- **No boxing, ever.** Values are raw `i64` in registers. (This was already true
  for the VM's *arithmetic*; now it's true for the *call boundary and locals* too.)

**How it stays honest** — the JIT is held to byte-identical output with the
tree-walker:

- *Checked arithmetic.* `+ - *` emit inline signed-overflow detection (add/sub via
  the sign-bit identity `((a^r)&(b^r))<0`; mul via a 128-bit product whose
  truncation must round-trip). On overflow the native code records a trap into
  `JitCtx` and the call boundary raises the *same* `"integer overflow"` error the
  builtin would — never a silent wrap. (`b_div` promotes to `Float` on inexact
  division, so `/` isn't `i64`-closed and is deliberately *excluded*.)
- *Constant-space tail recursion.* A function tail-calling itself compiles to a
  **loop back-edge** (a `jump` to the entry block with rebound parameter
  variables), so `(loop 5000000 …)` runs in constant native stack — matching the
  VM's TCO. Non-tail self-recursion (`fib`) uses ordinary native calls.
- *Deopt instead of overflow.* Non-tail recursion uses the native C stack, which
  is bounded — `fib(30)` is only ~30 deep and fine, but a *linearly* deep non-tail
  recursion (`(sum n) = (+ n (sum (- n 1)))`, a million deep) would overflow it,
  where the tree-walker returns a value on its heap stack. So a function with a
  non-tail self-call carries a **recursion-depth guard**: past a safe ceiling it
  records a *deopt* and returns; the VM then disables the JIT and re-runs the call
  on the heap-stack bytecode path — same value, no crash. The guard is emitted
  *only* for non-tail-recursive functions, so `tailsum`/`arith` pay nothing and
  `fib` (shallow) never trips it.
- *Decline, don't guess.* Eligibility is deliberately narrow and **per-function**:
  a top-level `def` of a non-variadic lambda, bound once, whose body type-checks in
  `{Int, Bool}` over literals, params, `if`, the eight primitives, self-calls, and
  the control forms `let` (parallel `Int` bindings), `cond` (with a final `else`
  and all-`Bool` tests), and `and`/`or` (all-`Bool` operands). Anything else —
  cross-function calls, lists, closures, redefined operators, an `Int` used as an
  `if`/`cond` condition (risp truthiness makes `0` truthy, which the JIT won't
  assume), a `cond` without `else`, an `and`/`or` over non-`Bool` operands — makes
  the function ineligible, and it runs on the VM exactly as before. At runtime, a
  non-`Int` argument (e.g. a float) also takes the VM path. The integer subset is
  closed under `i64`, so the JIT **never has to box a value mid-execution**.

**The result.** `fib` **6.3 ms vs CPython's 61 ms — ~10× faster** (from 1.55×
*behind* on the pure VM); `tailsum` 2.4 ms (13×), `arith` 4.1 ms (23×), and the
`cond`/`let`/`and`/`or`-dense `dispatch` loop **5 ms vs 208 ms — ~42×** (its widest
margin, once those control forms compile to native branches). The one
shape a portable interpreter couldn't win — pure call-bound recursion — falls to
native code by an order of magnitude.

**The cost, and why it's opt-in.** Cranelift is a real dependency, which is why the
JIT lives behind a feature flag: a default `cargo build` still resolves **zero
dependencies** and ships the std-only interpreter unchanged. `--features jit` is
the "I want native speed and will take the dependency" switch. Everything the JIT
doesn't cover still runs — correctly — on the pure-VM engine of steps 1–11.

So the final picture: risp **beats CPython 3.14 everywhere** — on integer/loop
code via the pure VM's unboxed `i64`s (vs CPython's heap-allocated `PyLong`s), and
on call-bound recursion via the JIT's native code.

## The general lesson — where interpreter time actually goes

Each optimization removed the reigning bottleneck and uncovered the next; in
rough order of impact for this VM:

1. **Re-analysis** — don't re-derive the program's meaning every run. Compile once.
2. **Variable access** — array indices beat hashed-string environment lookups.
   This is the single largest gap between a naïve interpreter and a fast one.
3. **Per-call allocation** — eliminate it (pooling, no stray `String`s).
4. **Dispatch & bounds checks** — the residue once allocation is gone; unchecked
   indexing on compiler-guaranteed accesses is the lever.
5. **Loop frame setup** — special-case self-tail-calls so a loop runs like a loop.

And one structural fact decides *whether* a Rust VM can beat CPython at all: keep
your integers **unboxed**. CPython heap-allocates and refcounts a `PyLong` for
every arithmetic intermediate; risp keeps `i64`s flat on the stack. That is the
entire reason the arithmetic-dense loop is where risp wins by the widest margin.
