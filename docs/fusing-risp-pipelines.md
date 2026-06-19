# Fusing risp's Pipelines: How to Actually Beat CPython — on the Shapes That Fuse

> **Shipped & verified (2026-06-18).** The numbers in this post are independently measured (best-of-5, whole process, lower is better). The title carries a deliberate qualifier: risp now beats CPython on the *fused integer shape* — and the measurements below are precise about exactly where that boundary sits, because the surprising part is where it *doesn't*.

risp has three execution engines — a tree-walker, a register-cached bytecode VM, and a Cranelift JIT that turns self-contained integer functions into native machine code. On the integer benchmarks the JIT is spectacular: 15–40× faster than CPython 3.14, because an `i64` lives in a CPU register and never touches the heap. On the *list* benchmarks — `fold`, `map`, `filter` — risp lost to CPython, and the instinct was "make the JIT compile those too."

That instinct aims at the wrong target. CPython doesn't win those benchmarks with a JIT — it wins them with **laziness**. This post is the design that closed the gap, and the punchline that the *existing* integer JIT does the heavy lifting, with no "real" object JIT in sight. It also documents, honestly, the tier of fusion that *doesn't* win — because measuring that was the whole point.

## The problem: eager pipelines allocate, lazy ones don't

The canonical pipeline benchmark, `reduce(add, map(sq, range(1, N)), 0)`, in risp:

```lisp
(fold + 0 (map (lambda (x) (* x x)) (range 200000 '())))
```

Every sub-expression *materializes a list*: `range` builds a 200,000-cell cons list, `map` builds **another**, `fold` walks that. Roughly **400,000 `Rc<Pair>` heap allocations** plus the refcount traffic to free them. That allocation *is* the benchmark.

CPython's `reduce(operator.add, map(lambda x: x*x, range(1, 200001)), 0)` looks identical but `range`/`map`/`filter` are **lazy iterators**: nothing materializes, the pipeline streams one element at a time at O(1) extra memory, and `reduce`/`operator.add` are C functions. The gap was never interpreter overhead — it was ~400k allocations CPython never does.

**Verified, eager risp vs CPython (2×10⁵):** VM **68 ms** / JIT 69 ms vs CPython **21 ms** — risp **3.36× slower**, exactly as the allocation story predicts. (The JIT column matches the VM: list-building code isn't integer-eligible, so the JIT leaves it as bytecode.)

The goal, precisely: drive intermediate allocation from O(n) to O(1), like CPython's streaming.

## Two ways to fuse — and the one that surprised us

### Lazy streams (the trap)

A thunk-tailed cons stream *looks* like a lazy iterator but **allocates per element** — a cons cell *plus* a thunk closure each step. That's worse than eager, not better. If your fusion allocates a node per element, it isn't fusion. Confirmed in the design; not pursued.

### Generic transducers (allocation-free… and still slower)

The design that delivers O(1) intermediate allocation is **transducers**: compose transformations of a *reducing function*, then run one reduce that pushes each element through the whole composed transform straight into the accumulator. No intermediate collection at any stage:

```lisp
(transduce (map-x (lambda (x) (* x x))) + 0 xs)   ; xs traversed once, nothing built
```

This is genuine fusion — `map-x`/`filter-x` wrap a reducing step instead of building lists. And here is the result that makes this post worth writing:

**Verified, generic `transduce` (map+sum, 2×10⁵):** VM **63 ms** / JIT 63 ms vs CPython **23 ms** — still **2.78× slower**.

Allocation-free, and it *still loses.* Removing the 400k allocations moved risp from 3.36× to 2.78× — real, but nowhere near parity. **Eliminating allocation alone does not beat CPython.** The remaining bottleneck is the **per-element generic closure call**: `transduce` invokes a closure for every element, and a generic closure is exactly what the JIT *cannot* specialize — it isn't a self-contained integer function. risp's VM pays per-element closure-dispatch where CPython's C `reduce` does not. The allocation was a big chunk; it wasn't the whole gap.

This is the honest, non-obvious finding: laziness/fusion is *necessary* to be competitive, but for a dynamically-typed VM it is not *sufficient* to win.

## What actually beats CPython: fuse all the way to an i64 loop

The win needs both halves — kill the allocation **and** kill the per-element closure, leaving a self-contained integer loop the existing JIT compiles to native. That's a **specialized fusion macro** — call it `sum-of` — that reduces a `map`/`filter` pipeline over an integer range directly to a number, expanding to a tail-recursive `i64` loop with no list and no closure:

**Verified `sum-of` (fused map, 2×10⁵):** tree **233 ms** / VM **13 ms** / JIT **4 ms** vs CPython **24 ms** → **JIT/py 0.16, ~6× faster.**
**Verified `sum-of` (fused filter, 2×10⁵):** JIT **4 ms** vs CPython **19 ms** → **0.19, ~5× faster.**

Watch the cascade on one workload: **eager 68 ms → generic-fused (VM) 13 ms → monomorphic-fused (JIT) 4 ms.** Fusion buys the first ~5×; reaching the JIT buys the rest. And it's genuinely native, not a constant-folding fluke — at **20,000,000** elements the JIT runs in **0.01 s** vs the VM's **0.79 s**, a **~79×** gap that only a real register loop produces. Parity holds: the fused result is bit-identical (`2666686666700000`) across tree = VM = JIT.

### The enabling change (and the limit that remains)

Two compiler facts shaped this, and the implementation moved one of them:

- **The VM/JIT path now macroexpands.** Previously the bytecode compiler bailed on macros to the tree-walker; now it expands them, so the `sum-of` *macro* expands on the `--vm`/`--jit` path and its `i64` loop reaches the JIT. (Bonus: the `while`-macro benchmark now runs on the VM/JIT too.)
- **Captured-variable closures still don't compile on the VM.** This is precisely why generic `transduce` stays closure-bound at ~2.8×: its composed closures capture `f`/`p`, so they run on the VM but are never JIT-eligible. The fusion macro wins *because* it produces no closure to capture anything — just integers in registers.

## The precise boundary — three tiers

| pipeline (2×10⁵) | engine | time | vs CPython |
| --- | --- | ---: | ---: |
| eager `map`+`fold` (builds ~400k cons) | VM/JIT | 68 / 69 ms | **3.36× slower** |
| generic `transduce` (alloc-free, closure-bound) | VM/JIT | 63 ms | **2.78× slower** |
| `sum-of` fused map → `i64` loop | **JIT** | **4 ms** | **~6× faster** |
| `sum-of` fused filter → `i64` loop | **JIT** | **4 ms** | **~5× faster** |

Read top to bottom, that table *is* the thesis. Eager list-building loses on allocation. Generic transducers delete the allocation but lose on per-element closure dispatch the JIT can't specialize. Only the **monomorphic, fused-to-integer** shape — no list, no closure, pure `i64` — reaches the JIT and beats CPython, by the same mechanism the `fib`/`arith`/`dispatch` benchmarks already do: native code on unboxed integers versus CPython's boxed `PyLong`s and bytecoded lambda.

The boundary is sharp and worth stating without spin: **`sum-of` is a specialized fusion form** (reduce a map/filter pipeline over an integer range to a number), **not general list processing.** General `map`/`filter` over arbitrary values still build lists; generic transducers over arbitrary functions are alloc-free but ~3× off CPython. risp beats CPython *exactly* on the shape that fuses to integers — and that shape is common enough (numeric reductions, counts, sums, filtered aggregates) to matter.

## The lesson

The route to beating CPython on pipelines ran through **fusion into the existing i64 JIT**, not through a bigger JIT. The bigger JIT — boxed values, heap allocation, refcounting, and closure dispatch in machine code — would have been weeks of the most hazardous compiler work for a payoff capped at ~1.5–2.5×, because it attacks interpretation overhead while leaving allocation, and then closure-dispatch, in place. Fusion deletes the allocation; monomorphization deletes the closure; the JIT that already exists does the rest.

It is the lazy answer in both senses: less new machinery, and it wins by *not doing work* — the 400,000 allocations that were never necessary, and the per-element dispatch that a specialized loop never needs.

---

*Verification: 82 integration tests, 20 VM tests, 16 JIT tests, 48 lib tests — all green; clippy clean. Numbers are best-of-5 whole-process on the author's machine; yours will differ, but the ratios — eager loses, generic-fused loses smaller, monomorphic-fused wins — are the durable result.*
