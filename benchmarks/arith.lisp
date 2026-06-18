; arithmetic-dense loop: several integer ops per iteration (amortizes call cost)
(def loop (lambda (i acc)
  (if (= i 0) acc
      (loop (- i 1) (+ acc (- (* i i) (* 3 i)))))))
(print (loop 2000000 0))
