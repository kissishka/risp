; GENERIC (non-fused) allocation-free pipeline via transducers, for an honest
; contrast with the fused `sum-of` above. `transduce-range` drives the reducer
; over [1,200001) through the `(map-x sq)` transducer with NO intermediate lists
; and NO materialised range — but the map stage is a runtime CLOSURE called once
; per element, so the loop makes a cross-function call the JIT cannot specialise.
;
; The point of this benchmark: it shows the GENERIC path's cost. It is
; allocation-free like the fused version (so it beats the eager mapfold and ties
; CPython's lazy reduce on the tree-walker / `--vm`), but because of the per-element
; closure call it does NOT reach native speed under `--jit` — only the monomorphic
; `sum-of` fusion does. Same result as mapfold.lisp / fused_mapfold.lisp.
(print (transduce-range (map-x (lambda (x) (* x x))) + 0 1 200001))
(newline)
