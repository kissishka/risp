//! Correctness tests for the bytecode VM fast path (`risp::vm`).
//!
//! The VM currently compiles a core subset (literals, vars, `if`, `def`, `set!`,
//! `lambda`, `begin`, calls + tail calls, inline arithmetic). Every result it
//! produces must match the complete tree-walking evaluator.

use risp::{Interpreter, vm};

fn vm_eval(src: &str) -> String {
    vm::run_str(src).unwrap().to_string()
}

/// Assert the VM and the tree-walker agree (and return that shared result).
fn agree(src: &str) -> String {
    let interp = Interpreter::new();
    let tree = interp.run_source(src).unwrap().to_string();
    let got = vm_eval(src);
    assert_eq!(tree, got, "VM disagrees with tree-walker for {src:?}");
    got
}

#[test]
fn arithmetic_and_conditionals() {
    assert_eq!(agree("(+ 1 2)"), "3");
    assert_eq!(agree("(* 6 (- 10 3))"), "42");
    assert_eq!(agree("(+ 1 2 3 4 5)"), "15"); // >2 args go through the builtin
    assert_eq!(agree("(if (< 1 2) (quote yes) (quote no))"), "yes");
    assert_eq!(agree("(if (= 2 3) 1 (if (> 5 4) 10 20))"), "10");
    assert_eq!(agree("(+ 1 2.0)"), "3.0"); // fast path falls back to float
}

#[test]
fn recursion_matches_tree_walker() {
    assert_eq!(
        agree("(def fib (lambda (n) (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))) (fib 20)"),
        "6765"
    );
    // Mutual recursion via globals.
    let prog = "(def evn (lambda (n) (if (= n 0) #t (od (- n 1)))))
                (def od  (lambda (n) (if (= n 0) #f (evn (- n 1)))))
                (evn 100)";
    assert_eq!(agree(prog), "#t");
}

#[test]
fn tail_recursion_runs_in_constant_space() {
    // 5,000,000-deep tail loop: reuses the VM frame, so it does not grow the
    // VM's heap call stack — let alone the Rust stack.
    let prog = "(def loop (lambda (n acc) (if (= n 0) acc (loop (- n 1) (+ acc 1)))))
                (loop 5000000 0)";
    assert_eq!(vm_eval(prog), "5000000");
}

#[test]
fn variadic_and_begin() {
    assert_eq!(agree("((lambda (a . rest) rest) 1 2 3)"), "(2 3)");
    assert_eq!(agree("(begin 1 2 (+ 1 2))"), "3");
}

#[test]
fn inline_overflow_traps_like_the_builtin() {
    // The inline arithmetic fast path delegates overflow to the builtin's typed
    // error rather than wrapping — matching the rest of risp.
    assert!(vm::run_str("(* 9223372036854775807 2)").is_err());
    assert!(vm::run_str("(+ 9223372036854775807 1)").is_err());
}

#[test]
fn redefined_operators_are_not_inlined() {
    // Rebinding a core operator must take effect on the VM too — the inline
    // arithmetic fast path is suppressed for any operator the program redefines.
    assert_eq!(agree("(def + (lambda (a b) 999)) (+ 1 2)"), "999");
    assert_eq!(
        agree("(def < (lambda (a b) (quote redefined))) (< 1 2)"),
        "redefined"
    );
    // A program that does NOT redefine them still inlines and is correct.
    assert_eq!(agree("(+ 1 2)"), "3");
    assert_eq!(agree("(< 1 2)"), "#t");
}

#[test]
fn arity_error_reports_bound_name() {
    // The VM must name `def`-bound functions in arity errors, exactly like the
    // tree-walker (tests/integration.rs::named_closure_arity_error_uses_name).
    // Regression guard: the compiler stamps the bound name onto the proto.
    match vm::run_str("(def sq (lambda (x) (* x x))) (sq 1 2 3)") {
        Err(risp::error::RispError::Arity { name, .. }) => assert_eq!(name, "sq"),
        other => panic!("expected named arity error, got {other:?}"),
    }
    // Variadic too: "at least N" path also reports the bound name.
    match vm::run_str("(def f (lambda (a b . r) a)) (f 1)") {
        Err(risp::error::RispError::Arity { name, .. }) => assert_eq!(name, "f"),
        other => panic!("expected named arity error, got {other:?}"),
    }
    // Anonymous lambdas still fall back to "lambda".
    match vm::run_str("((lambda (x) x) 1 2)") {
        Err(risp::error::RispError::Arity { name, .. }) => assert_eq!(name, "lambda"),
        other => panic!("expected anonymous arity error, got {other:?}"),
    }
}

#[test]
fn and_or_match_tree_walker() {
    assert_eq!(agree("(and 1 2 3)"), "3"); // returns the last truthy value
    assert_eq!(agree("(and 1 #f 3)"), "#f"); // short-circuits, returns the falsy
    assert_eq!(agree("(and)"), "#t");
    assert_eq!(agree("(or #f () 7)"), "7"); // first truthy
    assert_eq!(agree("(or #f ())"), "()"); // last when all falsy
    assert_eq!(agree("(or)"), "()");
    assert_eq!(agree("(and 1 (or #f 5) 9)"), "9");
    // Short-circuit must NOT evaluate the skipped operand (would error).
    assert_eq!(agree("(and #f (car 1))"), "#f");
    assert_eq!(agree("(or 7 (car 1))"), "7");
}

#[test]
fn cond_matches_tree_walker() {
    assert_eq!(agree("(cond (#f 1) (#t 2) (else 3))"), "2");
    assert_eq!(agree("(cond (#f 1))"), "()"); // no clause matches, no else
    assert_eq!(agree("(cond (42))"), "42"); // test-only clause yields the test
    assert_eq!(agree("(cond (#f 1) (7))"), "7");
    assert_eq!(agree("(cond (#f 1) (else))"), "()"); // empty else body
    assert_eq!(agree("(cond (#t 10 20 30))"), "30"); // multi-form body
    assert_eq!(agree("(cond ((> 3 1) 100) (else 200))"), "100");
}

#[test]
fn let_matches_tree_walker() {
    assert_eq!(agree("(let ((a 1) (b 2)) (+ a b))"), "3");
    // Nested let; inner sees outer.
    assert_eq!(agree("(let ((a 1)) (let ((b (+ a 1))) (+ a b)))"), "3");
    // Shadowing: the inner binding wins.
    assert_eq!(agree("(let ((x 5)) (let ((x 9)) x))"), "9");
    // A nested let inside a binding value must not clobber sibling slots.
    assert_eq!(
        agree("(let ((a 1) (b 2)) (let ((c (let ((q 9)) q))) (+ a b c)))"),
        "12"
    );
    // let scopes mixed with cond.
    assert_eq!(
        agree("(let ((x 10)) (cond ((> x 5) (let ((y 2)) (* x y))) (else 0)))"),
        "20"
    );
}

#[test]
fn cond_validates_clauses_lazily_like_tree_walker() {
    // The tree-walker only inspects a `cond` clause it actually reaches, so a
    // malformed clause that an earlier clause skips past must NOT error — the VM
    // defers it to a runtime `Raise` reached only on the same control path.
    assert_eq!(agree("(cond (#t 1) 999)"), "1"); // 999 unreached
    assert_eq!(agree("(cond (#t 1) ())"), "1"); // empty clause unreached
    assert_eq!(agree("(or 7 (cond (#t 1) bad))"), "7"); // whole cond short-circuited
    // A REACHED malformed clause errors identically (same display text).
    assert!(vm::run_str("(cond (#f 1) 999)").is_err());
    assert_eq!(
        vm::run_str("(cond (#f 1) 999)").unwrap_err().to_string(),
        Interpreter::new()
            .run_source("(cond (#f 1) 999)")
            .unwrap_err()
            .to_string()
    );
    assert!(vm::run_str("(cond 999)").is_err());
    assert!(vm::run_str("(cond (#f 1) ())").is_err());
}

#[test]
fn parallel_let_binds_in_outer_scope() {
    // `b`'s initializer sees the OUTER `a`, not this let's `a` — so it is unbound
    // here, exactly like the tree-walker (parallel, not sequential, binding).
    assert!(vm::run_str("(let ((a 1) (b a)) b)").is_err());
}

#[test]
fn let_locals_with_tail_recursion() {
    // A self-tail-recursive loop whose body opens a `let` each iteration: the VM
    // must reset the let-locals on every tail call and keep constant space.
    let prog = "(def f (lambda (n acc)
                  (if (= n 0) acc
                      (let ((m (- n 1)) (a (+ acc n))) (f m a)))))
                (f 1000000 0)";
    assert_eq!(agree(prog), "500000500000");
}

#[test]
fn errors_are_typed_not_panics() {
    assert!(vm::run_str("(undefined-symbol)").is_err());
    assert!(vm::run_str("(1 2 3)").is_err()); // not callable
    assert!(vm::run_str("(+ 1 (quote x))").is_err()); // type error
}

#[test]
fn prelude_hofs_run_on_the_vm() {
    // The prelude (fold/map/filter) is compiled into the VM globals, so these
    // higher-order programs that used to fail with `unbound symbol: fold` now run
    // on the bytecode VM and match the tree-walker.
    assert_eq!(agree("(fold + 0 (map (lambda (x) (* x x)) (list 1 2 3 4 5)))"), "55");
    assert_eq!(agree("(filter (lambda (x) (> x 2)) (list 1 2 3 4))"), "(3 4)");
    // Empty-list edge: map over `()` is `()`.
    assert_eq!(agree("(map (lambda (x) (* x 2)) (list))"), "()");
}

#[test]
fn prelude_string_helpers_run_on_the_vm() {
    // The string utilities from the prelude are also available under the VM.
    // (`to_string()` renders strings with their surrounding quotes.)
    assert_eq!(agree("(string-trim \"  hi  \")"), "\"hi\"");
    assert_eq!(agree("(string-split \"a,b,c\" \",\")"), "(\"a\" \"b\" \"c\")");
    assert_eq!(agree("(string-join (list \"a\" \"b\") \"-\")"), "\"a-b\"");
}

#[test]
fn prelude_map_fold_is_tail_recursive_on_the_vm() {
    // A deep map+fold must not overflow on the VM: the prelude's accumulator
    // helpers thread the function explicitly and recurse in tail position, so a
    // 100k-element list runs in constant frame-stack. `range` here is a local
    // tail-recursive builder; the whole pipeline matches the tree-walker.
    let prog = "(def range (lambda (n acc) (if (= n 0) acc (range (- n 1) (cons n acc)))))
                (fold + 0 (map (lambda (x) x) (range 100000 '())))";
    assert_eq!(agree(prog), "5000050000");
}

// --- transducers / fusion run identically on the VM ------------------------

const RL: &str = "(def range-list (lambda (n acc) (if (= n 0) acc (range-list (- n 1) (cons n acc)))))";

#[test]
fn transducers_match_tree_walker_on_the_vm() {
    // The whole transducer facility is capture-free risp, so it compiles on the
    // VM and matches the tree-walker — map, filter, composition, and the
    // allocation-free range source.
    assert_eq!(
        agree(&format!("{RL} (transduce (map-x (lambda (x) (* x x))) + 0 (range-list 50 '()))")),
        agree(&format!("{RL} (fold + 0 (map (lambda (x) (* x x)) (range-list 50 '())))"))
    );
    assert_eq!(
        agree(&format!("{RL} (transduce (filter-x (lambda (x) (> x 25))) + 0 (range-list 50 '()))")),
        agree(&format!("{RL} (fold + 0 (filter (lambda (x) (> x 25)) (range-list 50 '())))"))
    );
    // composition order (filter then map) on the VM
    assert_eq!(
        agree(&format!("{RL} (transduce (comp (filter-x (lambda (x) (> x 5))) (map-x (lambda (x) (* x x)))) + 0 (range-list 20 '()))")),
        agree(&format!("{RL} (fold + 0 (map (lambda (x) (* x x)) (filter (lambda (x) (> x 5)) (range-list 20 '()))))"))
    );
    // allocation-free range source on the VM
    assert_eq!(agree("(reduce-range + 0 1 1001)"), "500500");
    assert_eq!(agree("(transduce-range (map-x (lambda (x) (* x x))) + 0 1 101)"), "338350");
}

#[test]
fn sum_of_fusion_macro_runs_on_the_vm() {
    // `sum-of` is a defmacro, so this also exercises the new VM-path
    // macroexpansion (the bytecode compiler never sees the `defmacro`). The fused
    // loop runs as ordinary bytecode here and equals the eager pipeline.
    assert_eq!(
        agree("(sum-of (map (x) (* x x)) (range 1 1001))"),
        "333833500"
    );
    assert_eq!(
        agree(&format!("{RL} (sum-of (filter (x) (> x 100)) (range 1 1001))")),
        agree(&format!("{RL} (fold + 0 (filter (lambda (x) (> x 100)) (range-list 1000 '())))"))
    );
    // empty range
    assert_eq!(agree("(sum-of (map (x) (* x x)) (range 5 5))"), "0");
}

#[test]
fn user_macros_expand_on_the_vm() {
    // The VM/JIT path now macroexpands user `defmacro`s before compiling, so a
    // macro-defined control structure runs on the VM and matches the tree-walker.
    let prog = "(defmacro unless (test body) `(if ,test 0 ,body))
                (unless (> 1 2) 99)";
    assert_eq!(agree(prog), "99");
    // A macro that expands to a tail-recursive loop (the macros benchmark's
    // `while`), driving a global counter.
    let while_prog = "(defmacro while (test body)
                        (let ((loop (gensym)))
                          `(begin (def ,loop (lambda () (if ,test (begin ,body (,loop)) 0))) (,loop))))
                      (def i 0) (def total 0)
                      (while (< i 1000) (begin (set! total (+ total i)) (set! i (+ i 1))))
                      total";
    assert_eq!(agree(while_prog), "499500");
    // Quoted data containing a macro name must NOT be expanded.
    assert_eq!(agree("(defmacro m (x) `(+ ,x 1)) (quote (m 5))"), "(m 5)");
}
