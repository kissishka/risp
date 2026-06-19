; Higher-order: filter a predicate over a list, then fold the survivors.
(def range (lambda (n acc) (if (= n 0) acc (range (- n 1) (cons n acc)))))
(print (fold + 0 (filter (lambda (x) (> x 100000)) (range 200000 '()))))
