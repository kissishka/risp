# Building HTTP in a Zero-Dependency Lisp

*How a 300-line toy Lisp grew an HTTP/1.1 client and server without taking on a single dependency — and the years-old lexer bug that nearly made it impossible.*

It started with an innocent question:

> could the std http be built in this lisp?

The lisp in question is **risp**: a small, homoiconic, std-only Lisp interpreter written in Rust. The honest first answer was *no* — and not for one reason, but two independent ones. What follows is the story of turning that *no* into a working `http-get`, and then into something you could plausibly point at production.

## The first answer was no, twice over

Before writing a line of code, it's worth establishing why the question wasn't trivially "yes." HTTP is "just text over a socket," after all. But risp, as it stood, had neither the text-handling nor the socket.

risp's entire connection to the outside world was three builtins: `print`, `display`, and `newline`. That's it. No file I/O. No `read-line`. No sockets, no FFI to bind a C library, no process-spawn to shell out to `curl`. The interpreter could compute beautifully and tell you the answer, but it could not *reach* anything.

That's wall number one: **no transport.** You cannot speak HTTP if you cannot open a TCP connection, and there was no primitive — and no escape hatch — to open one.

Wall number two was subtler. Suppose you *had* a socket and bytes started arriving. risp's value system was integers, floats, strings, symbols, booleans, and cons cells. Strings were `Rc<str>` — immutable, and *opaque*. There was no `substring`, no `string-index`, no way to convert a string to bytes or back. You could print a string or compare two for equality, and that was the whole API. There were no byte buffers at all.

So even handed a populated socket, you couldn't have assembled a request line or taken a response apart. Two walls, each sufficient on its own to block HTTP. The feature wasn't missing; the *substrate* was.

## What risp is (and the charter that shaped everything)

risp is worth understanding because its design constraints drove every later decision.

It's **homoiconic by construction**: a single `Value` enum is simultaneously the parsed AST and the runtime value. Lists are classic cons cells (`Value::Pair`), so `cons`/`car`/`cdr` are O(1) and dotted pairs like `(1 . 2)` are first-class. Cloning a value is O(1) because the payload sits behind an `Rc`.

It runs on not one but **three execution engines**: a tree-walking evaluator, a register-cached bytecode VM, and an optional Cranelift JIT for integer functions. A recurring theme is *iterativeness* — reading, printing, equality, reclamation (`Drop`), and evaluation are all written with explicit heap work-stacks instead of recursion, so no amount of nesting overflows the Rust call stack.

And the thing that matters most for this story: risp is **std-only and zero-dependency** by charter. A default `cargo build` resolves *no* external crates. The one pre-existing exception — the Cranelift JIT — is quarantined behind a `--features jit` flag, so the shipped default artifact stays pure. The README brags about this three times. That charter is not a footnote; it's the single constraint that shapes the entire rest of this post.

## v1: the fewest primitives that work

The strategy that made HTTP tractable was a deliberately lazy one: **add the smallest possible Rust surface, and write the actual protocol in risp itself.**

The foundation was a new value type — an immutable byte buffer:

```rust
pub enum Value {
    // ... Nil, Bool, Int, Float, Str, Symbol, Pair, Builtin, Closure, Macro, Compiled ...

    /// An immutable byte buffer (`Rc<[u8]>` gives one indirection and O(1) clone).
    Bytes(Rc<[u8]>),
    /// A TCP socket handle (stream or listener), opaque and self-evaluating.
    Tcp(Rc<TcpKind>),
}

pub enum TcpKind {
    Stream(std::net::TcpStream),
    Listener(std::net::TcpListener),
}
```

`std::net` is part of `std`, so sockets cost zero dependencies — the charter survives intact.

Adding a variant to risp's central `Value` enum sounds scary across three engines, but it turns out to be a disciplined, finite edit. There are exactly **four places** in `value.rs` you must touch: the enum itself, `type_name`, the shallow-equality function `risp_eq`, and `write_atom` (the printer). Everything else is enforced by the compiler:

```rust
fn type_name(&self) -> &'static str {
    match self {
        // ...
        Value::Bytes(_) => "bytes",
        Value::Tcp(_) => "tcp",
    }
}
```

This is the underrated joy of exhaustive `match` in Rust. You don't have to *remember* where a new variant needs handling — you add it to the enum, run `cargo build`, and the exhaustiveness checker hands you a punch-list of every site across the tree-walker, the VM, the bytecode layer, and the JIT that now needs a decision. "Build to green" becomes a hard correctness gate, not a hope. (The iterative `Drop` needed no change at all: `Bytes` and `Tcp` hold no nested `Value`s, so the existing catch-all reclaims them as leaves.)

On top of `Bytes` went a minimal set of builtins: six sockets (`tcp-connect`, `tcp-read`, `tcp-write`, `tcp-close`, `tcp-listen`, `tcp-accept`), a handful of bytes operations (`bytes-ref`, `subbytes`, `bytes-concat`, `bytes-index`, `bytes->string`, `string->bytes`), and the string operations a parser actually needs (`substring`, `string-index`, `string->number`, `string-downcase`). Around twenty functions, all plain `fn(&[Value]) -> RispResult`.

Then the actual HTTP — request framing, status-line parsing, header alists, **Content-Length and chunked transfer decoding** — was written *in risp*, in a file called `http.lisp` that's `include_str!`'d and evaluated at interpreter startup right after the prelude:

```rust
const PRELUDE: &str = include_str!("prelude.lisp");
self.run_source(PRELUDE).expect("prelude.lisp must evaluate cleanly");
const HTTP: &str = include_str!("http.lisp");
self.run_source(HTTP).expect("http.lisp must evaluate cleanly");
```

A GET request is, satisfyingly, just string concatenation and a socket write:

```lisp
(def http-get
  (lambda (url)
    (let ((parsed (http-parse-url url)))
      (let ((host (car parsed))
            (port (car (cdr parsed)))
            (path (car (cdr (cdr parsed)))))
        (let ((req (string-append
                     "GET " path " HTTP/1.1\r\n"
                     "Host: " host "\r\n"
                     "Connection: close\r\n"
                     "\r\n")))
          (http--request host port req))))))
```

The payoff of this split: the Rust side stays tiny and auditable, and the genuinely fiddly logic — chunked decoding, case-folded header lookup, the read-until-delimiter loop — lives in a high-level language where it's easy to read and change. Laziness as a design principle: every line of protocol logic kept *out* of Rust is a line that doesn't need a recompile to fix.

## The war story: a feature that exposed a years-old bug

Here's where it got interesting. HTTP is defined in terms of CRLF — `\r\n` — line endings. The request above is full of them. And the round-trip test *failed*. The canned test server, reading the request risp sent, saw a request line ending in `1.1r\n` instead of `1.1\r\n`.

The carriage return was gone. Not mangled — *gone*, replaced by a literal `r`.

The culprit was in the lexer, in the string-escape handling. risp recognized `\n`, `\t`, `\\`, and `\"` in string literals — but not `\r`. An unrecognized escape fell through to pushing the literal character, so `"\r"` lexed to the single character `r`. This bug had presumably existed since the lexer was first written. Nobody noticed, because until you're speaking a CRLF-framed wire protocol, *who types `\r` into a string?* The HTTP work was simply the first code that needed it, and the absence of one match arm meant risp could not emit a carriage return at all — which means HTTP was, strictly, impossible before this fix.

The fix was one line:

```rust
Some('n') => s.push('\n'),
Some('r') => s.push('\r'),   // <-- the entire bug fix
Some('t') => s.push('\t'),
```

It's a tidy parable. A new feature rarely just *adds* surface area; it *exercises* existing surface area in new combinations, and that's where the dormant bugs are. A round-trip integration test caught in seconds what no unit test had thought to assert in years.

## Testing without the network

A networking library that can only be tested against the live internet is a flaky library. The goal was **hermetic** tests — no external hosts, deterministic, safe in CI.

For the **client**, that's straightforward: spin up a canned server on a background `std::thread`, bound to `127.0.0.1:0` so the OS hands you a free port, have it accept one connection and write a fixed `HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello`, then drive risp's `http-get` against it and assert on the parsed status and body.

The **server** is the harder direction, and it runs straight into risp being single-threaded. You can't have risp's `http-serve-once` block on `accept` while *also* driving a client from the same interpreter. The trick used: pick a free port by binding a probe listener and immediately dropping it, spawn a Rust-thread client that connects **with retry** (looping briefly until the connect succeeds), and let risp bind that same port and serve. The retry-connect loop closes the tiny race between dropping the probe and risp re-binding. It's a small, robust pattern that keeps the whole thing single-interpreter and deterministic.

v1 landed here: a std-only, zero-dependency, plaintext HTTP/1.1 **client and server**, written mostly in risp, verified green — full build, three hermetic tests, and live smoke checks. The honest answer to the opening question had become *yes*.

## Production means HTTPS, and HTTPS breaks the charter

Then the bar moved: make it *production-ready*. And production HTTP, in practice, means **HTTPS**. Almost nothing on the public internet answers on plaintext port 80 anymore.

This is the genuinely interesting architectural decision of the whole project, because TLS is **not in Rust's `std`**. There is no `std::tls`. Supporting HTTPS *requires* pulling in a crate — rustls, most likely — and that collides head-on with the zero-dependency charter that defines the project. You cannot have both "no dependencies" and "talks to the modern web." Something has to give.

The resolution was already sitting in the codebase as precedent: the Cranelift JIT. risp had *already* solved "how do we offer a heavyweight, dependency-bearing capability without compromising the pure default build" — you put it behind a feature flag. So TLS gets the exact same treatment:

```toml
[features]
default = []
jit = ["dep:cranelift", "dep:cranelift-jit", "dep:cranelift-module", "dep:cranelift-native"]
tls = ["dep:rustls", "dep:webpki-roots"]
```

A default `cargo build` still resolves zero dependencies and is still plaintext-only. `cargo build --features tls` opts into rustls and unlocks `https://`. The charter isn't bent or broken — it's *preserved*, and HTTPS becomes a deliberate, documented opt-in for builds that want it. The socket handle grows a third, `#[cfg(feature = "tls")]`-gated variant for a rustls stream, and the rest of the HTTP library is blind to which kind of stream it's writing to.

This is the kind of decision worth slowing down for. It's not a coding problem; it's a values problem — purity versus reach — and the right move was to find the existing pattern in the codebase that had already made the trade gracefully, and follow it.

## The rest of the hardening (landed)

Alongside TLS, the production pass added the things that separate a demo from a library — all of it now landed and **verified green**:

- **Timeouts.** The single biggest production gap in the v1 client: with blocking sockets and no deadlines, one slow or malicious server hangs the entire interpreter *forever*. The hardening adds connect, read, and write timeouts so a stalled peer fails fast instead of wedging the process.
- **O(n²) → O(n) reads.** The v1 risp read loops re-concatenated the entire accumulated buffer on every 4 KB chunk to scan for a delimiter — fine for header-sized data, quadratic for large bodies. The fix moves the hot read-until-delimiter and read-exact loops into Rust primitives that scan only newly-arrived bytes.
- **Size caps** on response bodies and headers, so a hostile server can't drive the client into unbounded memory.
- **Redirect following** for the 3xx family, with a bounded hop count and loop detection.
- **Error handling as a builtin, not a special form.** This one has a nice design wrinkle. risp had no `try`/`catch`. Adding one as a *special form* would mean surgery on the explicit-stack evaluator — teaching the continuation machine how to unwind. But it isn't necessary: error-catching can be a plain builtin that re-enters the evaluator and inspects the `Result`:

```rust
// try/catch without touching the CEK machine:
// (error-guard thunk handler) — run (thunk); on a raised error, call (handler msg).
match eval::apply(&thunk, &[]) {
    Ok(v)  => Ok(v),
    Err(e) => eval::apply(&handler, &[Value::Str(e.to_string().into())]),
}
```

Because builtins are shared across the tree-walker and the VM, one small function gives every engine recoverable errors — no new keyword, no evaluator changes. The same "fewest primitives, leverage what's there" instinct that put the HTTP protocol in `http.lisp` puts error handling in a thirty-line builtin. Both the client and the server were hardened on top of these.

And it landed. A default `cargo build` still pulls in zero dependencies; the test matrix is green across both the default and `--features tls` builds — 75 integration tests (up from 61), plus the lib, VM, and doctests, zero failures, clippy clean. The proof point that matters isn't a mock — it's a real request to the open internet:

```lisp
(http-status (http-get "https://example.com/"))   ; => 200
```

Plaintext on a zero-dependency default build; HTTPS the moment you add `--features tls`. Production HTTP — client and server — done.

## Closing the loop

There's a throughline here worth naming. Every step was governed by one question: *what's the smallest thing that genuinely needs to exist in Rust?* Byte buffers and sockets had to — there's no way to fake a transport. CRLF support had to (and revealed a latent bug in the process). TLS had to, but only behind a flag, because the charter is itself a feature. Everything above that line — request building, header parsing, chunked decoding, routing, redirects — could live in risp, where it's a few lines of readable Lisp instead of a recompile.

A toy Lisp that a week ago could only `print` to stdout now connects, requests, parses, serves, and — with one feature flag — encrypts. And it does it while a plain `cargo build` still pulls in exactly nothing. The most interesting engineering wasn't the HTTP. It was deciding, over and over, what *didn't* need to be built.
