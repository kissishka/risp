# Dev-log — HTTP production-hardening pass

**Date:** 2026-06-18
**Status:** ✅ **COMPLETE & verified GREEN (2026-06-18).** Both passes landed and were independently verified — **Pass A** (Rust foundation) and **Pass B** (the production `http.lisp` rewrite + full test suite). The production HTTP solution — client + server, optional HTTPS via `--features tls`, zero external deps on the default build — is done. Full results in §6.

These are the raw working notes behind the polished write-up. More granular, more candid, present-tense.

---

## 1. Goal & the two decisions

Bar moved from "works" to "production-ready." Two forks were genuinely the user's call, so they were asked explicitly rather than defaulted:

- **TLS:** ship HTTPS via a `--features tls` flag, **mirroring the existing `--features jit`**. Default `cargo build` stays std-only / zero-dep; production builds opt in. This is the whole-project tension in one decision — "no dependencies" vs "talks to the modern web" — resolved by precedent already in the tree (the Cranelift JIT is gated the same way). Not bending the charter; *preserving* it.
- **Scope:** harden **both** client and server.

Ceiling surfaced and acknowledged up front: **risp is single-threaded**, so any server handles one connection at a time. That's a hard limit of the interpreter, not something this pass fixes. The client is the realistic production artifact; the server is "real, but serial."

Everything that isn't a fork (timeouts, robust errors, size caps, redirects, killing the O(n²)) is just being built — no need to ask.

## 2. TLS plumbing (Pass A)

- **`Value::Tcp(Rc<TcpKind>)` → `Value::Tcp(Rc<RefCell<TcpKind>>)`.** Why: rustls's `StreamOwned` needs `&mut self` for I/O. Plain `TcpStream` is happy through `&TcpStream`, but a uniform handle has to carry interior mutability for the TLS case. So the whole handle moves to `RefCell`, and every socket builtin switches to `borrow_mut()`. Small ripple, touches each `tcp-*` fn.
- **cfg-gated third variant:**
  ```rust
  pub enum TcpKind {
      Stream(std::net::TcpStream),
      Listener(std::net::TcpListener),
      #[cfg(feature = "tls")]
      Tls(Box<rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>>),
  }
  ```
  Boxed to keep the variant from bloating `Value`. Because it's `#[cfg]`-gated, the non-tls build literally doesn't have the variant — matches stay exhaustive without a `Tls` arm. (Have to confirm both cfgs compile.)
- **rustls 0.23, `default-features = false`, features `["ring","std","tls12","logging"]`.** Why turn defaults off: rustls 0.23 defaults to the **aws-lc-rs** crypto provider, which drags in a C/cmake build toolchain. The **ring** provider is pure-enough and portable (no cmake). Build the `ClientConfig` with `builder_with_provider(rustls::crypto::ring::default_provider().into())` — verify exact 0.23 builder calls against docs, the builder API has churned across versions.
- **`webpki-roots` 0.26** for the trust store (bundled Mozilla roots → no OS cert dependency, no `rustls-native-certs`).
- **`tls-connect` is registered even when the feature is OFF.** In that build it returns a clean runtime error: `"tls-connect: TLS not enabled — rebuild with --features tls"`. Why it matters: Pass B routes `https://` URLs to `tls-connect`. If the symbol simply didn't exist, an `https://` request on a default build would blow up with an *unbound symbol*; instead it fails with a message that tells you exactly what to do.

## 3. New builtins (Pass A)

Each is a plain `fn(&[Value]) -> RispResult`, shared across the tree-walker and the VM:

- **`(tcp-connect host port)`** — now resolves via `ToSocketAddrs` and uses `connect_timeout(30s)` over the resolved addrs. Why: a blocking `connect` to a black-hole IP hangs for minutes. 30s default ceiling.
- **`(tls-connect host port)`** — TCP-connect, then wrap in a rustls client stream (SNI = host, webpki-roots trust). cfg-gated as above.
- **`(tcp-set-timeout sock millis)`** — set read **and** write timeout (`0` = none) on the underlying `TcpStream` (for TLS, `t.sock`). Why: *the* #1 production gap. Without a deadline a slow/malicious server wedges the whole interpreter forever.
- **`(tcp-local-port sock)`** — `local_addr().port()`. Why: bind port 0, then learn the OS-assigned port — needed for ephemeral server binds and race-free tests.
- **`(tcp-read-until sock delim max)`** — loop `read` into a growing `Vec<u8>` until `delim` (Bytes or String) appears, or the buffer would exceed `max` (→ error), or EOF. **This is the O(n²)→O(n) fix.** The v1 risp loop re-concatenated *all* chunks every iteration just to scan for `\r\n\r\n`. Moving it into Rust lets it scan only the **newly-read region** each time: track a search-start offset and back it up by `delim.len()-1` so a delimiter straddling a read boundary is still found. Linear, single buffer.
- **`(tcp-read-exact sock n)`** — read exactly `n` bytes (or short on EOF). The body-read counterpart; no re-scanning, just fill to a count.
- **`(url-encode s)` / `(url-decode s)`** — RFC 3986 percent-coding over UTF-8 bytes; unreserved `A-Za-z0-9-._~` pass through. Production hygiene for paths/queries.
- **`(error-guard thunk handler)`** — risp's try/catch. See next section.

## 4. Design insight worth recording: try/catch as a *builtin*

risp had no error handling — a raised error aborts the program. Production HTTP can't let a network blip kill the host program. The obvious route is a new **special form** (`try`/`catch`), but that means surgery on the **explicit-stack (CEK) evaluator** — teaching the continuation machine how to unwind a partial computation. Real work, real risk, and it'd have to be done twice (tree-walker *and* the bytecode VM).

It isn't necessary. Error-catching drops out of a plain builtin that re-enters the evaluator and inspects the `Result`:

```rust
// (error-guard thunk handler): run (thunk); on a raised error, call (handler msg).
match eval::apply(&thunk, &[]) {
    Ok(v)  => Ok(v),
    Err(e) => eval::apply(&handler, &[Value::Str(e.to_string().into())]),
}
```

Why this is the lazy-correct call:
- **Zero evaluator changes.** No new keyword, no continuation surgery, no CEK invariants to preserve.
- **Free across engines.** Builtins are shared, so the tree-walker and the VM both get recoverable errors from one ~30-line function.
- **Composable in risp.** The whole HTTP layer can wrap risky operations in `error-guard` to turn raised network failures into values (e.g. result alists) — without the language growing exceptions.

Same instinct that put the HTTP protocol in `http.lisp` instead of Rust: add the *smallest* primitive, express the rest on top of it.

## 5. Testing approach (Pass A)

- **Hermetic TLS plumbing test** — `#[cfg(all(test, feature = "tls"))]`, and it has to live as an **in-crate unit test** (not `tests/integration.rs`). Why in-crate: integration tests are a separate crate and can only touch the public API; to drive a TLS `Value::Tcp` you need to construct one with a **test** root store that trusts a self-signed cert, which means reaching internals. The test stands up a rustls server on a thread and pushes bytes through the *actual* `tcp-write`/`tcp-read` builtins over the Tls variant — proving the read/write dispatch works end-to-end, no network.
- **Baked static cert, not `rcgen`.** Tempting to generate the test cert at runtime with `rcgen`, but dev-dependencies **aren't feature-gateable** — adding `rcgen` would pull it into the *default* `cargo test` dependency graph, polluting the zero-dep story even for plaintext builds. So the cert+key are **static PEM constants** (generated once with `openssl`, long validity, ponytail-commented as a baked test fixture). No dep, hermetic.
- **Other Pass A tests:** `error-guard` (catches a raised `(error ...)`, passes through a normal value); `url-encode`/`url-decode` round-trip; `tcp-read-until` + `tcp-read-exact` against a thread server; `tcp-read-until` over-`max` → errors; `tcp-set-timeout` makes a read on a silent server fail fast (~200ms); `tcp-local-port` nonzero.
- **`#[cfg(feature="tls")] #[ignore]` live check** — `tls_connect_live` hits `example.com:443`, asserts the response starts with `HTTP/`. Ignored by default (network-dependent), run with `--ignored`.

## 6. Verification log

### Pass A — verified GREEN (2026-06-18)

Every open question from the previous round, resolved with real, independently-verified results:

- [x] `cargo build --features tls` compiles cleanly with the **ring** provider — **no** aws-lc-rs / cmake crept in.
- [x] `cargo build` (no features) still resolves **zero** deps — `cargo tree` shows `risp v0.1.0` standing alone. Charter intact.
- [x] Engine match-arm fallout from the `Rc<TcpKind>` → `Rc<RefCell<TcpKind>>` migration — **none**; all three engines build and pass untouched (`Tcp` stayed one variant).
- [x] Existing HTTP tests still pass after the RefCell change (folded into integration's 61).
- [x] Hermetic baked-cert TLS plumbing test passes — `tls_read_write_dispatch_hermetic` **ok**.
- [x] rustls 0.23 builder calls correct — see the API note below.
- [x] `clippy` clean on **both** `--features tls` and default — **0 warnings**.
- [x] Timeout test fast *and* deterministic — no flaky hang.

**Verified results, in three bullets:**

- **Zero-dep default intact:** `cargo tree` = `risp v0.1.0` alone; `cargo build`, `--features tls`, `--features jit` all `Finished`.
- **Tests, default:** lib **48** · integration **61** · vm **14** · doctest **1** — 0 failed. **`--features tls`:** lib **49** (hermetic `tls_read_write_dispatch_hermetic` **ok**; `tls_connect_live` ignored) · integration **61** · vm **14** — 0 failed.
- **clippy** default & tls: **0 warnings**. **Live `tls_connect_live`** (run with `--ignored`): **passed** — real `example.com:443` handshake, reply starts with `HTTP/`.

**rustls 0.23 API note (the predicted API-drift risk, now resolved):** `builder_with_provider(...)` returns the builder **directly** (no `?`); only `with_safe_default_protocol_versions()` returns a `Result`; **no** `CryptoProvider::install_default()` call is needed. That was the one spot flagged as most likely to surprise — it did differ from older snippets, and this is the shape that compiled.

### Pass B — verified GREEN (2026-06-18)

Production solution complete. Every item confirmed against the independent verification matrix:

- [x] **Client:** redirect-follow + redirect-limit, timeout, HEAD-no-body, 204 / size-cap, malformed-response, connect-refused, chunked-decode, POST-echo — all tested. **`https://` round-trips:** live `https_get_live` ok, and `(http-status (http-get "https://example.com/"))` → **200**.
- [x] **Server:** string-handler, alist-handler (custom status/headers), router-dispatch, and POST-echo — all tested.
- [x] **Full test matrix green** — default: lib **48** · integration **75** (+14 production tests over the prior 61) · vm **14** · doctest **1**, 0 failed. `--features tls`: lib **49** (hermetic `tls_read_write_dispatch_hermetic` ok) · integration **75** · vm 14 · doctest 1, 0 failed.
- [x] **README** updated.
- [x] **Zero-dep default STILL intact** — `cargo tree` = `risp v0.1.0` alone; `cargo build`, `--features tls`, `--features jit` all Finished.
- [x] `clippy` clean on both configs — **0 warnings**.

Live network: `tls_connect_live` ok, `https_get_live` ok.

*Candor note:* Pass B's executor hit a watchdog stall during final test capture, but its own log ended `FINALDONE exit=0` and the independent verification matrix above confirms green — the stall was in the reporting tail, not the build.

## 7. Pass B preview (the `http.lisp` rewrite)

Once the Rust foundation is green, Pass B rewrites the risp library into a production client + server on top of the new primitives:

- **Client:** redirect following (3xx, bounded hop count + loop detection, 303→GET semantics, 307/308 preserve method+body); full method set (GET/POST/PUT/DELETE/PATCH/HEAD); per-request timeout + size caps wired through; **no-body responses** correctly detected for HEAD and 204/304/1xx (else the reader hangs waiting for a body that never comes); `https://` routed to `tls-connect` with default port 443; errors-as-values option via `error-guard`.
- **Server:** an **accept-loop** (`http-serve`) instead of one-shot, each connection wrapped in `error-guard` so one bad client can't kill the loop; a small **router** (method+path → handler, 404 default); handlers return either a string (→ 200 text/plain) or a `((status . N) (headers . ...) (body . S))` alist for real status/header control; request **body** parsing (Content-Length/chunked) so handlers can read POSTs; per-connection read timeout (slowloris guard) and request size cap.
- Comprehensive integration tests for all of the above, plus the hermetic TLS path under `--features tls`.

The single-threaded ceiling stays — `http-serve` is honestly serial. Noted, not hidden.

## 8. Alternatives considered & rejected

The real forks in this work, and why each went the way it did. (Candid: most of these had a tempting "easier-looking" option that was wrong on a second look.)

| Decision | Chose | Over | Why |
|---|---|---|---|
| Bytes representation | Immutable `Rc<[u8]>` | Mutable growable buffer | Language consistency — risp's data is immutable; a mutable buffer would be the lone mutable heap object in the value system. The reason you'd *want* mutability (O(n) accumulation instead of O(n²) re-concat) was recovered a different way: the Rust `tcp-read-until` / `tcp-read-exact` primitives do the accumulation in one `Vec<u8>`. So immutability costs nothing in perf and keeps the language honest. |
| try/catch | A **builtin**, `error-guard`, re-entering `eval::apply` | A new **special form** on the explicit-stack (CEK) evaluator | Blast radius. A special form means teaching the continuation machine to unwind a partial computation — and doing it twice (tree-walker + VM). The builtin is ~30 lines, touches no evaluator invariants, needs no new keyword, and works in both engines for free because builtins are shared. |
| rustls crypto provider | `ring` (`default-features = false`) | The default `aws-lc-rs` | aws-lc-rs drags in a cmake/C build toolchain. `ring` keeps `cargo build --features tls` portable and toolchain-light. |
| Hermetic TLS test cert | Baked **static PEM** constants | An `rcgen` dev-dependency generating it at runtime | Dev-dependencies **can't be feature-gated** — adding `rcgen` would pull it into the *default* `cargo test` dependency graph, polluting the zero-dep story even for plaintext-only builds. Baking a long-validity self-signed cert as string constants keeps the default test build dependency-free. |
| TLS strategy | `--features tls` flag | Always-on rustls **/** plaintext-only forever | The flag preserves the zero-dep default and mirrors the existing `--features jit` precedent. Always-on breaks the charter outright; plaintext-only can't reach the modern (HTTPS) web. The flag is the only option that keeps *both* properties. |
| `tls-connect` when feature is OFF | **Registered**, returns a clean runtime error | Not registered at all | Pass B routes `https://` to `tls-connect`. If the symbol didn't exist, an `https://` request on a default build would fail with an *unbound symbol*; registered, it fails with `"TLS not enabled — rebuild with --features tls"` — a message that tells you the fix. |

## 9. Production-readiness matrix

Concern → approach → where it lands → status. Everything below is **done & verified green** (2026-06-18); the two non-goals are deliberate.

| Concern | Approach | Lands in | Status |
|---|---|---|---|
| Connect timeout | `tcp-connect` resolves + `connect_timeout(30s)` | Pass A | ✅ done |
| Read/write timeout | `tcp-set-timeout` (both deadlines; `0` = none) | Pass A primitive · wired per-request/conn in Pass B | ✅ done |
| TLS / HTTPS | rustls behind `--features tls`; `tls-connect` | Pass A plumbing · `https://` wiring Pass B | ✅ done |
| Response size cap (OOM) | `max` arg on `tcp-read-until` + client cap on Content-Length/chunked | Pass A primitive · enforced Pass B | ✅ done |
| Redirect following | 3xx, bounded hops, loop detection, 303→GET / 307-308 preserve | Pass B | ✅ done |
| Error handling | errors-as-values via `error-guard` (no aborts on network blips) | Pass A primitive · used by client+server Pass B | ✅ done |
| Slowloris / per-conn read timeout (server) | `tcp-set-timeout` on each accepted connection | Pass A primitive · applied in serve-loop Pass B | ✅ done |
| Request-size cap (server) | `tcp-read-until` `max` on the request head + body cap | Pass A primitive · enforced Pass B | ✅ done |
| Concurrency | **Single-threaded — one connection at a time** | — | **hard ceiling, by design** (interpreter limit; not addressed) |
| Keep-alive | Not implemented — every request/response sends `Connection: close` | — | **deliberate non-goal** (this pass) |
| HTTP no-body edges | Detect HEAD / 204 / 304 / 1xx → don't read a body (else the reader hangs) | Pass B | ✅ done |

Two honest "no"s in that table — single-threaded concurrency and keep-alive — are *design choices*, not oversights. The single-thread limit is the interpreter's; keep-alive is deferred because `Connection: close` is correct, just not optimal.
