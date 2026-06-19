//! Correctness tests for the optional Cranelift JIT (`risp::jit`, `--features
//! jit`). The JIT engine runs on the bytecode VM with integer functions
//! accelerated by native code; every result and error it produces must match the
//! complete tree-walking evaluator — including when it DECLINES to specialize
//! (non-integer args, non-integer programs, redefined operators).
#![cfg(feature = "jit")]

use risp::{Interpreter, jit};

/// Tree-walker result, normalized to `Ok(value)` / `Err(message)` strings.
fn tree(src: &str) -> Result<String, String> {
    Interpreter::new()
        .run_source(src)
        .map(|v| v.to_string())
        .map_err(|e| e.to_string())
}

/// JIT engine result, normalized the same way.
fn jitted(src: &str) -> Result<String, String> {
    jit::run_str(src)
        .map(|v| v.to_string())
        .map_err(|e| e.to_string())
}

/// Assert the JIT engine and the tree-walker agree, returning the shared output.
fn agree(src: &str) -> String {
    let t = tree(src);
    let j = jitted(src);
    assert_eq!(t, j, "JIT disagrees with tree-walker for {src:?}");
    match t {
        Ok(v) => v,
        Err(e) => format!("error: {e}"),
    }
}

#[test]
fn integer_functions_match_tree_walker() {
    // Non-tail self-recursion (fib): two recursive calls feeding a `+`.
    assert_eq!(
        agree("(def fib (lambda (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))) (fib 25)"),
        "75025"
    );
    // Self tail-recursion (becomes a native loop).
    assert_eq!(
        agree("(def s (lambda (n acc) (if (= n 0) acc (s (- n 1) (+ acc n))))) (s 100000 0)"),
        "5000050000"
    );
    // Arithmetic-dense loop with `*` (exercises the i128 overflow check path).
    agree(
        "(def l (lambda (i a) (if (= i 0) a (l (- i 1) (+ a (- (* i i) (* 3 i))))))) (l 100000 0)",
    );
    // All comparison operators.
    for (op, expect) in [
        ("<", "#t"),
        (">", "#f"),
        ("<=", "#t"),
        (">=", "#f"),
        ("=", "#f"),
    ] {
        assert_eq!(
            agree(&format!("(def c (lambda (a b) ({op} a b))) (c 2 5)")),
            expect
        );
    }
}

#[test]
fn bool_returning_and_nested_if_match() {
    // Bool-returning function with nested `if` — the boundary must rebox 0/1 as a
    // risp Bool, not an Int.
    let src = "(def even? (lambda (n) (if (= n 0) #t (if (= n 1) #f (even? (- n 2))))))";
    assert_eq!(agree(&format!("{src} (even? 1000)")), "#t");
    assert_eq!(agree(&format!("{src} (even? 7)")), "#f");
}

#[test]
fn negative_and_boundary_arithmetic_match() {
    // Negative arguments and intermediate values.
    assert_eq!(
        agree("(def f (lambda (n) (+ (* n n) (- 0 n)))) (f -7)"),
        "56"
    );
    // Just below i64::MAX: 3037000499^2 must NOT false-trigger the overflow trap.
    agree("(def sq (lambda (n) (* n n))) (sq 3037000499)");
}

#[test]
fn overflow_traps_like_the_tree_walker() {
    // Overflow INSIDE a jit'd function must raise the same typed error.
    let src = "(def sq (lambda (n) (* n n))) (sq 4000000000)";
    assert!(jitted(src).is_err());
    assert_eq!(tree(src), jitted(src));
    // Addition overflow too.
    let add = "(def g (lambda (n) (+ n n))) (g 9223372036854775807)";
    assert!(jitted(add).is_err());
    assert_eq!(tree(add), jitted(add));
}

#[test]
fn self_tail_recursion_runs_in_constant_space() {
    // 5,000,000-deep self tail-call compiles to a native loop, so it neither
    // grows the native stack nor the VM heap stack.
    assert_eq!(
        jitted("(def loop (lambda (n a) (if (= n 0) a (loop (- n 1) (+ a 1))))) (loop 5000000 0)")
            .unwrap(),
        "5000000"
    );
}

#[test]
fn deep_non_tail_recursion_deopts_instead_of_overflowing() {
    // Linear non-tail self-recursion is unbounded on the native C stack. The JIT
    // must DEOPT to the heap-stack VM and return the same value as the
    // tree-walker, NOT abort the process with a stack overflow.
    // (Regression: before the depth guard this exited 134 / "stack overflow".)
    assert_eq!(
        agree("(def sum (lambda (n) (if (< n 1) 0 (+ n (sum (- n 1)))))) (sum 1000000)"),
        "500000500000"
    );
    // Same root cause with an `=` base case.
    assert_eq!(
        agree("(def s (lambda (n) (if (= n 0) 0 (+ n (s (- n 1)))))) (s 1000000)"),
        "500000500000"
    );
    // Just below and just above the native depth limit both match the tree-walker
    // (below stays native; above deopts to the VM).
    assert_eq!(
        agree("(def s (lambda (n) (if (< n 1) 0 (+ n (s (- n 1)))))) (s 5000)"),
        "12502500"
    );
    assert_eq!(
        agree("(def s (lambda (n) (if (< n 1) 0 (+ n (s (- n 1)))))) (s 50000)"),
        "1250025000"
    );
    // fib stays JIT-fast despite the guard: its recursion is only ~30 deep.
    assert_eq!(
        agree("(def fib (lambda (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))) (fib 28)"),
        "317811"
    );
}

#[test]
fn cond_let_and_or_match_tree_walker() {
    // A function whose body uses all four forms in a self-tail-recursive loop —
    // the dispatch benchmark's shape. It must JIT and match the tree-walker.
    let step = "(def step (lambda (i k acc)
                  (if (= i 0) acc
                      (let ((nk (if (>= k 4) 0 (+ k 1))) (j (- i 1)))
                        (step j nk
                          (cond ((and (= k 0) (> i 0)) (+ acc 1))
                                ((or (= k 1) (= k 2)) (+ acc 2))
                                ((= k 3) (let ((t (* k k))) (+ acc t)))
                                (else (+ acc 5))))))))";
    assert_eq!(agree(&format!("{step} (step 2000000 0 0)")), "7600000");

    // `let` with parallel bindings, used in arithmetic.
    assert_eq!(
        agree("(def h (lambda (x) (let ((a (+ x 1)) (b (* x 2))) (+ a b)))) (h 10)"),
        "31"
    );
    // bool-returning `and`/`or` predicate.
    let p = "(def p (lambda (n) (and (> n 0) (< n 10))))";
    assert_eq!(agree(&format!("{p} (p 5)")), "#t");
    assert_eq!(agree(&format!("{p} (p 50)")), "#f");
    // `cond` selecting among let/and/or bodies.
    let c = "(def f (lambda (k) (cond ((and (= k 0) #t) 1) ((or (= k 1) (= k 2)) 2) ((= k 3) (let ((t (* k k))) t)) (else 9))))";
    for (arg, want) in [("0", "1"), ("1", "2"), ("2", "2"), ("3", "9"), ("7", "9")] {
        assert_eq!(agree(&format!("{c} (f {arg})")), want);
    }
}

#[test]
fn jit_short_circuit_skips_unevaluated_operand() {
    // `or` must NOT evaluate the recursive call once the first operand is true —
    // otherwise this would recurse without bound. Matches the tree-walker.
    assert_eq!(
        agree("(def s (lambda (n) (or (< n 0) (s (- n 1))))) (s -1)"),
        "#t"
    );
}

#[test]
fn deep_non_tail_recursion_with_cond_let_deopts() {
    // Non-tail recursion buried under cond+let still overflows the native stack
    // without the guard; it must deopt to the VM and return the tree-walker value.
    assert_eq!(
        agree(
            "(def sum (lambda (n) (cond ((< n 1) 0) (else (let ((m (- n 1))) (+ n (sum m))))))) (sum 1000000)"
        ),
        "500000500000"
    );
}

#[test]
fn declines_ineligible_special_forms() {
    // cond WITHOUT else can yield `()` (untyped) → not JIT-eligible; runs on the
    // VM and still matches the tree-walker.
    assert_eq!(agree("(def f (lambda (n) (cond ((> n 0) 1)))) (f 5)"), "1");
    assert_eq!(
        agree("(def f (lambda (n) (cond ((> n 0) 1)))) (f -5)"),
        "()"
    );
    // test-only cond clause → ineligible (Int test would mis-branch) → VM path.
    assert_eq!(
        agree("(def f (lambda (n) (cond ((+ n 1)) (else 0)))) (f 4)"),
        "5"
    );
}

#[test]
fn declines_non_integer_arguments() {
    // `f` is JIT-eligible, but a float argument must take the VM path (no native
    // call) and still match the tree-walker.
    assert_eq!(agree("(def f (lambda (x) (+ x x))) (f 2.5)"), "5.0");
    // Same function, both an int and a float call in one program.
    assert_eq!(agree("(def f (lambda (x) (* x x))) (f 3)"), "9");
    assert_eq!(agree("(def f (lambda (x) (* x x))) (f 1.5)"), "2.25");
}

#[test]
fn declines_non_integer_programs() {
    // Lists/`cons` → nothing eligible; the whole program runs on the VM.
    assert_eq!(
        agree("(def range (lambda (n a) (if (= n 0) a (range (- n 1) (cons n a))))) (range 5 '())"),
        "(1 2 3 4 5)"
    );
    // No functions at all.
    assert_eq!(agree("(+ 1 2)"), "3");
    // An anonymous lambda is not a top-level def → not specialized, still correct.
    assert_eq!(agree("((lambda (n) (* n n)) 7)"), "49");
}

#[test]
fn fused_sum_of_pipeline_matches_tree_walker() {
    // The `sum-of` fusion macro expands to a self-contained integer loop the JIT
    // compiles to native code. Its result must equal the tree-walker's, for the
    // pure-map, pure-filter, and composition cases — including a large N that
    // runs through the native loop.
    assert_eq!(agree("(sum-of (map (x) (* x x)) (range 1 1001))"), "333833500");
    assert_eq!(agree("(sum-of (filter (x) (> x 500)) (range 1 1001))"), "375250");
    assert_eq!(
        agree("(sum-of (map (x) (* x x)) (filter (x) (> x 500)) (range 1 1001))"),
        agree(
            "(def rl (lambda (n a) (if (= n 0) a (rl (- n 1) (cons n a))))) \
             (fold + 0 (filter (lambda (s) (> s 500)) (map (lambda (x) (* x x)) (rl 1000 '()))))"
        )
    );
    // Large N exercises the NATIVE loop (identity map stays within i64).
    assert_eq!(agree("(sum-of (map (x) x) (range 1 2000001))"), "2000001000000");
}

#[test]
fn fused_pipeline_overflow_traps_like_tree_walker() {
    // Overflow inside the fused native loop raises the SAME error the tree-walker
    // does (sum of cubes over a big range exceeds i64).
    assert_eq!(
        agree("(sum-of (map (x) (* x (* x x))) (range 1 3000000))"),
        "error: integer overflow"
    );
}

#[test]
fn fused_loop_inside_call_argument_is_specialized() {
    // `(print (sum-of …))` puts the expanded loop `def` in a call-argument
    // position (still global scope); it must still be found and specialized, and
    // agree with the tree-walker — exercising `collect_global_defs`.
    assert_eq!(agree("(print (sum-of (map (x) (* x x)) (range 1 501)))"), "()");
}

#[test]
fn redefined_operator_is_not_specialized_as_primitive() {
    // Rebinding `+` must take effect: the JIT must not treat `(+ a b)` as the
    // integer primitive. `g` falls back; the rebound `+` (returning 42) wins.
    assert_eq!(
        agree("(def + (lambda (a b) 42)) (def g (lambda (n) (+ n n))) (g 5)"),
        "42"
    );
}
