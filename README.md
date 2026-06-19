# risp

[![CI](https://github.com/kissishka/risp/actions/workflows/ci.yml/badge.svg)](https://github.com/kissishka/risp/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
![Rust](https://img.shields.io/badge/rust-2024_edition-orange.svg)

A small, dependency-free Lisp interpreter written in Rust (std-only) — with an
optional Cranelift JIT (`--features jit`) that compiles integer functions to
native code and outruns CPython 3.14 by ~10–23×. The default build keeps the
std-only, zero-dependency charter; the JIT is strictly opt-in.

`risp` is homoiconic by construction: a single `Value` enum is both the parsed
AST and the runtime value. Lists are classic **cons cells** (`Value::Pair`), so
`cons`/`car`/`cdr` are O(1) and improper/dotted pairs like `(1 . 2)` are first
class. Cloning a value is still O(1) (the cell is shared behind an `Rc`), and a
hand-written *iterative* `Drop` reclaims even million-long or deeply nested
chains without overflowing the Rust stack. Evaluation is an explicit-stack
machine: deep tail recursion runs in constant space, and a deeply nested
non-tail expression grows a continuation stack on the heap rather than
overflowing the Rust call stack. Macros (`defmacro` + quasiquote) expand at a
pre-eval step over that same `Value` tree.

## Features

- Integers (`i64`) and floats (`f64`) with automatic Int/Float promotion.
- Strings, symbols, booleans (`#t`/`#f`, also `true`/`false`), and the empty
  list `()` / `nil`.
- Cons cells: proper lists `(1 2 3)` **and** dotted/improper pairs `(1 . 2)`,
  `(a b . rest)`; `cons`/`car`/`cdr` are O(1).
- Special forms: `quote` (`'`), `quasiquote` (`` ` ``, `,`, `,@`), `if`, `cond`,
  `def`, `set!`, `lambda` (alias `fn`, with dotted `. rest` and whole-list
  variadics), `defmacro`, `macroexpand`, `let` (parallel binding), `and`, `or`,
  `begin`.
- Macros: `defmacro` defines code-rewriting macros that run at a pre-eval
  expansion step on their UNEVALUATED arguments; quasiquote (`` `template ``)
  with `,unquote` and `,@unquote-splicing` makes templates readable, and
  `macroexpand` shows the generated code. `gensym` produces fresh, uncollidable
  symbols for writing capture-safe (hygienic) macros.
- A curated standard library: arithmetic (`+ - * /`), chained comparison
  (`= < > <= >=`), list ops (`cons car cdr list length append reverse`),
  higher-order functions (`map filter fold`), predicates (`null? pair? list?
  number? integer? float? symbol? string? bool? procedure? eq? equal? not`),
  byte buffers (`bytes bytes-length bytes-ref subbytes bytes-concat bytes-index
  bytes->string string->bytes bytes?`), string ops (`string-length substring
  string-index string-append string->number number->string string-downcase`),
  string utilities (`string-split string-join string-trim string-prefix?` — part
  of the prelude, available to every program),
  TCP sockets (`tcp-connect tcp-read tcp-write tcp-close tcp-listen tcp-accept`),
  I/O (`print display newline error`), and `gensym`.
- A production-grade, std-only HTTP/1.1 client + server library ships in
  `http.lisp`, written in risp itself on top of the socket and bytes builtins:
  a redirect-following client (`http-get` / `http-post` / `http-put` /
  `http-delete` / `http-head`) with a per-call options alist (timeouts, extra
  headers, body, redirect/size caps), and a single-threaded server
  (`http-serve` / `http-serve-once` / `make-router`). Plaintext by default;
  `https://` works under `--features tls` (see [HTTP](#http-client--server)).
- A no-panic core: every user-facing failure is a typed, recoverable error. The
  REPL keeps running after parse and eval errors.

## Build

```sh
cargo build            # debug build
cargo build --release  # optimized build
cargo test             # run the unit + integration test suite
```

The default build has zero external dependencies, so it builds fully offline:

```sh
cargo build --offline
```

The optional native JIT is the one exception, behind a feature flag so the
default artifact stays std-only:

```sh
cargo build --release --features jit    # pulls in Cranelift
./target/release/risp --jit FILE.lisp   # JIT-accelerate integer functions
```

See [`benchmarks/OPTIMIZATION.md`](benchmarks/OPTIMIZATION.md) (step 12) for how
the JIT works and stays byte-identical to the tree-walker.

## Run

Start an interactive REPL (no arguments):

```sh
cargo run
```

```
risp> (+ 1 2 3)
6
risp> (def square (lambda (x) (* x x)))
#<closure>
risp> (square 9)
81
risp> (map square '(1 2 3 4))
(1 4 9 16)
```

The REPL supports multi-line input: an incomplete form switches the prompt to
`....>` until the form is balanced.

```
risp> (def fact
....>   (lambda (n)
....>     (if (< n 2) 1 (* n (fact (- n 1))))))
#<closure>
risp> (fact 5)
120
```

Press Ctrl-D to exit.

Run a `.lisp` file:

```sh
cargo run -- path/to/program.lisp
```

Evaluate a one-off expression and print its value:

```sh
cargo run -- -e "(fold + 0 (list 1 2 3 4 5))"
# 15
```

## Usage notes

- The REPL evaluates one form at a time, echoes the result (except `nil`, to
  keep side effects quiet), and recovers from any error.
- The file runner reads the whole file, evaluates every top-level form in order,
  produces output only via explicit `print`/`display`/`newline`, and fails fast:
  the first error is written to stderr and the process exits with code 1.
- Both modes share the same evaluator, environment, and standard library, so a
  program behaves identically whether pasted into the REPL or run from a file.

## Sample programs

### Arithmetic and numeric promotion

```lisp
(+ 1 2 3)          ; => 6
(+ 1 2.0)          ; => 3.0   (Int + Float promotes to Float)
(/ 6 3)            ; => 2     (exact division stays Int)
(/ 1 2)            ; => 0.5   (inexact division promotes to Float)
(* 2 (- 10 3))     ; => 14
(< 1 2 3)          ; => #t    (chained comparison)
```

### Recursive factorial via a lambda

```lisp
(def fact
  (lambda (n)
    (if (< n 2)
        1
        (* n (fact (- n 1))))))

(fact 6)           ; => 720
```

### Tail-recursive sum (runs in constant stack)

```lisp
(def sum-to
  (lambda (n acc)
    (if (= n 0)
        acc
        (sum-to (- n 1) (+ acc n)))))

(sum-to 100000 0)  ; => 5000050000
```

### List operations and higher-order functions

```lisp
(def nums (list 1 2 3 4 5))

(length nums)                            ; => 5
(reverse nums)                           ; => (5 4 3 2 1)
(append '(1 2) '(3 4))                   ; => (1 2 3 4)
(map (lambda (x) (* x x)) nums)          ; => (1 4 9 16 25)
(filter (lambda (x) (> x 2)) nums)       ; => (3 4 5)
(fold + 0 nums)                          ; => 15
```

### Closures and mutable state

```lisp
(def make-counter
  (lambda ()
    (let ((count 0))
      (lambda ()
        (set! count (+ count 1))
        count))))

(def c (make-counter))
(c)   ; => 1
(c)   ; => 2
(c)   ; => 3
```

### Output

```lisp
(display "hello, ")
(display "world")
(newline)
; prints: hello, world
```

### Cons cells and dotted pairs

```lisp
(cons 1 2)                 ; => (1 . 2)   improper (dotted) pair
(cons 1 '(2 3))            ; => (1 2 3)   cons onto a list is a proper list
(car (cons 1 2))           ; => 1
(cdr (cons 1 2))           ; => 2
'(1 2 . 3)                 ; => (1 2 . 3) dotted-tail literal
(pair? '(1 . 2))           ; => #t
(list? '(1 . 2))           ; => #f        a dotted pair is not a proper list
(list (cons 'a 1) (cons 'b 2))   ; => ((a . 1) (b . 2))   an association list
```

### Macros

`defmacro` defines a macro: a procedure that receives its arguments *unevaluated*
(as code), runs at expansion time, and returns new code to evaluate in its place.
Quasiquote (`` ` ``) builds that code as a template, with `,` to splice in a value
and `,@` to splice in the elements of a list.

```lisp
; `unless` cannot be a function — a function would evaluate both branches.
(defmacro unless (test body)
  `(if ,test () ,body))

(unless #f 'ran)                       ; => ran
(unless #t 'ran)                       ; => ()
(macroexpand '(unless cold (coat)))    ; => (if cold () (coat))

; variadic macro: `. body` captures the rest, `,@` splices it into a begin
(defmacro when (test . body)
  `(if ,test (begin ,@body) ()))

(when #t (display "hi") (newline))     ; prints: hi
(macroexpand '(when r (go) (stop)))    ; => (if r (begin (go) (stop)) ())
```

Macros are unhygienic, so a macro that introduces a binding should name it with
`gensym` to avoid capturing a caller's variable:

```lisp
(defmacro swap! (a b)
  (let ((g (gensym)))                  ; a fresh, uncollidable temp
    `(let ((,g ,a)) (set! ,a ,b) (set! ,b ,g))))

(def x 1) (def tmp 2)
(swap! x tmp)                          ; works even though a temp is involved
x                                      ; => 2
tmp                                    ; => 1
```

## HTTP client + server

`http.lisp` is a production-grade HTTP/1.1 client and server, written in risp on
top of the socket/bytes builtins. It is loaded into every interpreter, so the
`http-*` functions are available in the REPL, in scripts, and via `-e`.

### Client

```lisp
; A GET returns a response alist; the accessors read its parts.
(def r (http-get "http://example.com/"))
(http-status r)                 ; => 200
(http-reason r)                 ; => "OK"
(http-body r)                   ; => "<!doctype html>..."
(http-header r "content-type")  ; => "text/html; charset=UTF-8"  (case-insensitive)
(http-final-url r)              ; => the URL after any redirects

; POST / PUT send a body (default Content-Type: text/plain unless overridden).
(http-post "http://host/submit" "name=ada")
(http-put  "http://host/item/1" "{\"k\":1}")
(http-delete "http://host/item/1")
(http-head "http://host/")      ; body is always ""

; The low-level entry point takes a METHOD and an optional options alist.
(http-request "GET" "http://host/")
```

Every client call accepts an optional trailing **options alist** (all keys have
sane defaults):

| key             | default            | meaning                                            |
| --------------- | ------------------ | -------------------------------------------------- |
| `timeout`       | `30000`            | socket read/write timeout, in milliseconds         |
| `headers`       | `()`               | alist of extra request headers, e.g. `(("Accept" . "application/json"))` |
| `body`          | `""`               | request body string (`http-post`/`http-put` set this for you) |
| `max-redirects` | `5`                | redirects to follow (`0` = do not follow)          |
| `max-body`      | `33554432` (32 MiB)| reject/abort a response body larger than this      |
| `max-header`    | `65536` (64 KiB)   | reject a response header block larger than this    |

```lisp
; Example: a JSON GET with a short timeout and an Accept header.
(http-get "http://host/api"
  (list (cons 'timeout 2000)
        (cons 'headers (list (cons "Accept" "application/json")))))
```

The client follows `301/302/303/307/308` redirects (resolving relative
`Location`s with `resolve-url`): `301/302/303` switch to `GET` and drop the
body, while `307/308` preserve the method and body. Transport failures
(connection refused, timeout, an oversized response, too many redirects, a
malformed response with no header terminator) **raise a risp error**; catch them
with `error-guard`:

```lisp
(error-guard
  (lambda () (http-get "http://127.0.0.1:1/"))   ; refused
  (lambda (msg) (string-append "request failed: " msg)))
```

Body framing is handled automatically: `HEAD` and `1xx/204/304` carry no body,
`Transfer-Encoding: chunked` is decoded, a `Content-Length` is read exactly, and
otherwise the body is read to EOF — all capped by `max-body`.

Helpers: `(http-parse-url url)` returns
`((scheme . ...) (host . ...) (port . N) (path . ...) (query . ...))`;
`(resolve-url base location)` resolves a redirect target; and
`(query-string alist)` percent-encodes an alist into `k=v&k2=v2`.

```lisp
(http-parse-url "https://a.com:8443/p?q=1")
; => ((scheme . "https") (host . "a.com") (port . 8443) (path . "/p") (query . "q=1"))
(query-string (list (cons "a" "b c")))   ; => "a=b%20c"
```

### Server

The server is **single-threaded**: it serves one connection at a time and sends
`Connection: close` on every response (no keep-alive). A handler receives a
request alist `((method . ) (path . ) (query . ) (headers . ) (body . ))` and
returns **either** a string (→ `200 text/plain`) **or** a response alist
`((status . N) (headers . alist) (body . S))`.

```lisp
; Serve exactly one request, then return (handy for scripts and tests).
(http-serve-once 8080 (lambda (req) "hello"))

; Serve forever (blocks). Single-threaded, one connection at a time.
; Read request fields with http-method / http-path / http-query /
; http-request-header / http-request-body.
(http-serve 8080
  (lambda (req)
    (list (cons 'status 200)
          (cons 'headers (list (cons "Content-Type" "text/plain")))
          (cons 'body (string-append "you asked for " (http-path req))))))

; A router dispatches on method + EXACT path (no params in v1); 404 otherwise.
(http-serve 8080
  (make-router
    (list (list "GET"  "/"      (lambda (req) "home"))
          (list "GET"  "/about" (lambda (req) "about"))
          (list "POST" "/echo"  (lambda (req) (http-request-body req))))))
```

### HTTPS (`--features tls`)

`https://` URLs are plaintext-incompatible, so they require the optional TLS
feature, which pulls in a pure-Rust rustls/ring stack (no cmake/C toolchain):

```sh
cargo build --features tls
./target/debug/risp -e '(http-status (http-get "https://example.com/"))'   # => 200
```

Without `--features tls`, an `https://` request returns a clean runtime error
(`tls-connect: TLS not enabled`) rather than silently falling back to plaintext,
so the default build stays std-only and zero-dependency.

### Limits

- Single-threaded server: one connection at a time, no keep-alive, no TLS for
  the server side (the server is plaintext; `--features tls` is client-only).
- `make-router` matches the path **exactly** — no path parameters
  (`/users/:id`), wildcards, or trailing-slash normalization in v1.
- Redirect `Location` resolution does not normalize `.`/`..` path segments.

## Project layout

```
src/
  main.rs       CLI dispatch (REPL / file / -e)
  lib.rs        crate root and re-exports
  value.rs      the Value enum, Pair/Closure/Builtin, iterative Drop, equality, Display
  error.rs      the typed RispError model
  lexer.rs      source -> tokens (incl. ' ` , ,@ reader macros)
  parser.rs     tokens -> Value (the reader; cons cells + dotted pairs)
  env.rs        lexical environment / scope chain
  eval.rs       explicit-stack (CEK) evaluator + macro expansion
  specials.rs   special-form helpers: lambda/macro build, quasiquote, params
  prelude.lisp  risp-level stdlib loaded at startup (map / filter / fold)
  http.lisp     risp-level production HTTP/1.1 client + server (http-get/post/put/
                delete/head, http-serve / http-serve-once / make-router)
  bytecode.rs   Op set + compiled Function/closure types (VM fast path)
  compiler.rs   Value AST -> bytecode (lexical-addressed locals + globals)
  vm.rs         register-cached bytecode VM (run with `risp --vm FILE`)
  jit.rs        optional Cranelift JIT for integer fns (--features jit; `risp --jit FILE`)
  builtins.rs   the std-only core library
  interp.rs     the Interpreter facade
  repl.rs       interactive REPL
  runner.rs     file / string runner
tests/
  integration.rs  end-to-end tests
docs/
  building-http-in-risp.md         how the risp HTTP library is built
  devlog-production-hardening.md   the production-hardening dev log
```

## Limitations (by design, for v1)

- No bignums: integers are `i64` (arithmetic is checked — overflow is a typed
  error, not a silent wrap).
- Macros expand at eval time and are unhygienic by default — use `gensym` for
  capture-safe temporaries (there is no automatic `syntax-rules` hygiene or
  recursive `macroexpand-all`). There is also no `let*`/`letrec` (nest `let` for
  sequential scoping) or tail-positioned `define`-in-body.
- Reading, printing, structural comparison, reclamation, AND evaluation are all
  iterative — no Rust-stack overflow on arbitrarily long or deeply nested
  structures or expressions, including recursion routed through `map`/`filter`/
  `fold` (a deeply nested non-tail computation instead grows a heap continuation
  stack). The one remaining ordinary recursion is niche and source-bounded:
  quasiquote *template* nesting depth.
- Line-oriented error messages without byte spans or backtraces (a clean future
  extension point).

## License

MIT
