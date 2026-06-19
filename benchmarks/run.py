#!/usr/bin/env python3
"""Benchmark risp against Python on equivalent workloads.

Each pair (NAME.lisp / NAME.py) must print the SAME result; the driver verifies
that, then reports the best wall-clock of REPS runs (whole process, including
interpreter startup) for every risp engine that can run the program:

  tree  — the tree-walker (default; the whole language)
  vm    — the bytecode VM            (risp --vm FILE)
  jit   — the Cranelift JIT          (risp --jit FILE; needs `--features jit`)

An engine that cannot run a given program (e.g. the VM/JIT on the list/HOF
benchmarks, or `--jit` on a build without the feature) shows `—` and is skipped.

Usage:  python3 benchmarks/run.py
        (build first: cargo build --release [--features jit])
"""

import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
RISP = os.path.join(HERE, "..", "target", "release", "risp")
REPS = 5

# (column label, argv prefix)
ENGINES = [
    ("tree", [RISP]),
    ("vm", [RISP, "--vm"]),
    ("jit", [RISP, "--jit"]),
]

# (label, basename)
BENCHES = [
    ("fib(30)  — recursion/calls", "fib"),
    ("ackermann(3,8)  — deep recursion", "ackermann"),
    ("sum 1..1e6  — iteration", "tailsum"),
    ("arith loop 2e6  — int math", "arith"),
    ("fold(+) over 2e5  — list+reduce", "listfold"),
    ("map sq + fold 2e5  — higher-order", "mapfold"),
    ("filter + fold 2e5  — higher-order", "filter"),
    ("while macro 1e6  — defmacro", "macros"),
    ("counter 1e6  — closures", "closures"),
    ("dispatch 2e6  — cond/let/and/or", "dispatch"),
    # Allocation-free pipelines (fusion / transducers). The eager mapfold/filter
    # rows above lose to CPython because they materialise intermediate lists;
    # these run the SAME computation with O(1) intermediate allocation. The
    # `transduce` row is the generic closure-per-element path (ties CPython's lazy
    # reduce); the `sum-of` rows are the monomorphic fusion macro the `--jit`
    # engine compiles to a native integer loop (beats CPython).
    ("transduce map+sum 2e5  — generic", "transduce_mapfold"),
    ("sum-of map fused 2e5  — fusion→jit", "fused_mapfold"),
    ("sum-of filter fused 2e5  — fusion→jit", "fused_filter"),
]


def best_time(cmd):
    """Best wall-clock over REPS runs, or (None, stderr) if the command fails."""
    out = None
    best = None
    for _ in range(REPS):
        t0 = time.perf_counter()
        r = subprocess.run(cmd, capture_output=True, text=True)
        dt = time.perf_counter() - t0
        if r.returncode != 0:
            return None, r.stderr.strip()
        out = r.stdout.strip()
        best = dt if best is None else min(best, dt)
    return best, out


def fmt_ms(t):
    return "—" if t is None else f"{t * 1000:.0f}ms"


def fmt_ratio(t, pt):
    return "—" if (t is None or pt is None or pt == 0) else f"{t / pt:.2f}"


def main():
    if not os.path.exists(RISP):
        sys.exit("build the release binary first: cargo build --release [--features jit]")
    print(f"risp vs Python {sys.version.split()[0]}  (best of {REPS}, whole process, lower is better)\n")
    head = f"{'benchmark':<34}" + "".join(f"{e:>8}" for e, _ in ENGINES)
    head += f"{'python':>9}{'vm/py':>8}{'jit/py':>8}  result"
    print(head)
    print("-" * len(head))
    for label, base in BENCHES:
        lisp = os.path.join(HERE, base + ".lisp")
        py = os.path.join(HERE, base + ".py")
        pt, po = best_time([sys.executable, py])
        times = {}
        result = "ok"
        for name, prefix in ENGINES:
            t, o = best_time(prefix + [lisp])
            times[name] = t
            # Only engines that actually ran are held to the reference output.
            if t is not None and po is not None and o != po:
                result = f"MISMATCH[{name}] {o!r} vs {po!r}"
        row = f"{label:<34}" + "".join(f"{fmt_ms(times[e]):>8}" for e, _ in ENGINES)
        row += f"{fmt_ms(pt):>9}{fmt_ratio(times['vm'], pt):>8}{fmt_ratio(times['jit'], pt):>8}  {result}"
        print(row)
    print("\n(vm/py and jit/py < 1.00 means risp beat CPython.  `—` = engine can't run that program.)")


if __name__ == "__main__":
    main()
