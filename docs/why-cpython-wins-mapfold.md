# Your JIT Won't Save You: Why a Native-Compiling Lisp Loses to CPython on `map`

risp is a small Lisp written in Rust. It has three execution engines: a tree-walking
interpreter, a register-cached bytecode VM, and — behind `--features jit` — a
Cranelift-backed JIT that compiles integer functions to native machine code. On the
integer benchmarks, that JIT is not subtle about its advantage:

```
benchmark              tree-walker     VM      JIT    CPython 3.14
fib(30)                    1670 ms   108 ms    7 ms      62 ms
arith loop 2e6             2382 ms   100 ms    5 ms      93 ms
dispatch 2e6               4841 ms   213 ms    5 ms     211 ms
```

`fib(30)` in **7 milliseconds**. That is ~9× faster than CPython, and the
`dispatch` loop is ~40× faster. When you compile `i64` arithmetic straight to
registers, you leave a bytecode interpreter — any bytecode interpreter, CPython
included — in the dust.

So when we taught risp's prelude (`fold`, `map`, `filter`) to run on the VM and JIT
instead of only the tree-walker, the expectation wrote itself: run `mapfold` under
`--jit`, get the same kind of number, victory lap.

It did not happen. And *why* it didn't happen is the interesting part — because the
reason is not what almost everyone guesses, and it says something general about where
dynamic-language performance actually comes from.

## The surprise: the JIT does nothing here

Here are the list/higher-order rows from the same run:

```
benchmark              tree-walker     VM      JIT    CPython 3.14
fold(+) over 2e5            351 ms    33 ms   32 ms      18 ms
map sq + fold 2e5          622 ms    65 ms   65 ms      21 ms
filter + fold 2e5          531 ms    52 ms   52 ms      20 ms
```

Two things jump out.

First, **the JIT column equals the VM column.** `65 ms` and `65 ms`. Compare that to
the integer rows, where `jit` (7 ms) sits *far* below `vm` (108 ms). That gap — the
order of magnitude between VM and JIT — *is* the native code. Its presence means
Cranelift compiled the function; its absence means Cranelift looked at the function
and walked away. For `map sq + fold`, `--jit` and `--vm` are the same program: the
JIT left the list code as bytecode and did not emit a single instruction of machine
code for it.

Second, **CPython wins.** 21 ms vs risp's 65 ms, on the exact workload where risp's
JIT is supposed to be a superweapon. The native-compiling Lisp loses to the
"slow scripting language" by 3×.

If you stop reading here you'll conclude the JIT is broken or the prelude is badly
written. Neither is true.

## Why the JIT can't (and shouldn't) eat list code

risp's JIT is an *integer* JIT, by design. Its eligibility analysis asks one
question of every function: is this self-contained `i64` arithmetic — `if`, `let`,
`cond`, `and`/`or`, the comparison and math operators, and calls to other functions
just like it? If yes, every value lives in a CPU register and Cranelift emits a tight
native loop. If no, the function stays on the bytecode VM.

`map`, `filter`, and `fold` are emphatically "no." Look at what they touch:

- **Tagged values.** Their arguments aren't `i64`; they're `Value`, a 24-byte tagged
  enum (int, float, string, symbol, **pair**, closure, builtin, …). You can't keep a
  `Value` in a register the way you keep an `i64`.
- **Heap-allocated cons cells.** A list in risp is a chain of `Rc<Pair>` — every
  `cons` is a heap allocation. `map` *builds a new list*: one allocation per element.
- **Reference counting.** Every `car`/`cdr`/`cons` clones and drops `Rc`s. Native
  code would have to emit the inc/dec/`Drop` logic correctly — the part of a
  dynamic-language JIT most likely to corrupt memory if you get it wrong.
- **Dynamic dispatch.** `map` calls the `f` you handed it, which could be a builtin
  (a Rust `fn` pointer), a compiled closure (bytecode), or a tree-walker closure.
  That's a runtime branch, not a static call.

To native-compile that, you don't *extend* the integer JIT — you build a second,
much larger one: a boxed-value JIT with a heap-allocation ABI, refcounting in machine
code, and closure dispatch. That's the kind of machinery a serious Scheme
implementation spends years on. For a "small, std-only Lisp," it would dwarf the rest
of the codebase. So the JIT abstaining here isn't a bug; it's the correct call by a
deliberately narrow tool.

But that still leaves the real question. Even granting the JIT can't help — **why is
CPython, which also doesn't JIT this, three times faster?**

## The real reason: laziness, not codegen

Here is the CPython benchmark:

```python
reduce(operator.add, map(lambda x: x * x, range(1, 200001)), 0)
```

In Python 3, `range`, `map`, and `filter` are **lazy iterators**. That pipeline
allocates *no intermediate list*. It streams:

> pull one `x` from `range` → square it → hand it to `reduce` → fold it into the
> accumulator → discard → repeat.

Peak extra memory is one element at a time. `functools.reduce` and `operator.add`
are implemented in **C**, so the fold loop is a C `while` loop, not Python bytecode.
Only the `lambda x: x*x` runs as bytecode per element, on CPython 3.11+'s adaptive
specializing interpreter, which inline-caches `int * int` down to a fast path. The
transient `PyLong` objects the squares produce are small, short-lived, and recycled
almost immediately by `pymalloc`'s arena free-lists.

Now look at what risp's benchmark actually does:

```lisp
(fold + 0 (map (lambda (x) (* x x)) (range 200000)))
```

risp's `map`, `filter`, and `range` are **eager**. Each one materializes a full list
before the next stage runs:

- `(range 200000)` builds a **200,000-cell** cons list.
- `(map sq …)` walks it and builds **another 200,000-cell** cons list.
- *then* `fold` walks that.

That's roughly **400,000 `Rc<Pair>` heap allocations** — plus the refcount traffic to
build and tear them down — that CPython never performs. At a conservative 50–100 ns
per allocate-and-free, that's *most* of risp's 65 ms, right there, before any
arithmetic happens.

This is the whole story in one sentence: **risp is allocation-bound; CPython is
streaming.** The bottleneck isn't interpreter dispatch — the thing a JIT removes —
it's the heap. CPython didn't win this benchmark with a faster interpreter or a JIT.
It won by *not building the lists in the first place.*

Which means the instinct "compile it to machine code to go faster" aims at the wrong
target. You could emit perfect native code for the traversal and still pay 400,000
allocations. The JIT was never the lever.

## So where *are* the ways to beat it?

Ranked by payoff-to-effort:

**1. Laziness / fusion — the real lever, and it needs no JIT.** Fuse `map` and `fold`
so no intermediate list is ever built: stream square-and-accumulate, exactly like
CPython. That deletes ~200,000 allocations outright. Make `range` lazy too and you
delete the other ~200,000. Once risp isn't allocation-bound, the comparison flips —
because risp's per-element arithmetic is *cheaper* than CPython's (no `PyLong`
boxing), especially once the JIT is involved. This is a library/representation
change — lazy sequences, or transducer-style fused pipelines — not a compiler change.

**2. A bump/arena allocator for cons cells.** If you want to keep eager lists with
their simple semantics, attack the allocation cost directly: region-allocate the
cells for the computation's lifetime instead of an individual `malloc` + `Rc` per
cell. CPython's `pymalloc` is good; a purpose-built arena for a short-lived
list-heavy phase can be better. Smaller change, same bottleneck, no new evaluator.

**3. The punchline — fusion makes the *existing* JIT win.** Here's where it comes back
around. The reason the integer JIT couldn't touch `mapfold` is that the lists forced
boxed values and heap traffic into the loop. **Fuse the pipeline and the lists
disappear** — and what's left is a self-contained integer loop: pull an `i64`,
square it, add it to an `i64` accumulator. That is *exactly* the shape the existing
Cranelift JIT already compiles to native code and already beats CPython 15–40× on.
You don't need a boxed-value JIT at all. You need to remove the lists so the integer
JIT you already have becomes applicable. Laziness and the JIT aren't competing
answers; fusion is what unlocks the JIT.

## The takeaway

The seductive wrong answer was "the JIT runs the VM, so just make the JIT compile the
prelude too." The JIT *does* run on the VM — it native-compiles the eligible integer
functions and leaves the rest as bytecode — and the list functions are not, and
cannot reasonably be made, eligible. Chasing that path means building a second,
enormous JIT to attack a bottleneck (allocation) that the JIT doesn't even address.

The actual lesson generalizes well beyond risp: **on data-structure-heavy code, the
dominant cost is usually allocation and memory traffic, not interpreter dispatch.**
That's why CPython's lazy iterators beat a native-compiling Lisp here, and it's why
the highest-leverage optimization is almost always *doing less allocation*, not
*executing the same allocations faster*. Codegen is the answer when values live in
registers. When they live on the heap, the answer is to stop putting them there.

The follow-on work — fused, allocation-free `map`/`fold` (and a lazy `range`), with
the integer JIT picking up the de-listed loop — is in progress as of this writing.
The interesting bet isn't "can native code beat CPython?" It's "can risp stop
allocating fast enough to make that question moot?" We think it can — and that when
it does, the same 7-millisecond JIT that owns `fib` will quietly own `mapfold` too.
