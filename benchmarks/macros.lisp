; Macro benchmark: a `while` loop built from `defmacro` + quasiquote + a
; `gensym`-hygienic helper name. The macro expands (once, before evaluation) into
; a tail-recursive helper, so a macro-defined control structure costs nothing at
; run time beyond the loop it stands for. Macros are a tree-walker feature, so
; `--vm` / `--jit` decline this program (they show `—` in the driver).
(defmacro while (test body)
  (let ((loop (gensym)))
    `(begin
       (def ,loop (lambda () (if ,test (begin ,body (,loop)) 0)))
       (,loop))))

(def i 0)
(def total 0)
(while (< i 1000000)
  (begin
    (set! total (+ total i))
    (set! i (+ i 1))))
(print total)
(newline)
