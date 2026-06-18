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
