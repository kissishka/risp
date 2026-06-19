; FUSED higher-order pipeline: square each integer in [1,200001) and sum.
;
; Unlike mapfold.lisp — which builds a 200k-cell range list AND a 200k-cell
; mapped list before folding — `sum-of` FUSES the whole map+sum pipeline into one
; self-contained tail-recursive integer loop with NO intermediate lists (O(1)
; allocation). That loop is the integer subset the `--jit` engine compiles to
; native machine code, so on `--jit` this is a register-only counting loop; on the
; tree-walker / `--vm` it is the same allocation-free loop run interpreted.
;
; CPython's counterpart (fused_mapfold.py) is its own fused idiom:
; reduce(add, map(sq, range(...)), 0) over LAZY iterators — no intermediate list.
(print (sum-of (map (x) (* x x)) (range 1 200001)))
(newline)
