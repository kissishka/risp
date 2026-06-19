# risp vs Python benchmarks

Equivalent workloads written in both risp and Python, timed side by side. Each
`NAME.lisp` / `NAME.py` pair prints the **same** result; the driver verifies that
before reporting timings, so the comparison is apples-to-apples.

risp has three execution engines:

- the **tree-walker** (default) — the complete language (macros, full closures,
  `cond`/`let`/`and`/`or`, …);
- the **bytecode VM** (`risp --vm FILE`) — a compiler + register-cached stack VM
  for a core subset (literals, vars, `if`, `def`, `set!`, `lambda`, `begin`,
  `let`, `cond`, `and`/`or`, calls + tail calls, inline integer arithmetic). The
  risp prelude (`fold`/`map`/`filter` and the string helpers) is compiled into it,
  so list/higher-order programs run here too — not just on the tree-walker. It is
  ~18–32× faster, and on loop / arithmetic / dispatch code it already **beats
  CPython 3.14**;
- the **Cranelift JIT** (`risp --jit FILE`, built `--features jit`) — runs on the
  VM but compiles *self-contained integer functions* (including their `let`,
  `cond`, and `and`/`or`) to native machine code, beating CPython by **~8–42×**
  (call-bound `fib` and dispatch-heavy loops alike). Off by default, so a plain
  build stays std-only with zero dependencies.

## Run

```sh
RUSTFLAGS="-C target-cpu=native" cargo build --release            # zero-dep build
python3 benchmarks/run.py                          # tree-walker vs Python
./target/release/risp --vm benchmarks/fib.lisp     # bytecode VM

RUSTFLAGS="-C target-cpu=native" cargo build --release --features jit   # + JIT
./target/release/risp --jit benchmarks/fib.lisp    # Cranelift JIT
```

## Speed (CPython 3.14.4, Apple Silicon; best of 9 — your numbers will differ)

### Integer benchmarks (the VM / JIT subset)

| benchmark          | tree-walker | bytecode VM | **JIT** | python |       VM/py |        **JIT/py** |
| ------------------ | ----------: | ----------: | ------: | -----: | ----------: | ----------------: |
| `fib(30)`          |     1682 ms |       95 ms | **6.3 ms** |  61 ms |       1.55× | **0.10× — 9.8× faster** |
| `ackermann(3,8)`   |     2135 ms |       94 ms | **10 ms** |  86 ms |       1.10× | **0.12× — ~8× faster** |
| `sum 1..1e6`       |      760 ms |       28 ms | **2.4 ms** |  31 ms | 0.89× — won | **0.08× — 13× faster** |
| arithmetic loop    |     2459 ms |       78 ms | **4.1 ms** |  96 ms | 0.82× — won | **0.04× — 23× faster** |
| dispatch 2e6       |     4965 ms |      203 ms | **5 ms** | 208 ms | 0.98× — won | **0.02× — ~42× faster** |

The pure-VM column (no dependencies) is **18–32× faster than the tree-walker** and
already **beats CPython 3.14 on the loop / arithmetic / dispatch benchmarks** —
trailing only on the call-bound recursions (`fib`, `ackermann`), CPython's
specialised-`CALL` home turf. The **JIT** column (`--features jit`) closes that gap
and then some: it compiles integer functions to native code and beats CPython by
**~8–42× across the board**, recursions included. `ackermann` is the deep-recursion
counterpart to `fib`'s wide recursion, and exercises the JIT's recursion-depth
guard; `dispatch` is special-form-dense (`cond`/`let`/`and`/`or` every iteration)
and is the JIT's widest margin. See [OPTIMIZATION.md](./OPTIMIZATION.md) step 12 for
exactly how and why.

### List / higher-order benchmarks (now on the VM/JIT too)

These build cons-cell lists and reduce/transform them with the risp-level
`fold`/`map`/`filter`. They used to run *only* on the tree-walker, because the
prelude's `map`/`filter` captured an enclosing variable in an inner closure — a
form the VM/JIT compiler does not emit. The prelude now defines `map`/`filter`
with non-capturing tail-recursive accumulator helpers, so the whole prelude
compiles, and `--vm`/`--jit` load it: these benchmarks run on **all three
engines**. (The JIT only specialises *self-contained integer* functions to native
code; list code stays bytecode, so the `jit` column matches the `vm` column here —
the win is that they run at all, at VM speed, no longer `—`.) CPython, a mature
optimised interpreter, is still faster on cons-cell list churn — the price of
dynamic boxed lists — but the VM/JIT now close most of the tree-walker gap.

| benchmark             | tree-walker | bytecode VM | **JIT** | python | exercises                            |
| --------------------- | ----------: | ----------: | ------: | -----: | ------------------------------------ |
| `fold (+)` over 2e5   |      355 ms |       34 ms |   34 ms |  19 ms | cons-cell lists + a risp-level `fold` |
| `map` sq + `fold` 2e5 |      628 ms |       68 ms |   68 ms |  21 ms | higher-order `map`/`fold` over a list |
| `filter` + `fold` 2e5 |      530 ms |       53 ms |   54 ms |  18 ms | higher-order `filter`/`fold` over a list |

### Allocation-free pipelines: transducers and the `sum-of` fusion macro

The eager `map`/`filter`/`fold` rows above lose to CPython for one reason: they
**materialise intermediate lists**. `(fold + 0 (map sq (range 2e5)))` builds a
200k-cell range list *and* a 200k-cell mapped list before the fold ever runs — so
it is allocation-bound, while CPython's `reduce(add, map(sq, range(...)), 0)` is
lazy and allocates nothing. Two facilities run the **same computation with O(1)
intermediate allocation**, and they bracket the design space:

| benchmark               | tree-walker | bytecode VM | **JIT** | python | vm/py | jit/py |
| ----------------------- | ----------: | ----------: | ------: | -----: | ----: | -----: |
| `transduce` map+sum 2e5 |      902 ms |       60 ms |   60 ms |  20 ms |  3.00 |   2.99 |
| `sum-of` map fused 2e5  |      228 ms |       12 ms |  **3 ms** |  20 ms |  **0.58** | **0.17** |
| `sum-of` filter fused 2e5 |    227 ms |       13 ms |  **3 ms** |  18 ms |  **0.71** | **0.19** |

* **Transducers** (`(transduce (map-x f) + 0 xs)`, `transduce-range`) compose the
  pipeline into one pass with no intermediate collections — but each stage is a
  runtime closure called per element, a cross-function call the JIT cannot
  specialise. They are allocation-free (so far better than the eager rows on the
  tree-walker), yet the per-element closure dispatch keeps them at VM speed: a
  **tie-to-slightly-behind CPython's lazy `reduce`, not a win**. This is the
  honest cost of genericity.

* **`sum-of`** is a fusion *macro*: it splices the stage bodies straight into a
  monomorphic tail-recursive integer loop (`(if (> i 100000) (+ acc i) acc)`), so
  there is no call out and no list. That loop IS the self-contained integer subset
  the JIT compiles to native code — a register-only counting loop. Result:
  **0.17–0.19 × CPython on the JIT (≈5–6× faster), and even the bytecode VM beats
  CPython** (0.58–0.71 ×), because the allocation is simply gone. Same result as
  the eager `map sq + fold` / `filter + fold` rows — `68 ms → 3 ms`.

The takeaway is the genericity/JIT trade-off made measurable: a generic
closure-driven pipeline ties CPython; only the monomorphic, fused-to-integer loop
clears it — and clears it decisively, because it reaches actual machine code.

### Feature benchmarks

These exercise the *full* language. The `while`-macro benchmark used to be
tree-walker-only, but the VM/JIT path now macro-expands user `defmacro`s before
compiling, so it runs on **all three engines** (it expands to a tail-recursive
loop). The counter-closure benchmark stays tree-walker-only: it captures a mutable
cell, which the VM/JIT compiler deliberately does not emit (the driver shows `—`).

| benchmark             | tree-walker | bytecode VM | **JIT** | python | exercises                              |
| --------------------- | ----------: | ----------: | ------: | -----: | -------------------------------------- |
| `while` macro 1e6     |      817 ms |       52 ms |   52 ms |  49 ms | `defmacro` + quasiquote (a macro-defined loop) |
| counter closure 1e6   |      962 ms |          — |       — |  46 ms | closures capturing a mutable cell + `set!` |

(The `dispatch` benchmark — `cond`/`let`/`and`/`or` in a tight loop — used to live
here too, slowest of all on the tree-walker. It now compiles on the VM and JIT and
has moved up to the integer table: from ~4900 ms to **6 ms** under the JIT.)

The `while`-loop benchmark is the interesting one: it shows a control structure
that *doesn't exist* in the core language, synthesised with `defmacro` +
quasiquote and a `gensym`-hygienic helper, expanding (once, before evaluation)
into an ordinary tail-recursive loop — a feature CPython has no equivalent for.

> **[OPTIMIZATION.md](./OPTIMIZATION.md)** is a step-by-step engineering log of
> *why* each optimization worked — the mechanism behind every row of the table
> below, and what it reveals about where time goes in an interpreter.

### Why the VM wins on loops/arithmetic

- **No re-analysis.** The AST is compiled once; the VM never re-checks "is this a
  special form?", re-collects argument lists, or re-dispatches on `Value` shape.
- **Variables are array indices** (local slots / global ids resolved at compile
  time) — no string hashing to read a variable.
- **Register-cached frames + slot pool.** The active frame lives in loop registers
  and local vectors are recycled, so a steady-state call does not allocate.
- **Inline unboxed integer arithmetic.** `+ - * < > <= >= =` on two ints are
  opcodes on unboxed `i64` (delegating to the builtin only for floats / overflow,
  so semantics — including the overflow trap — are identical). CPython, by
  contrast, heap-allocates and refcounts a `PyLong` for every intermediate.
- **Self-tail-call in place.** A function tail-calling itself (the loop case)
  overwrites its locals and jumps to the top — zero per-iteration frame work.
- **Unchecked hot path.** Compiler-guaranteed indices use `get_unchecked`; the
  whole crate is built with LTO + `target-cpu=native`.

### How the JIT wins on `fib` (call-bound recursion)

`fib`'s recursion is *non-tail* (two recursive calls feed a `+`), so on the pure
VM it pays full call overhead per call — a frame, refcount traffic on the closure,
and `match`-based dispatch — and CPython's specialised inline call path edges it
(1.55×). The JIT removes the contest entirely: it compiles `fib` to a native
`extern "C" fn(i64) -> i64` that calls **itself** with a machine `call`
instruction, register-allocated, with no interpreter loop, no frame plumbing, and
no boxing. Overflow stays checked (inline sign-bit / 128-bit tests that trap to the
same `"integer overflow"` error), and self-tail-recursion compiles to a loop
back-edge (constant native stack). Only *self-contained integer* functions qualify;
everything else — and any call with a non-`Int` argument — falls back to the VM,
byte-identical. Net: `fib` goes from 1.55× behind to ~10× ahead. Details in
[OPTIMIZATION.md](./OPTIMIZATION.md) step 12.

## Capability (where they diverge — not just speed)

| program                               | risp                | Python                 |
| ------------------------------------- | ------------------- | ---------------------- |
| tail recursion 1,000,000 deep         | `500000500000`      | `RecursionError`       |
| **non**-tail recursion 1,000,000 deep | `500000500000`      | `RecursionError`       |
| `2**200` / arbitrary precision        | `error: integer overflow` | `1606…1376` (exact) |

- **Recursion depth.** Both risp engines optimise tail calls and keep their call
  stack on the heap, so deep tail *and* non-tail recursion run (bounded by RAM);
  CPython caps C-stack depth (~1000) and raises `RecursionError`.
- **Bignums.** Python integers are arbitrary precision; risp integers are `i64`
  with *checked* overflow (a typed error, never a silent wrap).

## Caveats

Small illustrative micro-benchmarks, not a rigorous suite: workloads are tiny,
each timing includes process startup, and results are machine- and
version-specific. They show orders of magnitude, not precise factors.
