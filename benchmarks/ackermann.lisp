; Ackermann — two-argument integer recursion that is deeply NESTED (unlike fib,
; which is wide and shallow). It stresses the call machinery and, on the JIT, the
; recursion-depth guard. It uses only `+ - = if` and self-calls, so it is
; JIT-eligible and runs on all three engines.
(def ack
  (lambda (m n)
    (if (= m 0)
        (+ n 1)
        (if (= n 0)
            (ack (- m 1) 1)
            (ack (- m 1) (ack m (- n 1)))))))

(print (ack 3 8))
(newline)
