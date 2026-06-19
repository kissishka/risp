//! End-to-end black-box tests driving the public [`Interpreter`] API.
//!
//! A fresh [`Interpreter`] is created per case for isolation, except where a
//! test deliberately verifies persistence across calls on one instance.

use risp::{Interpreter, RispError};

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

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

// --- bytes / string builtins (no network) ----------------------------------

#[test]
fn bytes_and_string_builtins() {
    // String-returning forms are compared via `display` semantics (no quotes),
    // numbers/bools/Nil via their normal `Display`.
    let d = |src: &str| {
        let interp = Interpreter::new();
        interp.eval_str(src).unwrap().display_str()
    };
    // bytes construction, length, ref, ->string round-trip.
    assert_eq!(ev("(bytes-length (bytes 104 105))"), "2");
    assert_eq!(ev("(bytes-ref (bytes 104 105) 0)"), "104");
    assert_eq!(d("(bytes->string (bytes 104 105))"), "hi");
    assert_eq!(ev("(bytes? (bytes 1 2))"), "#t");
    assert_eq!(ev("(bytes? \"hi\")"), "#f");
    // string->bytes round-trips through bytes->string.
    assert_eq!(d("(bytes->string (string->bytes \"hello\"))"), "hello");
    // subbytes is half-open on byte indices.
    assert_eq!(d("(bytes->string (subbytes (string->bytes \"abcde\") 1 3))"), "bc");
    // bytes-index finds the \r\n\r\n separator at index 2.
    assert_eq!(ev("(bytes-index (string->bytes \"ab\r\n\r\ncd\") \"\r\n\r\n\")"), "2");
    // bytes-index returns -1 when absent.
    assert_eq!(ev("(bytes-index (string->bytes \"abc\") \"z\")"), "-1");
    // bytes-concat joins a proper list of Bytes in order.
    assert_eq!(
        d("(bytes->string (bytes-concat (list (string->bytes \"foo\") (string->bytes \"bar\"))))"),
        "foobar"
    );
    // string ops: length (char count), substring (char indices), index.
    assert_eq!(ev("(string-length \"hello\")"), "5");
    assert_eq!(d("(substring \"hello\" 1 4)"), "ell");
    assert_eq!(ev("(string-index \"hello world\" \"world\")"), "6");
    assert_eq!(ev("(string-index \"hello\" \"z\")"), "-1");
    assert_eq!(d("(string-append \"a\" \"b\" \"c\")"), "abc");
    assert_eq!(d("(string-append)"), "");
    assert_eq!(d("(string-downcase \"HeLLo\")"), "hello");
    // string->number: Int, Float, or Nil.
    assert_eq!(ev("(string->number \"200\")"), "200");
    assert_eq!(ev("(string->number \"3.5\")"), "3.5");
    assert_eq!(ev("(string->number \"x\")"), "()");
    assert_eq!(d("(number->string 42)"), "42");
    assert_eq!(d("(number->string 3.5)"), "3.5");
    // Out-of-range / bad types are typed errors, not panics.
    assert!(matches!(er("(bytes 256)"), RispError::TypeError { .. }));
    assert!(matches!(er("(bytes-ref (bytes 1) 5)"), RispError::TypeError { .. }));
}

// --- HTTP client round-trip (hermetic) -------------------------------------

/// Read from `stream` until the request head terminator `\r\n\r\n` is seen.
fn read_head(stream: &mut TcpStream) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 256];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

#[test]
fn http_get_round_trip() {
    // Hermetic server on an OS-assigned port; serves exactly one canned response.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        // A read timeout means a client bug can never hang CI forever.
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        read_head(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
            .unwrap();
        // Drop the stream (closing it) so a Connection: close client sees EOF.
    });

    let interp = Interpreter::new();
    let status_src = format!("(http-status (http-get \"http://127.0.0.1:{port}/\"))");
    assert_eq!(interp.eval_str(&status_src).unwrap().to_string(), "200");

    handle.join().unwrap();

    // A second hermetic server for the body assertion (the first served its one).
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        read_head(&mut stream);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello")
            .unwrap();
    });
    let body_src = format!("(http-body (http-get \"http://127.0.0.1:{port}/\"))");
    // `http-body` is a String; compare via display semantics (no surrounding quotes).
    assert_eq!(interp.eval_str(&body_src).unwrap().display_str(), "hello");
    handle.join().unwrap();
}

// --- HTTP server round-trip (hermetic) -------------------------------------

#[test]
fn http_serve_once_round_trip() {
    // Pick a free port by binding a probe and immediately dropping it.
    let probe = TcpListener::bind("127.0.0.1:0").expect("probe bind");
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let (tx, rx) = mpsc::channel::<String>();
    let client = thread::spawn(move || {
        // ponytail: retry the connect (~50x20ms). The probe-drop -> server-rebind
        // window is a race; a short retry loop covers it without a fixed sleep.
        let mut stream = None;
        for _ in 0..50 {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
        let mut stream = stream.expect("client could not connect to risp server");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .write_all(b"GET /ping HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
            .unwrap();
        // Read the full response to EOF.
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        tx.send(resp).unwrap();
    });

    // Main thread runs the risp server for exactly one request.
    let interp = Interpreter::new();
    let src = format!("(http-serve-once {port} (lambda (req) \"pong\"))");
    interp.eval_str(&src).unwrap();

    client.join().unwrap();
    let resp = rx.recv().unwrap();
    assert!(resp.contains("200"), "response should carry status 200: {resp:?}");
    assert!(resp.ends_with("pong"), "response should end with the body: {resp:?}");
}

// --- production socket primitives (hermetic) -------------------------------

/// Spawn a one-shot server that writes `payload` then closes, returning its
/// bound port. The accept/write run on a background thread.
fn spawn_payload_server(payload: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.write_all(payload);
            // Drop closes the socket so the client sees EOF.
        }
    });
    port
}

#[test]
fn tcp_read_until_and_exact() {
    // --- tcp-read-until: returns the WHOLE accumulated buffer, which CONTAINS
    // the delimiter (and may carry trailing body bytes that arrived in the same
    // read). This is the spec contract the header-scan loop relies on.
    let port = spawn_payload_server(b"HEAD\r\n\r\nBODYBYTES");
    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(def sock (tcp-connect \"127.0.0.1\" {port}))"))
        .unwrap();
    // A read timeout means a bug can never hang the test.
    interp.eval_str("(tcp-set-timeout sock 5000)").unwrap();
    interp
        .eval_str("(def head (tcp-read-until sock \"\\r\\n\\r\\n\" 65536))")
        .unwrap();
    // The returned bytes contain the delimiter...
    assert_eq!(
        interp
            .eval_str("(>= (bytes-index head \"\\r\\n\\r\\n\") 0)")
            .unwrap()
            .to_string(),
        "#t",
        "returned bytes must contain the delimiter"
    );
    // ...and the delimiter sits at byte offset 4 (right after "HEAD"), so a
    // caller can split head/body deterministically.
    assert_eq!(
        interp
            .eval_str("(bytes-index head \"\\r\\n\\r\\n\")")
            .unwrap()
            .to_string(),
        "4",
        "delimiter should follow the 4-byte head"
    );
    // The buffer is at least the head terminator length; here the whole 17-byte
    // payload arrived in one read.
    assert_eq!(
        interp.eval_str("(bytes-length head)").unwrap().to_string(),
        "17",
        "one-shot payload should be fully buffered"
    );

    // --- tcp-read-exact: read EXACTLY a prefix, then EXACTLY the rest, proving
    // count-precision (not "up to n"). Use a fresh connection.
    let port2 = spawn_payload_server(b"0123456789ABCDEF");
    interp
        .eval_str(&format!("(def s2 (tcp-connect \"127.0.0.1\" {port2}))"))
        .unwrap();
    interp.eval_str("(tcp-set-timeout s2 5000)").unwrap();
    assert_eq!(
        interp
            .eval_str("(bytes->string (tcp-read-exact s2 10))")
            .unwrap()
            .display_str(),
        "0123456789",
        "first read-exact returns exactly 10 bytes"
    );
    assert_eq!(
        interp
            .eval_str("(bytes->string (tcp-read-exact s2 6))")
            .unwrap()
            .display_str(),
        "ABCDEF",
        "second read-exact returns the remaining 6 bytes"
    );
    // A read-exact past EOF returns the ≤ n bytes that remain (here zero).
    assert_eq!(
        interp
            .eval_str("(bytes-length (tcp-read-exact s2 4))")
            .unwrap()
            .to_string(),
        "0",
        "read-exact past EOF returns what remains"
    );
}

#[test]
fn tcp_read_until_max() {
    // Server sends 100 bytes of 'x' (no delimiter) then EOF; max is 10, so the
    // read-until must error once the buffer exceeds the cap.
    let port = spawn_payload_server(b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(def sock (tcp-connect \"127.0.0.1\" {port}))"))
        .unwrap();
    interp.eval_str("(tcp-set-timeout sock 5000)").unwrap();
    // Caught via error-guard: handler returns a marker symbol on failure.
    let result = interp
        .eval_str(
            "(error-guard (lambda () (tcp-read-until sock \"\\r\\n\\r\\n\" 10) 'no-error) (lambda (m) 'errored))",
        )
        .unwrap();
    assert_eq!(result.to_string(), "errored", "read-until must exceed max");
}

#[test]
fn tcp_set_timeout() {
    // Server accepts but never sends; a 200ms read timeout must make tcp-read
    // raise an error, and do so promptly.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (_stream, _) = listener.accept().expect("accept");
        // Hold the connection open (never write) until the client gives up.
        thread::sleep(Duration::from_millis(1500));
    });

    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(def sock (tcp-connect \"127.0.0.1\" {port}))"))
        .unwrap();
    interp.eval_str("(tcp-set-timeout sock 200)").unwrap();

    let start = std::time::Instant::now();
    let result = interp
        .eval_str("(error-guard (lambda () (tcp-read sock 16) 'no-error) (lambda (m) 'errored))")
        .unwrap();
    let elapsed = start.elapsed();
    assert_eq!(result.to_string(), "errored", "read past timeout must error");
    assert!(
        elapsed < Duration::from_millis(1200),
        "timeout should fire near 200ms, took {elapsed:?}"
    );
    handle.join().unwrap();
}

#[test]
fn tcp_local_port() {
    // Binding port 0 lets the OS assign a port; tcp-local-port reports it.
    let interp = Interpreter::new();
    let port = interp
        .eval_str("(tcp-local-port (tcp-listen \"127.0.0.1\" 0))")
        .unwrap();
    let n: i64 = match port {
        risp::Value::Int(n) => n,
        other => panic!("expected an int port, got {other}"),
    };
    assert!(n > 0, "OS-assigned port should be nonzero, got {n}");
}

// ===========================================================================
// Production HTTP toolkit (Pass B): hermetic client + server tests.
//
// Every test uses a canned Rust-thread peer (no external network) and a read
// timeout so a client/server bug can never hang CI. Client tests run the risp
// client on the main thread against a Rust-thread server; server tests run the
// risp server on the main thread against a Rust-thread client (mirroring the
// existing `http_serve_once_round_trip`).
// ===========================================================================

/// Bind a one-shot server that, on the single accepted connection, reads the
/// request head (to `\r\n\r\n`) and then writes `response`, then closes. Returns
/// the bound port. The listener stays bound until the accept completes, so the
/// risp client can connect without a rebind race.
fn spawn_canned_server(response: &'static [u8]) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            read_head(&mut stream);
            let _ = stream.write_all(response);
            // Drop closes the socket so a `Connection: close` client sees EOF.
        }
    });
    port
}

/// Like [`spawn_canned_server`], but ALSO captures the bytes of the request the
/// peer received (head + any body it could read before the client's half-close)
/// and sends them back over a channel. Used to assert a POST body arrived.
fn spawn_capturing_server(response: &'static [u8]) -> (u16, mpsc::Receiver<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            // Read the whole request (head + body) until the client half-closes
            // its write side (the risp client sends `Connection: close` and then
            // only reads). A short read timeout bounds this.
            let mut buf = Vec::new();
            let mut chunk = [0u8; 256];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.extend_from_slice(&chunk[..n]);
                        // Once we have the head + a Content-Length body, reply and
                        // stop reading (the client is now only reading the reply).
                        if let Some(total) = full_request_len(&buf)
                            && buf.len() >= total
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = stream.write_all(response);
            let _ = tx.send(buf);
        }
    });
    (port, rx)
}

/// If `buf` holds a complete request head, return the total expected request
/// length (head + Content-Length body), else `None`. Lets the capturing server
/// know when to stop reading and reply.
fn full_request_len(buf: &[u8]) -> Option<usize> {
    let sep = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head_end = sep + 4;
    let head = String::from_utf8_lossy(&buf[..sep]).to_lowercase();
    let clen = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    Some(head_end + clen)
}

/// Connect a Rust-thread client to a risp server listening on `port`, send
/// `request`, read the whole response to EOF, and return it. Retries the connect
/// briefly to cover the probe-drop -> server-rebind window.
fn drive_client(port: u16, request: &'static [u8]) -> String {
    let mut stream = None;
    for _ in 0..50 {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(s) => {
                stream = Some(s);
                break;
            }
            Err(_) => thread::sleep(Duration::from_millis(20)),
        }
    }
    let mut stream = stream.expect("client could not connect to risp server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(request).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    resp
}

/// Pick a free TCP port by binding a probe and immediately dropping it. The
/// risp server then re-binds it; `drive_client` retries to cover the window.
fn free_port() -> u16 {
    let probe = TcpListener::bind("127.0.0.1:0").expect("probe bind");
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    port
}

// --- client: POST body echo ------------------------------------------------

#[test]
fn http_post_sends_body() {
    let (port, rx) = spawn_capturing_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
    );
    let interp = Interpreter::new();
    let src = format!("(http-body (http-post \"http://127.0.0.1:{port}/echo\" \"hello-body\"))");
    assert_eq!(interp.eval_str(&src).unwrap().display_str(), "ok");

    // The captured request must carry the POST line, a Content-Length, and the body.
    let got = String::from_utf8_lossy(&rx.recv().unwrap()).to_string();
    assert!(got.starts_with("POST /echo HTTP/1.1\r\n"), "request was: {got:?}");
    assert!(
        got.to_lowercase().contains("content-length: 10\r\n"),
        "missing/short Content-Length: {got:?}"
    );
    assert!(got.ends_with("hello-body"), "body not sent: {got:?}");
    assert!(
        got.to_lowercase().contains("content-type: text/plain"),
        "default content-type missing: {got:?}"
    );
}

// --- client: chunked transfer decoding -------------------------------------

#[test]
fn http_get_chunked_decode() {
    // "Wiki" + "pedia" + " in\r\n\r\nchunks." is the classic RFC chunked example,
    // trimmed: two data chunks then a zero chunk. The decoder must reassemble the
    // payload and strip the chunk framing.
    let port = spawn_canned_server(
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
          4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n",
    );
    let interp = Interpreter::new();
    let src = format!("(http-body (http-get \"http://127.0.0.1:{port}/\"))");
    assert_eq!(interp.eval_str(&src).unwrap().display_str(), "Wikipedia");
}

// --- client: redirect follow -----------------------------------------------

#[test]
fn http_get_follows_redirect() {
    // One listener accepts TWICE: conn#1 -> 302 to /final, conn#2 -> 200 "redirected".
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        // First connection: redirect.
        let (mut s1, _) = listener.accept().expect("accept 1");
        s1.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        read_head(&mut s1);
        s1.write_all(
            b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
        drop(s1);
        // Second connection: the followed request lands here.
        let (mut s2, _) = listener.accept().expect("accept 2");
        s2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        read_head(&mut s2);
        s2.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nredirected",
        )
        .unwrap();
    });

    let interp = Interpreter::new();
    let src = format!(
        "(let ((r (http-get \"http://127.0.0.1:{port}/start\"))) \
           (list (http-status r) (http-body r) (http-final-url r)))"
    );
    let out = interp.eval_str(&src).unwrap().to_string();
    handle.join().unwrap();
    // status 200, body "redirected", and the final URL path is /final.
    assert!(out.contains("200"), "status should be 200: {out}");
    assert!(out.contains("redirected"), "body should be redirected: {out}");
    assert!(out.contains("/final"), "final url path should be /final: {out}");
}

// --- client: redirect limit ------------------------------------------------

#[test]
fn http_get_redirect_limit_errors() {
    // A server that ALWAYS 302-loops back to /loop. The default budget is 5, so
    // the client makes the initial request + 5 follows = 6 connections, each
    // answered with another 302, then raises "too many redirects" WITHOUT a 7th
    // request (the budget hits 0 before the next hop). The server thread serves
    // exactly that many and then returns, so nothing blocks forever.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        // Bound the accept loop and time out each accept so a miscount can never
        // wedge the thread (and thus the test) on a connection that never comes.
        listener
            .set_nonblocking(false)
            .expect("blocking listener");
        for _ in 0..6 {
            match listener.accept() {
                Ok((mut s, _)) => {
                    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    read_head(&mut s);
                    let _ = s.write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
                Err(_) => break,
            }
        }
    });

    let interp = Interpreter::new();
    let src = format!(
        "(error-guard (lambda () (http-get \"http://127.0.0.1:{port}/loop\") 'no-error) \
                      (lambda (m) (if (>= (string-index m \"too many redirects\") 0) 'redir-err 'other-err)))"
    );
    assert_eq!(interp.eval_str(&src).unwrap().to_string(), "redir-err");
    // The server served exactly the 6 connections the client made and returned;
    // join is bounded.
    handle.join().unwrap();
}

// --- client: read timeout --------------------------------------------------

#[test]
fn http_get_timeout_errors() {
    // Server accepts but never replies. A ~200ms client timeout must make the
    // request error promptly (well within ~1s), caught by error-guard.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (_s, _) = listener.accept().expect("accept");
        // Hold the connection open without replying until the client gives up.
        thread::sleep(Duration::from_millis(1500));
    });

    let interp = Interpreter::new();
    let src = format!(
        "(error-guard (lambda () (http-get \"http://127.0.0.1:{port}/\" \
           (list (cons 'timeout 200))) 'no-error) (lambda (m) 'errored))"
    );
    let start = std::time::Instant::now();
    let result = interp.eval_str(&src).unwrap();
    let elapsed = start.elapsed();
    assert_eq!(result.to_string(), "errored", "timed-out request must error");
    assert!(
        elapsed < Duration::from_millis(1200),
        "timeout should fire near 200ms, took {elapsed:?}"
    );
    handle.join().unwrap();
}

// --- client: HEAD has no body ----------------------------------------------

#[test]
fn http_head_has_no_body() {
    // The server sends a Content-Length AND a body, but a HEAD response carries
    // no body: the client must NOT read (and must not hang) and yield "".
    let port = spawn_canned_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
    );
    let interp = Interpreter::new();
    let src = format!(
        "(let ((r (http-head \"http://127.0.0.1:{port}/\"))) \
           (list (http-status r) (string-length (http-body r))))"
    );
    assert_eq!(interp.eval_str(&src).unwrap().to_string(), "(200 0)");
}

// --- client: 204 No Content has no body ------------------------------------

#[test]
fn http_get_204_no_body() {
    // A 204 carries no body even without a Content-Length; the client must not
    // block waiting for one.
    let port = spawn_canned_server(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
    let interp = Interpreter::new();
    let src = format!(
        "(let ((r (http-get \"http://127.0.0.1:{port}/\"))) \
           (list (http-status r) (string-length (http-body r))))"
    );
    assert_eq!(interp.eval_str(&src).unwrap().to_string(), "(204 0)");
}

// --- client: body size cap -------------------------------------------------

#[test]
fn http_get_size_cap_errors() {
    // The server declares a Content-Length larger than the caller's max-body, so
    // the client must reject it (error caught by error-guard) without reading the
    // oversized body.
    let port = spawn_canned_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n",
    );
    let interp = Interpreter::new();
    let src = format!(
        "(error-guard (lambda () (http-get \"http://127.0.0.1:{port}/\" \
           (list (cons 'max-body 10))) 'no-error) (lambda (m) 'errored))"
    );
    assert_eq!(interp.eval_str(&src).unwrap().to_string(), "errored");
}

// --- client: malformed response (no header terminator) ---------------------

#[test]
fn http_get_malformed_response_errors() {
    // The peer sends garbage with no `\r\n\r\n` then EOF. The client must raise a
    // catchable error (NOT panic, NOT an out-of-range subbytes).
    let port = spawn_canned_server(b"garbage");
    let interp = Interpreter::new();
    let src = format!(
        "(error-guard (lambda () (http-get \"http://127.0.0.1:{port}/\") 'no-error) \
                      (lambda (m) 'errored))"
    );
    assert_eq!(interp.eval_str(&src).unwrap().to_string(), "errored");
}

// --- client: connection refused --------------------------------------------

#[test]
fn http_get_connect_refused_errors() {
    // Port 1 on loopback is (essentially always) closed; the connect must fail
    // and surface a catchable error rather than a panic.
    let interp = Interpreter::new();
    let src = "(error-guard (lambda () (http-get \"http://127.0.0.1:1/\") 'no-error) \
                            (lambda (m) 'errored))";
    assert_eq!(interp.eval_str(src).unwrap().to_string(), "errored");
}

// --- server: string handler ------------------------------------------------

#[test]
fn http_server_string_handler() {
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(
            port,
            b"GET /ping HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
    });
    let interp = Interpreter::new();
    let src = format!("(http-serve-once {port} (lambda (req) \"pong\"))");
    interp.eval_str(&src).unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("200 OK"), "status line: {resp:?}");
    assert!(resp.ends_with("pong"), "body: {resp:?}");
}

// --- server: alist handler with custom status + header ---------------------

#[test]
fn http_server_alist_handler() {
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(
            port,
            b"GET /missing HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
        )
    });
    let interp = Interpreter::new();
    // Handler returns a 404 with a custom header and body.
    let src = format!(
        "(http-serve-once {port} (lambda (req) \
           (list (cons 'status 404) \
                 (cons 'headers (list (cons \"X-Reason\" \"gone\"))) \
                 (cons 'body \"nope\"))))"
    );
    interp.eval_str(&src).unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("404 Not Found"), "status line: {resp:?}");
    assert!(resp.contains("X-Reason: gone\r\n"), "custom header: {resp:?}");
    assert!(resp.ends_with("nope"), "body: {resp:?}");
}

// --- server: router dispatch -----------------------------------------------

#[test]
fn http_server_router_dispatch() {
    // GET /a -> "alpha"; GET /b -> "beta"; unknown -> 404.
    let router = "(make-router (list \
        (list \"GET\" \"/a\" (lambda (req) \"alpha\")) \
        (list \"GET\" \"/b\" (lambda (req) \"beta\"))))";

    // /a
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(port, b"GET /a HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
    });
    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(http-serve-once {port} {router})"))
        .unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("200 OK") && resp.ends_with("alpha"), "/a: {resp:?}");

    // /b
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(port, b"GET /b HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
    });
    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(http-serve-once {port} {router})"))
        .unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("200 OK") && resp.ends_with("beta"), "/b: {resp:?}");

    // unknown -> 404
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(port, b"GET /zzz HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
    });
    let interp = Interpreter::new();
    interp
        .eval_str(&format!("(http-serve-once {port} {router})"))
        .unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("404 Not Found"), "/zzz: {resp:?}");
}

// --- server: POST body echo ------------------------------------------------

#[test]
fn http_server_post_echo() {
    let port = free_port();
    let client = thread::spawn(move || {
        drive_client(
            port,
            b"POST /e HTTP/1.1\r\nHost: x\r\nContent-Length: 7\r\nConnection: close\r\n\r\npayload",
        )
    });
    let interp = Interpreter::new();
    // The handler echoes the request body back in a 200.
    let src = format!(
        "(http-serve-once {port} (lambda (req) \
           (string-append \"got:\" (http--get req 'body \"\"))))"
    );
    interp.eval_str(&src).unwrap();
    let resp = client.join().unwrap();
    assert!(resp.contains("200 OK"), "status line: {resp:?}");
    assert!(resp.ends_with("got:payload"), "echoed body: {resp:?}");
}

// --- transducers / fusion: allocation-free pipelines -----------------------
//
// The contract: a transducer / `sum-of` pipeline produces EXACTLY what the eager
// `map`/`filter`/`fold` pipeline it replaces would — for every composition order
// and every edge case — only without the intermediate lists. Each program
// defines a local `range-list` (the benchmarks' list builder) so these are
// self-contained.

/// A program prelude defining `range-list`, `sq`, and `big?` for the tests below.
const FUSE_PRELUDE: &str = "(def range-list (lambda (n acc) (if (= n 0) acc (range-list (- n 1) (cons n acc)))))
     (def sq (lambda (x) (* x x)))
     (def big? (lambda (x) (> x 5)))";

/// Run `expr` after the shared fusion test prelude.
fn fuse(expr: &str) -> String {
    run(&format!("{FUSE_PRELUDE} {expr}"))
}

#[test]
fn transduce_map_equals_eager_map_fold() {
    // transduce (map-x f) ≡ fold + 0 (map f xs), for several sizes.
    for n in ["0", "1", "10", "200"] {
        let xform = format!("(transduce (map-x sq) + 0 (range-list {n} '()))");
        let eager = format!("(fold + 0 (map sq (range-list {n} '())))");
        assert_eq!(fuse(&xform), fuse(&eager), "n={n}");
    }
}

#[test]
fn transduce_filter_equals_eager_filter_fold() {
    for n in ["0", "1", "10", "200"] {
        let xform = format!("(transduce (filter-x big?) + 0 (range-list {n} '()))");
        let eager = format!("(fold + 0 (filter big? (range-list {n} '())))");
        assert_eq!(fuse(&xform), fuse(&eager), "n={n}");
    }
}

#[test]
fn transduce_composition_order_matches_eager_nesting() {
    // (comp (filter-x p) (map-x f)) applies p FIRST then f — exactly
    // (map f (filter p xs)). Use a size where some survive and some don't.
    let xform = "(transduce (comp (filter-x big?) (map-x sq)) + 0 (range-list 10 '()))";
    let eager = "(fold + 0 (map sq (filter big? (range-list 10 '()))))";
    assert_eq!(fuse(xform), fuse(eager));
    // And the OTHER order: map then filter on the mapped value.
    let xform2 = "(transduce (comp (map-x sq) (filter-x big?)) + 0 (range-list 10 '()))";
    let eager2 = "(fold + 0 (filter big? (map sq (range-list 10 '()))))";
    assert_eq!(fuse(xform2), fuse(eager2));
}

#[test]
fn transduce_filter_all_out_is_init() {
    // A predicate that rejects everything contributes nothing: result is `init`.
    assert_eq!(
        fuse("(transduce (filter-x (lambda (x) #f)) + 0 (range-list 100 '()))"),
        "0"
    );
}

#[test]
fn reduce_range_and_transduce_range_need_no_list() {
    // The allocation-free range source agrees with the list-backed pipeline.
    assert_eq!(fuse("(reduce-range + 0 1 201)"), fuse("(fold + 0 (range-list 200 '()))"));
    assert_eq!(
        fuse("(transduce-range (map-x sq) + 0 1 201)"),
        fuse("(fold + 0 (map sq (range-list 200 '())))")
    );
}

#[test]
fn sum_of_fusion_equals_eager_pipeline() {
    // The `sum-of` fusion macro is identical to the eager map/filter/fold it
    // stands for — pure map, pure filter, and both composition orders.
    assert_eq!(
        fuse("(sum-of (map (x) (* x x)) (range 1 201))"),
        fuse("(fold + 0 (map sq (range-list 200 '())))")
    );
    assert_eq!(
        fuse("(sum-of (filter (x) (> x 5)) (range 1 201))"),
        fuse("(fold + 0 (filter big? (range-list 200 '())))")
    );
    // map THEN filter (filter sees the squared value).
    assert_eq!(
        fuse("(sum-of (map (x) (* x x)) (filter (x) (> x 5)) (range 1 201))"),
        fuse("(fold + 0 (filter big? (map sq (range-list 200 '()))))")
    );
    // filter THEN map (square only the survivors).
    assert_eq!(
        fuse("(sum-of (filter (x) (> x 5)) (map (x) (* x x)) (range 1 201))"),
        fuse("(fold + 0 (map sq (filter big? (range-list 200 '()))))")
    );
}

#[test]
fn sum_of_empty_range_is_zero() {
    assert_eq!(fuse("(sum-of (map (x) (* x x)) (range 5 5))"), "0");
    assert_eq!(fuse("(sum-of (filter (x) (> x 0)) (range 10 10))"), "0");
}

// --- TLS: live end-to-end HTTPS (ignored by default) -----------------------

/// LIVE end-to-end HTTPS via the production `http-get` over `tls-connect`
/// (ignored: needs the public network and the TLS feature). An end-to-end
/// hermetic HTTPS is not possible here because `tls-connect` trusts
/// webpki-roots, not a test cert — Pass A already covers the TLS read/write
/// dispatch hermetically (`tls_read_write_dispatch_hermetic`).
#[cfg(feature = "tls")]
#[test]
#[ignore = "requires public network; run with --features tls -- --ignored"]
fn https_get_live() {
    let interp = Interpreter::new();
    let out = interp
        .eval_str("(let ((r (http-get \"https://example.com/\"))) (list (http-status r) (> (string-length (http-body r)) 0)))")
        .unwrap()
        .to_string();
    assert!(out.contains("200"), "live HTTPS status should be 200: {out}");
    assert!(out.contains("#t"), "live HTTPS body should be non-empty: {out}");
}
