; Build a list 1..N then fold (+) across it — list allocation + reduce.
(def range (lambda (n acc) (if (= n 0) acc (range (- n 1) (cons n acc)))))
(print (fold + 0 (range 200000 '())))
