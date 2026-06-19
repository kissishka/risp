; FUSED filter pipeline: keep the integers in [1,200001) greater than 100000 and
; sum them. The eager filter.lisp builds a 200k range list and then a ~100k
; survivor list; `sum-of` fuses the filter+sum into one integer loop with NO
; intermediate lists, which `--jit` compiles to native code (the loop body is
; `(if (> i 100000) (+ acc i) acc)` — pure integer subset). Same result as
; filter.lisp, allocation-free, and natively compiled under `--jit`.
(print (sum-of (filter (x) (> x 100000)) (range 1 200001)))
(newline)
