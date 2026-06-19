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

;; map / filter — written WITHOUT a capturing inner closure so they ALSO compile
;; on the bytecode VM/JIT (whose compiler does not emit captured-variable
;; upvalues). The accumulator helpers thread the function explicitly and recurse
;; in tail position; `reverse` at the end restores order. Same results and same
;; O(1) frame-stack as before; the tree-walker behaves identically.
(def map--acc
  (lambda (f xs acc)
    (if (null? xs) (reverse acc) (map--acc f (cdr xs) (cons (f (car xs)) acc)))))
(def map (lambda (f xs) (map--acc f xs '())))

(def filter--acc
  (lambda (p xs acc)
    (if (null? xs)
        (reverse acc)
        (filter--acc p (cdr xs) (if (p (car xs)) (cons (car xs) acc) acc)))))
(def filter (lambda (p xs) (filter--acc p xs '())))

;; ---------------------------------------------------------------------------
;; Transducers — composable, allocation-free map/filter/fold pipelines.
;;
;; A `map`/`filter`/`fold` pipeline written the eager way materialises an
;; intermediate list per stage: `(fold + 0 (map f (filter p xs)))` builds the
;; filtered list AND the mapped list before folding. Transducers collapse the
;; whole pipeline into ONE pass that threads each source element through every
;; stage straight into the reducer — O(1) intermediate allocation, no matter how
;; many stages compose.
;;
;; A transducer here is DATA, not a capturing closure: `(map-x f)` is the
;; two-element list `(map f)` and `(filter-x p)` is `(filter p)`. They are kept
;; as data on purpose — a closure that closed over `f`/`p` would capture an
;; enclosing local, which the bytecode compiler rejects, so the whole facility
;; would be tree-walker-only. As data threaded through explicit parameters (the
;; same discipline `map--acc`/`filter--acc` use above), every function below ALSO
;; compiles and runs on the `--vm`/`--jit` fast path.

;; Build the map / filter transducer stages. `comp` composes a pipeline of them
;; left-to-right: in `(transduce (comp (filter-x p) (map-x f)) ...)` each element
;; is filtered by `p` first, then mapped by `f` — the same order the eager
;; `(map f (filter p xs))` would apply (outermost-last). `comp` is just list
;; append, because a transform is the list of its stages.
(def map-x (lambda (f) (list (list (quote map) f))))
(def filter-x (lambda (p) (list (list (quote filter) p))))
(def comp--2 (lambda (a b) (append a b)))
(def comp--acc
  (lambda (xforms acc)
    (if (null? xforms) acc (comp--acc (cdr xforms) (append acc (car xforms))))))
(def comp (lambda xforms (comp--acc xforms '())))

;; Drive ONE source element `x` through the remaining `stages`, threading the
;; reducer `rf` and accumulator `acc`. A `map` stage rewrites the live value; a
;; `filter` stage that rejects SHORT-CIRCUITS and returns `acc` unchanged (the
;; element contributes nothing). When the stages are exhausted the element has
;; survived the whole pipeline, so it is reduced in: `(rf acc x)`. No
;; intermediate list is ever built — only the single accumulator is threaded.
(def transduce--step
  (lambda (stages rf acc x)
    (if (null? stages)
        (rf acc x)
        (let ((stage (car stages)))
          ;; `op` is the stage function (NOT named `fn` — that is the `lambda`
          ;; keyword, so a local called `fn` in head position is misread as a
          ;; lambda form).
          (let ((tag (car stage)) (op (car (cdr stage))))
            (if (equal? tag (quote map))
                (transduce--step (cdr stages) rf acc (op x))
                ;; filter: keep threading the SAME x only if the predicate holds.
                (if (op x)
                    (transduce--step (cdr stages) rf acc x)
                    acc)))))))

;; Fold `rf` over a LIST `xs`, running every element through `stages` in one
;; allocation-free pass. Tail-recursive, so a long source is constant frame-stack.
(def transduce--list
  (lambda (stages rf acc xs)
    (if (null? xs)
        acc
        (transduce--list stages rf
                         (transduce--step stages rf acc (car xs))
                         (cdr xs)))))

;; `(transduce xform rf init coll)` — reduce `coll` with `rf` starting from
;; `init`, after transforming each element through the composed transducer
;; `xform`. The single entry point over a list source; mirrors Clojure's
;; `transduce` (minus the completing-arity, which risp's plain reducers don't
;; need). Identical result to the eager pipeline it replaces, with no
;; intermediate collections.
(def transduce
  (lambda (xform rf init coll)
    (transduce--list xform rf init coll)))

;; ---------------------------------------------------------------------------
;; Allocation-free range source.
;;
;; Even with transducers collapsing the pipeline, feeding them `(range lo hi)`
;; first materialises the input list. `reduce-range` removes that too: it drives
;; the reducer directly over the half-open interval `[lo hi)` with a counting
;; loop, so NOTHING is allocated for the source — the integers exist only as loop
;; variables. This is the streaming analogue of CPython's lazy `range`.

;; Reduce `[lo hi)` with `rf` from `acc`, one integer at a time, no list built.
(def reduce-range
  (lambda (rf acc lo hi)
    (if (< lo hi)
        (reduce-range rf (rf acc lo) (+ lo 1) hi)
        acc)))

;; `transduce` over a range source: each integer in `[lo hi)` is pushed through
;; `xform` into `rf`, with neither an intermediate list NOR a materialised range.
;; The fully-streaming pipeline — the generic, composable counterpart to the
;; `sum-of` fusion macro (which monomorphises this same shape into a JIT-able
;; integer loop). Threads `(stages rf)` as params so it stays capture-free.
(def transduce-range--loop
  (lambda (xform rf acc lo hi)
    (if (< lo hi)
        (transduce-range--loop xform rf
                               (transduce--step xform rf acc lo)
                               (+ lo 1) hi)
        acc)))
(def transduce-range
  (lambda (xform rf init lo hi)
    (transduce-range--loop xform rf init lo hi)))

;; ---------------------------------------------------------------------------
;; `sum-of` — a FUSION MACRO that compiles an integer map/filter/sum pipeline to
;; a self-contained tail-recursive integer loop, which the `--jit` engine then
;; turns into native machine code (and which `--vm`/tree-walker run as an
;; ordinary allocation-free loop). It is the monomorphic, JIT-able counterpart of
;; the generic `transduce-range` above.
;;
;; The genericity/JIT trade-off, made concrete: `transduce-range` takes its
;; stages as runtime FUNCTIONS, so the loop calls through a closure per element —
;; allocation-free, but a cross-function call the JIT cannot specialise (it ties
;; CPython on the VM). `sum-of` instead takes its stages as INLINE expression
;; templates and splices their bodies straight into the loop, so the loop body is
;; pure `+ - * < …` over `i`/`acc` with NO call out — exactly the self-contained
;; integer subset the JIT compiles to a native loop, beating CPython.
;;
;; Shape:
;;   (sum-of (map (x) (* x x)) (filter (x) (> x 100000)) (range 1 N))
;; Each stage is `(map (var) body)` or `(filter (var) pred)` — `var` is bound to
;; the live element, `body`/`pred` is any integer expression in `var` (and the
;; surrounding scope). The trailing `(range lo hi)` drives `var` over `[lo hi)`.
;; Stages apply left-to-right: above, square THEN keep > 100000. Result is the
;; sum of the survivors — identical to
;;   (transduce (comp (map-x (lambda (x) (* x x))) (filter-x (lambda (x) (> x 100000))))
;;              + 0 (range-list 1 N)).

;; Build the new-accumulator expression for ONE element, folding the remaining
;; `stages` over the current-value expression `cur`, accumulating into `acc`.
;; (A macro-time helper: it returns CODE.) A `map` stage binds its var to `cur`
;; and threads its body as the next current value; a `filter` stage binds its var
;; and guards the rest with its predicate, contributing nothing (`acc` unchanged)
;; when it fails; an exhausted pipeline adds the survivor: `(+ acc cur)`.
(def sum-of--build
  (lambda (stages cur acc)
    (if (null? stages)
        (list (quote +) acc cur)
        (let ((stage (car stages)))
          (let ((kind (car stage))
                (var (car (car (cdr stage))))
                (form (car (cdr (cdr stage)))))
            (if (equal? kind (quote map))
                ;; (let ((var cur)) <build rest with current value = form>)
                (list (quote let) (list (list var cur))
                      (sum-of--build (cdr stages) form acc))
                ;; filter: (let ((var cur)) (if form <build rest with cur=var> acc))
                (list (quote let) (list (list var cur))
                      (list (quote if) form
                            (sum-of--build (cdr stages) var acc)
                            acc))))))))

;; `(sum-of STAGE... (range lo hi))` → a fused integer loop summing the pipeline.
;; The stages are every argument but the last; the last is the `(range lo hi)`
;; source. A `gensym`'d loop name and `i`/`acc` parameters avoid capturing
;; anything from the call site. The emitted `def`+call is exactly the
;; JIT-eligible form proven to compile to native code.
(defmacro sum-of args
  (let ((loop (gensym))
        (stages (reverse (cdr (reverse args))))   ; all but last
        (src (car (reverse args))))               ; the (range lo hi) form
    (let ((lo (car (cdr src)))
          (hi (car (cdr (cdr src)))))
      `(begin
         (def ,loop
           (lambda (i acc)
             (if (< i ,hi)
                 (,loop (+ i 1) ,(sum-of--build stages (quote i) (quote acc)))
                 acc)))
         (,loop ,lo 0)))))

;; String utilities — defined here (not in http.lisp) so they are available to
;; every risp program, not only after the HTTP library loads.  They depend only
;; on native string builtins (string-index, substring, string-length,
;; string-append, equal?) and on each other.

;; Join a list of strings with `sep` between them.
(def string-join
  (lambda (xs sep)
    (cond ((null? xs) "")
          ((null? (cdr xs)) (car xs))
          (else (string-append (car xs) sep (string-join (cdr xs) sep))))))

;; Split `s` on every occurrence of the separator string `sep` (non-empty),
;; returning a list of pieces. ponytail: re-scans the tail each step (O(n^2)),
;; fine for the handful of header lines we parse.
(def string-split
  (lambda (s sep)
    (let ((i (string-index s sep)))
      (if (< i 0)
          (list s)
          (cons (substring s 0 i)
                (string-split (substring s (+ i (string-length sep)) (string-length s))
                              sep))))))

;; True if char-at-index `i` of `s` is one of the trim characters (space, \r,
;; \t, \n). Compares 1-char substrings — risp has no char type.
(def string--trim-char?
  (lambda (s i)
    (let ((c (substring s i (+ i 1))))
      (or (equal? c " ") (equal? c "\r") (equal? c "\t") (equal? c "\n")))))

;; Drop leading trim chars.
(def string--ltrim
  (lambda (s)
    (if (and (> (string-length s) 0) (string--trim-char? s 0))
        (string--ltrim (substring s 1 (string-length s)))
        s)))

;; Drop trailing trim chars.
(def string--rtrim
  (lambda (s)
    (let ((n (string-length s)))
      (if (and (> n 0) (string--trim-char? s (- n 1)))
          (string--rtrim (substring s 0 (- n 1)))
          s))))

;; Trim leading and trailing whitespace (space, \r, \t, \n).
(def string-trim
  (lambda (s) (string--rtrim (string--ltrim s))))

;; True if `s` starts with `prefix`.
(def string-prefix?
  (lambda (s prefix)
    (let ((n (string-length prefix)))
      (and (>= (string-length s) n)
           (equal? (substring s 0 n) prefix)))))
