; A small tour of risp. Run with: cargo run -- examples/demo.lisp

; --- recursive factorial ---
(def fact
  (lambda (n)
    (if (< n 2) 1 (* n (fact (- n 1))))))

(display "5! = ")
(print (fact 5))            ; 120

; --- tail-recursive sum (constant stack) ---
(def sum-to
  (lambda (n acc)
    (if (= n 0) acc (sum-to (- n 1) (+ acc n)))))

(display "sum 1..10000 = ")
(print (sum-to 10000 0))    ; 50005000

; --- list operations ---
(def nums (list 1 2 3 4 5))
(display "squares: ")
(print (map (lambda (x) (* x x)) nums))     ; (1 4 9 16 25)
(display "evens-ish (> 2): ")
(print (filter (lambda (x) (> x 2)) nums))  ; (3 4 5)
(display "fold sum: ")
(print (fold + 0 nums))                      ; 15

; --- closures with state ---
(def make-counter
  (lambda ()
    (let ((count 0))
      (lambda () (set! count (+ count 1)) count))))

(def c (make-counter))
(display "counter: ")
(display (c)) (display " ") (display (c)) (display " ") (print (c)) ; 1 2 3

; --- cons cells and dotted pairs ---
(display "dotted pair: ")
(print (cons 1 2))                                   ; (1 . 2)
(display "assoc list: ")
(print (list (cons 'a 1) (cons 'b 2)))               ; ((a . 1) (b . 2))

; --- macros: defmacro + quasiquote ---
(defmacro unless (test body)
  `(if ,test () ,body))

(defmacro when (test . body)
  `(if ,test (begin ,@body) ()))

(display "unless: ")
(print (unless #f 'ran))                             ; ran
(display "when:   ")
(when #t (display "a") (display "b") (print "c"))     ; abc
(display "expand: ")
(print (macroexpand '(when ready (go) (stop))))      ; (if ready (begin (go) (stop)) ())

; --- capture-safe macros with gensym ---
(defmacro swap! (a b)
  (let ((g (gensym)))
    `(let ((,g ,a)) (set! ,a ,b) (set! ,b ,g))))

(def p 1) (def q 2)
(swap! p q)
(display "swap! p q -> p=") (display p) (display " q=") (print q)   ; p=2 q=1
