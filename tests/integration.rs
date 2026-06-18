//! End-to-end black-box tests driving the public [`Interpreter`] API.
//!
//! A fresh [`Interpreter`] is created per case for isolation, except where a
//! test deliberately verifies persistence across calls on one instance.

use risp::{Interpreter, RispError};

/// Evaluate a single form and render the result via `Display`.
fn ev(src: &str) -> String {
    let interp = Interpreter::new();
    match interp.eval_str(src) {
        Ok(v) => v.to_string(),
        Err(e) => panic!("expected success for {src:?}, got error: {e}"),
    }
}

/// Evaluate a single form and return the resulting error.
fn er(src: &str) -> RispError {
    let interp = Interpreter::new();
    match interp.eval_str(src) {
        Ok(v) => panic!("expected error for {src:?}, got value: {v}"),
        Err(e) => e,
    }
}

/// Run a whole multi-form program and render the last value.
fn run(src: &str) -> String {
    let interp = Interpreter::new();
    match interp.run_source(src) {
        Ok(v) => v.to_string(),
        Err(e) => panic!("expected success for program, got error: {e}"),
    }
}

// --- quote -----------------------------------------------------------------

#[test]
fn quote_returns_literal() {
    assert_eq!(ev("(quote (1 2 3))"), "(1 2 3)");
    assert_eq!(ev("'(a b)"), "(a b)");
    assert_eq!(ev("'x"), "x");
}

// --- if / cond -------------------------------------------------------------

#[test]
fn if_branches() {
    assert_eq!(ev("(if #t 1 2)"), "1");
    assert_eq!(ev("(if nil 1 2)"), "2");
    assert_eq!(ev("(if #f 1)"), "()");
}

#[test]
fn cond_selection_and_else() {
    assert_eq!(ev("(cond (#f 1) (#t 2) (else 3))"), "2");
    assert_eq!(ev("(cond (#f 1) (else 3))"), "3");
    assert_eq!(ev("(cond (#f 1))"), "()");
}

#[test]
fn if_only_evaluates_chosen_branch() {
    let interp = Interpreter::new();
    interp.eval_str("(def n 0)").unwrap();
    interp.eval_str("(if #t 1 (set! n 99))").unwrap();
    assert_eq!(interp.eval_str("n").unwrap().to_string(), "0");
}

// --- def / set! ------------------------------------------------------------

#[test]
fn def_and_set() {
    let interp = Interpreter::new();
    assert_eq!(interp.eval_str("(def x 10)").unwrap().to_string(), "10");
    assert_eq!(interp.eval_str("x").unwrap().to_string(), "10");
    assert_eq!(interp.eval_str("(set! x 20)").unwrap().to_string(), "20");
    assert_eq!(interp.eval_str("x").unwrap().to_string(), "20");
}

#[test]
fn set_unbound_errors() {
    assert!(matches!(er("(set! y 1)"), RispError::UnboundSymbol(_)));
}

// --- lambda & lexical closure ---------------------------------------------

#[test]
fn lambda_application() {
    assert_eq!(ev("((lambda (x) (* x x)) 5)"), "25");
    assert_eq!(ev("((fn (x) (* x x)) 5)"), "25");
}

#[test]
fn make_adder_captures_at_definition() {
    let interp = Interpreter::new();
    interp
        .eval_str("(def make-adder (lambda (n) (lambda (x) (+ x n))))")
        .unwrap();
    interp.eval_str("(def add5 (make-adder 5))").unwrap();
    assert_eq!(interp.eval_str("(add5 3)").unwrap().to_string(), "8");
}

#[test]
fn counter_closure_with_set() {
    let interp = Interpreter::new();
    interp
        .eval_str("(def make-counter (lambda () (let ((c 0)) (lambda () (set! c (+ c 1)) c))))")
        .unwrap();
    interp.eval_str("(def c1 (make-counter))").unwrap();
    interp.eval_str("(def c2 (make-counter))").unwrap();
    assert_eq!(interp.eval_str("(c1)").unwrap().to_string(), "1");
    assert_eq!(interp.eval_str("(c1)").unwrap().to_string(), "2");
    // c2 is independent.
    assert_eq!(interp.eval_str("(c2)").unwrap().to_string(), "1");
    assert_eq!(interp.eval_str("(c1)").unwrap().to_string(), "3");
}

// --- variadic rest ---------------------------------------------------------

#[test]
fn variadic_rest() {
    assert_eq!(ev("((lambda (a . rest) rest) 1 2 3)"), "(2 3)");
    assert_eq!(ev("((lambda (a . rest) rest) 1)"), "()");
}

// --- let -------------------------------------------------------------------

#[test]
fn let_parallel_binding() {
    assert_eq!(ev("(let ((a 1) (b 2)) (+ a b))"), "3");
}

#[test]
fn let_bindings_evaluate_in_outer_env() {
    // The inner `a` binding evaluates in the OUTER env, so `b` here refers to
    // the outer `b`, not the sibling.
    let interp = Interpreter::new();
    interp.eval_str("(def b 100)").unwrap();
    assert_eq!(
        interp
            .eval_str("(let ((a b) (b 2)) a)")
            .unwrap()
            .to_string(),
        "100"
    );
}

#[test]
fn nested_lets_are_sequential() {
    assert_eq!(ev("(let ((a 1)) (let ((b (+ a 1))) (+ a b)))"), "3");
}

// --- and / or short-circuit ------------------------------------------------

#[test]
fn and_or_results() {
    assert_eq!(ev("(and 1 2 3)"), "3");
    assert_eq!(ev("(and 1 #f (error \"x\"))"), "#f");
    assert_eq!(ev("(or #f nil 7)"), "7");
    assert_eq!(ev("(or #f nil)"), "()");
}

#[test]
fn and_or_do_not_evaluate_past_decision() {
    let interp = Interpreter::new();
    interp.eval_str("(def hit 0)").unwrap();
    interp.eval_str("(and #f (set! hit 1))").unwrap();
    assert_eq!(interp.eval_str("hit").unwrap().to_string(), "0");
    interp.eval_str("(or 1 (set! hit 1))").unwrap();
    assert_eq!(interp.eval_str("hit").unwrap().to_string(), "0");
}

// --- tail calls ------------------------------------------------------------

#[test]
fn deep_tail_recursion_does_not_overflow() {
    let interp = Interpreter::new();
    interp
        .eval_str("(def count (lambda (n acc) (if (= n 0) acc (count (- n 1) (+ acc 1)))))")
        .unwrap();
    assert_eq!(
        interp.eval_str("(count 100000 0)").unwrap().to_string(),
        "100000"
    );
}

#[test]
fn deep_begin_tail_chain_stays_flat() {
    let interp = Interpreter::new();
    interp
        .eval_str("(def loop (lambda (n) (if (= n 0) 'done (begin (loop (- n 1))))))")
        .unwrap();
    assert_eq!(interp.eval_str("(loop 50000)").unwrap().to_string(), "done");
}

// --- deep NON-tail evaluation uses the heap frame-stack, not the Rust stack --

#[test]
fn deep_non_tail_recursion_does_not_overflow() {
    // Non-tail recursion grows the explicit (heap) frame-stack rather than the
    // Rust call stack, so a depth that previously aborted the process completes.
    let interp = Interpreter::new();
    interp
        .eval_str("(def nsum (lambda (n) (if (= n 0) 0 (+ n (nsum (- n 1))))))")
        .unwrap();
    assert_eq!(
        interp.eval_str("(nsum 200000)").unwrap().to_string(),
        "20000100000"
    );
}

#[test]
fn deeply_nested_expression_does_not_overflow() {
    // A deeply nested non-tail expression (+ 1 (+ 1 (+ 1 ... 0))) evaluates
    // without recursing the Rust stack.
    let interp = Interpreter::new();
    let depth = 100_000;
    let src = format!("{}0{}", "(+ 1 ".repeat(depth), ")".repeat(depth));
    assert_eq!(
        interp.eval_str(&src).unwrap().to_string(),
        depth.to_string()
    );
}

#[test]
fn recursion_through_higher_order_builtin_does_not_overflow() {
    // map/filter/fold are prelude functions (not native re-entrant builtins), so
    // recursion routed THROUGH them runs on the machine's heap frame-stack, not
    // the Rust call stack. These patterns previously aborted (SIGABRT ~3-4k deep).
    let interp = Interpreter::new();
    interp
        .eval_str(
            "(def rec (lambda (n) (if (= n 0) 0 (fold (lambda (a x) (+ a (rec (- n 1)))) 0 '(1)))))",
        )
        .unwrap();
    assert_eq!(interp.eval_str("(rec 30000)").unwrap().to_string(), "0");
    // The idiomatic case: a tree-sum recursing through fold over deep runtime data.
    interp
        .eval_str("(def build (lambda (n) (if (= n 0) 1 (list (build (- n 1))))))")
        .unwrap();
    interp
        .eval_str(
            "(def deepsum (lambda (node) (if (pair? node) (fold (lambda (a x) (+ a (deepsum x))) 0 node) node)))",
        )
        .unwrap();
    assert_eq!(
        interp
            .eval_str("(deepsum (build 30000))")
            .unwrap()
            .to_string(),
        "1"
    );
}

// --- list library ----------------------------------------------------------

#[test]
fn list_operations() {
    assert_eq!(ev("(list 1 2 3)"), "(1 2 3)");
    assert_eq!(ev("(length '(1 2 3))"), "3");
    assert_eq!(ev("(length '())"), "0");
    assert_eq!(ev("(append '(1 2) '(3) '(4 5))"), "(1 2 3 4 5)");
    assert_eq!(ev("(append)"), "()");
    assert_eq!(ev("(reverse '(1 2 3))"), "(3 2 1)");
    assert_eq!(ev("(null? '())"), "#t");
    assert_eq!(ev("(null? '(1))"), "#f");
    assert_eq!(ev("(pair? '(1))"), "#t");
    assert_eq!(ev("(pair? '())"), "#f");
    assert_eq!(ev("(list? '())"), "#t");
    assert_eq!(ev("(list? '(1 2))"), "#t");
    assert_eq!(ev("(list? 5)"), "#f");
}

#[test]
fn structural_vs_shallow_equality() {
    assert_eq!(ev("(equal? '(1 (2 3)) '(1 (2 3)))"), "#t");
    assert_eq!(ev("(eq? '(1) '(1))"), "#f");
    assert_eq!(ev("(eq? 1 1)"), "#t");
}

// --- higher-order builtins -------------------------------------------------

#[test]
fn higher_order_builtins() {
    assert_eq!(ev("(map (lambda (x) (* x x)) '(1 2 3))"), "(1 4 9)");
    assert_eq!(ev("(filter (lambda (x) (> x 1)) '(1 2 3))"), "(2 3)");
    assert_eq!(ev("(fold + 0 '(1 2 3 4))"), "10");
    assert_eq!(ev("(map not '(#t nil))"), "(#f #t)");
}

// --- errors never panic ----------------------------------------------------

#[test]
fn errors_are_typed_not_panics() {
    assert!(matches!(er("(foo)"), RispError::UnboundSymbol(_)));
    assert!(matches!(er("(1 2 3)"), RispError::NotCallable(_)));
    assert!(matches!(er("(+ 1 \"x\")"), RispError::TypeError { .. }));
    assert!(matches!(er("(car 5)"), RispError::TypeError { .. }));
    assert!(matches!(er("(/ 1 0)"), RispError::DivisionByZero));
    assert!(matches!(er("(error \"boom\")"), RispError::Custom(_)));
}

// --- multi-form execution --------------------------------------------------

#[test]
fn recursive_fib_via_run_source() {
    let program = "
        (def fib (lambda (n)
          (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2))))))
        (fib 10)
    ";
    assert_eq!(run(program), "55");
}

#[test]
fn fail_fast_on_second_form() {
    let interp = Interpreter::new();
    let result = interp.run_source("(def x 1) (undefined-thing) (def y 2)");
    assert!(matches!(result, Err(RispError::UnboundSymbol(_))));
    // y was never defined because evaluation stopped.
    assert!(matches!(
        interp.eval_str("y"),
        Err(RispError::UnboundSymbol(_))
    ));
}

// --- REPL semantics --------------------------------------------------------

#[test]
fn parse_one_eof_then_complete() {
    use risp::parser::parse_one;
    assert!(matches!(parse_one("(+ 1"), Err(RispError::UnexpectedEof)));
    assert!(parse_one("(+ 1 2)").is_ok());
}

#[test]
fn global_env_survives_error() {
    let interp = Interpreter::new();
    interp.eval_str("(def keep 42)").unwrap();
    // An error form does not disturb the env.
    assert!(interp.eval_str("(bogus)").is_err());
    assert_eq!(interp.eval_str("keep").unwrap().to_string(), "42");
}

// --- eq? / equal? semantics (pinning the value/identity contract) ----------

#[test]
fn eq_on_numbers_and_atoms() {
    // Numbers compare by value, including across Int/Float when exact.
    assert_eq!(ev("(eq? 1 1)"), "#t");
    assert_eq!(ev("(eq? 1 1.0)"), "#t");
    assert_eq!(ev("(eq? 1.0 1.0)"), "#t");
    // Strings and symbols compare by value.
    assert_eq!(ev("(eq? \"a\" \"a\")"), "#t");
    assert_eq!(ev("(eq? 'x 'x)"), "#t");
    // Distinct freshly-built lists are NOT eq? (identity, not structure).
    assert_eq!(ev("(eq? '(1) '(1))"), "#f");
}

#[test]
fn cross_type_equality_respects_i64_precision() {
    // A large integer the f64 cannot represent must NOT equal the float.
    assert_eq!(ev("(eq? 9007199254740993 9007199254740992.0)"), "#f");
    assert_eq!(ev("(equal? 9007199254740993 9007199254740992.0)"), "#f");
}

// --- comparison precision --------------------------------------------------

#[test]
fn large_int_comparison_is_exact() {
    assert_eq!(ev("(= 9007199254740993 9007199254740992)"), "#f");
    assert_eq!(ev("(< 9007199254740992 9007199254740993)"), "#t");
}

// --- arithmetic overflow contract ------------------------------------------

#[test]
fn integer_overflow_is_an_error_not_a_wrap() {
    // Exact integers: overflow surfaces as a typed error rather than wrapping.
    assert!(matches!(
        er("(+ 9223372036854775807 1)"),
        RispError::Custom(_)
    ));
    assert!(matches!(
        er("(* 9223372036854775807 2)"),
        RispError::Custom(_)
    ));
}

#[test]
fn division_min_by_neg_one_does_not_panic() {
    // i64::MIN / -1 overflows i64; we promote to Float rather than aborting.
    assert!(matches!(
        er("(+ 9223372036854775807 1)"),
        RispError::Custom(_)
    ));
    // The division path returns a (float) value without panicking.
    assert!(ev("(/ -9223372036854775808 -1)").contains('.'));
}

// --- closure arity errors --------------------------------------------------

#[test]
fn closure_arity_errors() {
    assert!(matches!(
        er("((lambda (x y) x) 1)"),
        RispError::Arity { .. }
    ));
    assert!(matches!(
        er("((lambda (x) x) 1 2)"),
        RispError::Arity { .. }
    ));
    // Variadic minimum arity.
    assert!(matches!(
        er("((lambda (a . r) a))"),
        RispError::Arity { .. }
    ));
    // Variadic success with fixed + rest.
    assert_eq!(ev("((lambda (a b . r) r) 1 2 3 4)"), "(3 4)");
}

#[test]
fn named_closure_arity_error_uses_name() {
    let interp = Interpreter::new();
    interp.eval_str("(def sq (lambda (x) (* x x)))").unwrap();
    match interp.eval_str("(sq 1 2 3)") {
        Err(RispError::Arity { name, .. }) => assert_eq!(name, "sq"),
        other => panic!("expected named arity error, got {other:?}"),
    }
}

// --- cond test-only clause -------------------------------------------------

#[test]
fn cond_test_only_clause_returns_test_value() {
    assert_eq!(ev("(cond (42))"), "42");
    assert_eq!(ev("(cond (#f 1) (7))"), "7");
    // An else with no body still yields ().
    assert_eq!(ev("(cond (#f 1) (else))"), "()");
}

// --- predicates ------------------------------------------------------------

#[test]
fn type_predicates() {
    assert_eq!(ev("(string? \"a\")"), "#t");
    assert_eq!(ev("(string? 1)"), "#f");
    assert_eq!(ev("(integer? 1)"), "#t");
    assert_eq!(ev("(integer? 1.0)"), "#f");
    assert_eq!(ev("(float? 1.0)"), "#t");
    assert_eq!(ev("(float? 1)"), "#f");
    assert_eq!(ev("(number? 1)"), "#t");
    assert_eq!(ev("(symbol? 'x)"), "#t");
    assert_eq!(ev("(bool? #t)"), "#t");
    assert_eq!(ev("(procedure? car)"), "#t");
    assert_eq!(ev("(procedure? (lambda (x) x))"), "#t");
    assert_eq!(ev("(procedure? 1)"), "#f");
}

#[test]
fn cons_builds_proper_and_dotted_pairs() {
    // cons onto a list stays a proper list...
    assert_eq!(ev("(cons 1 '(2 3))"), "(1 2 3)");
    // ...and cons onto a non-list is a dotted (improper) pair.
    assert_eq!(ev("(cons 1 2)"), "(1 . 2)");
    assert_eq!(ev("(car (cons 1 2))"), "1");
    assert_eq!(ev("(cdr (cons 1 2))"), "2");
    // append's last argument becomes the tail verbatim (Scheme semantics).
    assert_eq!(ev("(append '(1 2) 3)"), "(1 2 . 3)");
    // A non-last append argument that is not a proper list is still an error.
    assert!(matches!(er("(append 2 '(1))"), RispError::TypeError { .. }));
}

#[test]
fn dotted_pair_predicates() {
    assert_eq!(ev("(pair? (cons 1 2))"), "#t");
    assert_eq!(ev("(list? (cons 1 2))"), "#f");
    assert_eq!(ev("(list? '(1 2))"), "#t");
}

#[test]
fn unary_division() {
    assert_eq!(ev("(/ 2)"), "0.5");
    assert!(matches!(er("(/ 0)"), RispError::DivisionByZero));
}

// --- malformed special forms -----------------------------------------------

#[test]
fn malformed_special_forms_are_bad_form() {
    assert!(matches!(
        er("(lambda (x))"),
        RispError::BadSpecialForm { .. }
    ));
    assert!(matches!(
        er("(lambda (1) 1)"),
        RispError::BadSpecialForm { .. }
    ));
    // A dotted parameter list with more than one tail form is now caught by the
    // reader (cons cells make `(a . b c)` a genuinely malformed dotted list).
    assert!(matches!(
        er("(lambda (a . b c) 1)"),
        RispError::BadDottedList
    ));
    assert!(matches!(
        er("(let ((a)) a)"),
        RispError::BadSpecialForm { .. }
    ));
    assert!(matches!(
        er("(let ((1 2)) 1)"),
        RispError::BadSpecialForm { .. }
    ));
    assert!(matches!(er("(cond 5)"), RispError::BadSpecialForm { .. }));
    assert!(matches!(er("(cond ())"), RispError::BadSpecialForm { .. }));
    assert!(matches!(
        er("(quote 1 2)"),
        RispError::BadSpecialForm { .. }
    ));
    assert!(matches!(er("(def 1 2)"), RispError::BadSpecialForm { .. }));
}

// --- REPL prefix parsing (multi-form + blank/comment lines) ----------------

#[test]
fn parse_prefix_evaluates_all_complete_forms() {
    use risp::parser::{Prefix, parse_prefix};
    match parse_prefix("(+ 1 2) (+ 3 4)").unwrap() {
        Prefix::Complete(forms) => assert_eq!(forms.len(), 2),
        other => panic!("expected two complete forms, got {other:?}"),
    }
}

#[test]
fn parse_prefix_blank_and_comment_are_empty() {
    use risp::parser::{Prefix, parse_prefix};
    assert!(matches!(parse_prefix("").unwrap(), Prefix::Empty));
    assert!(matches!(parse_prefix("   ").unwrap(), Prefix::Empty));
    assert!(matches!(
        parse_prefix("; just a comment").unwrap(),
        Prefix::Empty
    ));
}

#[test]
fn parse_prefix_incomplete_keeps_buffering() {
    use risp::parser::{Prefix, parse_prefix};
    assert!(matches!(
        parse_prefix("(+ 1 2").unwrap(),
        Prefix::Incomplete(_)
    ));
}

// --- macros: defmacro / quasiquote / macroexpand ---------------------------

#[test]
fn defmacro_unless_controls_evaluation() {
    let interp = Interpreter::new();
    interp
        .eval_str("(defmacro unless (test body) `(if ,test () ,body))")
        .unwrap();
    assert_eq!(
        interp.eval_str("(unless #f 'ran)").unwrap().to_string(),
        "ran"
    );
    assert_eq!(
        interp.eval_str("(unless #t 'ran)").unwrap().to_string(),
        "()"
    );
    // The argument is NOT evaluated when the branch is not taken.
    interp.eval_str("(def hit 0)").unwrap();
    interp.eval_str("(unless #t (set! hit 1))").unwrap();
    assert_eq!(interp.eval_str("hit").unwrap().to_string(), "0");
}

#[test]
fn macroexpand_shows_generated_code() {
    let interp = Interpreter::new();
    interp
        .eval_str("(defmacro unless (test body) `(if ,test () ,body))")
        .unwrap();
    assert_eq!(
        interp
            .eval_str("(macroexpand '(unless cold (coat)))")
            .unwrap()
            .to_string(),
        "(if cold () (coat))"
    );
}

#[test]
fn variadic_macro_with_splicing() {
    let interp = Interpreter::new();
    interp
        .eval_str("(defmacro when (test . body) `(if ,test (begin ,@body) ()))")
        .unwrap();
    assert_eq!(
        interp
            .eval_str("(macroexpand '(when r (go) (stop)))")
            .unwrap()
            .to_string(),
        "(if r (begin (go) (stop)) ())"
    );
    interp.eval_str("(def n 0)").unwrap();
    interp.eval_str("(when #t (set! n 1) (set! n 2))").unwrap();
    assert_eq!(interp.eval_str("n").unwrap().to_string(), "2");
}

#[test]
fn quasiquote_unquote_and_splice() {
    // Plain unquote and element-position splicing.
    assert_eq!(ev("(let ((x 2)) `(1 ,x 3))"), "(1 2 3)");
    assert_eq!(ev("`(1 ,@(list 2 3) 4)"), "(1 2 3 4)");
    // A template with no unquotes is a literal.
    assert_eq!(ev("`(a b c)"), "(a b c)");
    // Dotted-tail unquote is allowed; dotted-tail SPLICE is an error.
    assert_eq!(ev("(let ((x 9)) `(1 . ,x))"), "(1 . 9)");
    assert!(matches!(
        er("`(1 2 . ,@(list 3 4))"),
        RispError::BadSpecialForm { .. }
    ));
}

#[test]
fn macro_expanding_to_macro() {
    let interp = Interpreter::new();
    interp
        .eval_str("(defmacro unless (t b) `(if ,t () ,b))")
        .unwrap();
    interp
        .eval_str("(defmacro unless2 (t b) `(unless ,t ,b))")
        .unwrap();
    assert_eq!(interp.eval_str("(unless2 #f 'x)").unwrap().to_string(), "x");
}

// --- gensym / macro hygiene ------------------------------------------------

#[test]
fn gensym_is_fresh_and_uncollidable() {
    let interp = Interpreter::new();
    assert_eq!(
        interp.eval_str("(symbol? (gensym))").unwrap().to_string(),
        "#t"
    );
    // Distinct from every other gensym, with or without a prefix.
    assert_eq!(
        interp
            .eval_str("(eq? (gensym) (gensym))")
            .unwrap()
            .to_string(),
        "#f"
    );
    assert_eq!(
        interp
            .eval_str("(eq? (gensym \"t\") (gensym \"t\"))")
            .unwrap()
            .to_string(),
        "#f"
    );
    // A bad prefix type is a typed error, not a panic.
    assert!(matches!(
        interp.eval_str("(gensym 5)"),
        Err(RispError::TypeError { .. })
    ));
}

#[test]
fn gensym_makes_macros_capture_safe() {
    // The hygienic swap! uses a gensym temp, so it works even when the caller's
    // variable shares the name a naive macro would have introduced.
    let interp = Interpreter::new();
    interp
        .eval_str(
            "(defmacro swap! (a b) (let ((g (gensym))) `(let ((,g ,a)) (set! ,a ,b) (set! ,b ,g))))",
        )
        .unwrap();
    interp.eval_str("(def x 1)").unwrap();
    interp.eval_str("(def tmp 2)").unwrap();
    interp.eval_str("(swap! x tmp)").unwrap();
    assert_eq!(interp.eval_str("x").unwrap().to_string(), "2");
    assert_eq!(interp.eval_str("tmp").unwrap().to_string(), "1");

    // Contrast: a naive macro that hard-codes `tmp` IS captured and misbehaves.
    let bad = Interpreter::new();
    bad.eval_str("(defmacro swapbad! (a b) `(let ((tmp ,a)) (set! ,a ,b) (set! ,b tmp)))")
        .unwrap();
    bad.eval_str("(def x 1)").unwrap();
    bad.eval_str("(def tmp 2)").unwrap();
    bad.eval_str("(swapbad! x tmp)").unwrap();
    // Capture breaks the swap: x is left unchanged at 1.
    assert_eq!(bad.eval_str("x").unwrap().to_string(), "1");
}

// --- equal? on shared DAGs stays linear ------------------------------------

#[test]
fn equal_on_independent_shared_dags_is_not_exponential() {
    // Two INDEPENDENTLY built isomorphic DAGs: every node feeds both slots, so a
    // depth-60 tower has 2^60 root-to-leaf paths. Only the visited-set in equal?
    // keeps this from exploding — without it, this test would never finish.
    let interp = Interpreter::new();
    interp
        .eval_str("(def tower (lambda (n acc) (if (= n 0) acc (tower (- n 1) (cons acc acc)))))")
        .unwrap();
    interp.eval_str("(def a (tower 60 '()))").unwrap();
    interp.eval_str("(def b (tower 60 '()))").unwrap();
    assert_eq!(interp.eval_str("(equal? a b)").unwrap().to_string(), "#t");
    // A difference buried under all that sharing is still detected.
    interp.eval_str("(def c (tower 60 'x))").unwrap();
    assert_eq!(interp.eval_str("(equal? a c)").unwrap().to_string(), "#f");
}

// --- iterative teardown: deep closure/scope chains drop without overflow ----

#[test]
fn deep_closure_chain_drops_without_overflow() {
    // A deep chain of frame-capturing closures must be reclaimed iteratively.
    // Before the unified teardown, dropping this chain recursed through the
    // captured environment frames and aborted the process (SIGABRT) — an
    // uncatchable failure reachable from pure risp.
    let interp = Interpreter::new();
    interp
        .eval_str(
            "(def wrap (lambda (inner n) (if (= n 0) inner (wrap (lambda () (inner)) (- n 1)))))",
        )
        .unwrap();
    interp
        .eval_str("(def chain (wrap (lambda () 1) 200000))")
        .unwrap();
    // Replacing the binding drops the whole chain; must not overflow/abort.
    assert_eq!(
        interp.eval_str("(set! chain '())").unwrap().to_string(),
        "()"
    );
}

// --- set! reaches across frames at the language level ----------------------

#[test]
fn set_returns_value_and_mutates_across_frames() {
    let interp = Interpreter::new();
    assert_eq!(
        interp
            .run_source("(def x 1) (set! x 5)")
            .unwrap()
            .to_string(),
        "5"
    );
    // A nested closure mutates the top-level binding observably.
    let interp = Interpreter::new();
    interp.eval_str("(def total 0)").unwrap();
    interp
        .eval_str("(def bump (lambda () (set! total (+ total 1))))")
        .unwrap();
    interp.eval_str("(bump)").unwrap();
    interp.eval_str("(bump)").unwrap();
    assert_eq!(interp.eval_str("total").unwrap().to_string(), "2");
}
