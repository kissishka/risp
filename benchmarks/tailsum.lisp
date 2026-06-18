; Iterate 1..N. In risp the natural loop is a TAIL call (constant stack);
; Python has no tail-call optimisation, so its equivalent is a `while` loop.
(def sum-to (lambda (n acc) (if (= n 0) acc (sum-to (- n 1) (+ acc n)))))
(print (sum-to 1000000 0))
