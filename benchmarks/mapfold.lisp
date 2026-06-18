; Higher-order: map a function over a list, then fold the result.
(def range (lambda (n acc) (if (= n 0) acc (range (- n 1) (cons n acc)))))
(print (fold + 0 (map (lambda (x) (* x x)) (range 200000 '()))))
