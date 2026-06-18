; Special-form dispatch benchmark: a tight loop whose body exercises `let`
; (parallel binding), `cond` (multi-clause + `else`), and `and`/`or`
; (short-circuiting) every iteration. These four are tree-walker-only special
; forms — the bytecode compiler rejects them — so the VM/JIT decline this program
; (they show `—` in the driver); the point is to measure tree-walker dispatch
; against Python's native `if/elif`, `and`/`or`, and local binding.
;
; A small state `k` cycles 0..4 so every `cond` clause is taken in turn (the
; branch predictor can't just learn one hot arm). The loop itself is a tail call,
; so it runs in constant space.
(def step
  (lambda (i k acc)
    (if (= i 0)
        acc
        (let ((nk (if (>= k 4) 0 (+ k 1)))
              (j (- i 1)))
          (step
            j
            nk
            (cond ((and (= k 0) (> i 0)) (+ acc 1))
                  ((or (= k 1) (= k 2)) (+ acc 2))
                  ((= k 3) (let ((t (* k k))) (+ acc t)))
                  (else (+ acc 5))))))))

(print (step 2000000 0 0))
(newline)
