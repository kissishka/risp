; Closure benchmark: `make-counter` returns a closure capturing a private,
; mutable cell; each call bumps and returns it. We drive one counter a million
; times. Exercises closure creation, captured-variable lookup, and `set!` on a
; captured binding — so this too is a tree-walker program (the VM/JIT decline
; closures that capture an enclosing variable, showing `—` in the driver).
(def make-counter
  (lambda ()
    (let ((n 0))
      (lambda ()
        (set! n (+ n 1))
        n))))

(def c (make-counter))

; Tick the counter `k` times (tail-recursive), returning its final value.
(def tick
  (lambda (k)
    (if (<= k 1)
        (c)
        (begin (c) (tick (- k 1))))))

(print (tick 1000000))
(newline)
