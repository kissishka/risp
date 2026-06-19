# risp HTTP — Quickstart

> ✅ **Shipped & verified green (2026-06-18).** This is the live, tested API — `cargo test` passes across the default and `--features tls` builds, including a live `https://example.com/` → `200` check.

risp ships an HTTP/1.1 client and server written in risp itself, on top of std-only socket builtins. Plaintext works in the default build; HTTPS needs `--features tls` (see §5).

A response is an **alist**; read it with the accessors `http-status`, `http-reason`, `http-body`, `http-header`, `http-final-url`. Requests take an optional trailing **options alist**: `timeout` (ms), `headers` (alist), `max-redirects`, `max-body` (bytes).

## 1. A simple GET

```lisp
(def resp (http-get "http://example.com/"))
(http-status resp)            ; => 200
(http-reason resp)            ; => "OK"
(http-body resp)              ; => "<!doctype html>…"
(http-header resp "content-type")   ; => "text/html; charset=UTF-8"  (case-insensitive)
```

## 2. GET with options (timeout + custom headers)

```lisp
(def opts
  (list (cons 'timeout 5000)                         ; 5s read/connect deadline
        (cons 'headers (list (cons "Accept" "application/json")
                             (cons "User-Agent" "risp/0.1")))))

(http-status (http-get "http://example.com/api" opts))
```

The options alist is optional — every example that omits it uses sane defaults.

## 3. POST a body

```lisp
(def resp (http-post "http://example.com/submit" "name=risp&v=1"))
(http-status resp)
```

`http-post` sets `Content-Length` automatically and defaults `Content-Type` to `text/plain`. Override it via the `headers` option:

```lisp
(http-post "http://example.com/submit" "{\"v\":1}"
           (list (cons 'headers (list (cons "Content-Type" "application/json")))))
```

`http-put` and `http-delete` follow the same shape; `http-head` returns headers with no body.

## 4. Error handling — failures as values

Network failures (timeout, connection-refused, response over `max-body`) **raise**. Wrap a call in `error-guard` to turn them into a value instead of aborting your program:

```lisp
(error-guard
  (lambda () (http-get "http://10.255.255.1/" (list (cons 'timeout 1000))))
  (lambda (err) (list (cons 'status 0) (cons 'error err))))   ; err is the message string
```

`error-guard` is risp's general try/catch — `(error-guard thunk handler)` runs `(thunk)`, and on any raised error calls `(handler message)`.

## 5. HTTPS

```lisp
(http-get "https://example.com/")
```

HTTPS requires a TLS-enabled build: `cargo build --features tls`. On a **default** (plaintext-only) build, an `https://` request fails with a clear, catchable error — `"tls-connect: TLS not enabled — rebuild with --features tls"` — not a crash:

```lisp
(error-guard
  (lambda () (http-get "https://example.com/"))
  (lambda (err) (display err) (newline) 'no-tls))
```

## 6. Redirects

Redirects (3xx) are followed **automatically** by default. `http-final-url` tells you where you ended up:

```lisp
(def resp (http-get "http://example.com/old"))   ; transparently follows 301/302/303/307/308
(http-final-url resp)                            ; => "http://example.com/new"
```

Bound or disable them with `max-redirects` (0 = don't follow, return the 3xx as-is):

```lisp
(http-get "http://example.com/old" (list (cons 'max-redirects 0)))
```

## 7. A server

One-shot (handy for scripts and tests) — the handler returns a body string, which is sent as `200 text/plain`:

```lisp
(http-serve-once 8080 (lambda (req) "hello"))
```

A routed, long-running server with `make-router` (dispatch on method + path, automatic **404** for no match):

```lisp
(def app
  (make-router
    (list
      (list "GET"  "/"        (lambda (req) "home"))
      (list "GET"  "/health"  (lambda (req) "ok"))
      (list "GET"  "/missing"
            (lambda (req)
              (list (cons 'status 404)                      ; full control: status…
                    (cons 'headers (list (cons "Content-Type" "text/plain")))   ; …headers…
                    (cons 'body "not found")))))))          ; …and body

(http-serve 8080 app)        ; accept-loop; one connection at a time (risp is single-threaded)
```

A handler may return either a **string** (→ `200 text/plain`) or a **response alist** (`status` / `headers` / `body`) for any status code. `req` is an alist with `method`, `path`, `query`, `headers`, and `body`.

## 8. Building query strings

```lisp
(query-string (list (cons "q" "risp lang") (cons "page" "2")))
; => "q=risp%20lang&page=2"

(string-append "http://example.com/search?"
               (query-string (list (cons "q" "a b"))))

(url-encode "a b/c")         ; => "a%20b%2Fc"   (RFC 3986 percent-encoding)
```

---

**Note on scope:** the server is single-threaded — it serves one connection at a time, and there's no keep-alive (every response sends `Connection: close`). For the design rationale and the full production-readiness matrix, see `devlog-production-hardening.md`.
