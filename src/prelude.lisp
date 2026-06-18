;; risp prelude — the standard library defined in risp itself, loaded into every
;; interpreter at startup.
;;
;; The higher-order list functions live HERE rather than as native builtins on
;; purpose: a native builtin that called back into the evaluator would re-enter
;; it on the Rust call stack, so recursion routed *through* `map`/`filter`/`fold`
;; could overflow. Defined in risp, recursion that runs through them stays on the
;; evaluator's own heap frame-stack and never overflows the Rust stack.

;; Left fold. Tail-recursive, so folding a list is constant frame-stack; any
;; recursion in `f` grows the heap frame-stack, not the Rust stack.
(def fold
  (lambda (f init xs)
    (if (null? xs)
        init
        (fold f (f init (car xs)) (cdr xs)))))

;; map and filter in terms of fold + reverse — no native re-entry.
(def map
  (lambda (f xs)
    (reverse (fold (lambda (acc x) (cons (f x) acc)) '() xs))))

(def filter
  (lambda (p xs)
    (reverse (fold (lambda (acc x) (if (p x) (cons x acc) acc)) '() xs))))
