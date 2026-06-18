# risp vs Python benchmarks

Equivalent workloads written in both risp and Python, timed side by side. Each
`NAME.lisp` / `NAME.py` pair prints the **same** result; the driver verifies that
before reporting timings, so the comparison is apples-to-apples.

risp has three execution engines:

- the **tree-walker** (default) — the complete language (macros, full closures,
  `cond`/`let`/`and`/`or`, …);
- the **bytecode VM** (`risp --vm FILE`) — a compiler + register-cached stack VM
  for a core subset (literals, vars, `if`, `def`, `set!`, `lambda`, `begin`,
  `let`, `cond`, `and`/`or`, calls + tail calls, inline integer arithmetic). It is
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

### Feature benchmarks (tree-walker only)

These exercise the *full* language — features the VM/JIT subset deliberately
doesn't cover — so they run only on the tree-walker (the driver shows `—` for VM
and JIT), and here CPython, a mature optimised interpreter, is faster. That gap is
exactly the price of these dynamic features, and exactly why the VM/JIT exist to
accelerate the integer core.

| benchmark             | tree-walker | python | exercises                              |
| --------------------- | ----------: | -----: | -------------------------------------- |
| `while` macro 1e6     |      818 ms |  47 ms | `defmacro` + quasiquote (a macro-defined loop) |
| counter closure 1e6   |      966 ms |  44 ms | closures capturing a mutable cell + `set!` |
| `fold (+)` over 2e5   |      349 ms |  17 ms | cons-cell lists + a risp-level `fold`   |
| `map` sq + `fold` 2e5 |      671 ms |  19 ms | higher-order `map`/`fold` over a list   |

(The `dispatch` benchmark — `cond`/`let`/`and`/`or` in a tight loop — used to live
here too, slowest of all on the tree-walker. It now compiles on the VM and JIT and
has moved up to the integer table: from 4965 ms to **5 ms** under the JIT.)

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
