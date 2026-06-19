# risp docs

Documentation for risp's std-only HTTP toolkit — the story, the engineering notes, and how to use it.

**Status:** ✅ Complete & verified green (2026-06-18). v1 **and** the production hardening — client + server, optional HTTPS via `--features tls` — are done, with zero external dependencies on the default build.

## Read in this order

1. **[building-http-in-risp.md](building-http-in-risp.md)** — the narrative blog post: *why* HTTP in a zero-dependency Lisp was non-trivial, the design choices, and the war story (including the one-line lexer bug that made HTTP impossible until it was fixed). Start here for the "why."

2. **[devlog-production-hardening.md](devlog-production-hardening.md)** — the candid engineering dev-log: decisions and rejected alternatives, the production-readiness matrix, and the running verification log. Read this for the "how it was decided" and the current build status.

3. **[http-quickstart.md](http-quickstart.md)** — runnable risp examples for every common task (GET/POST, options, error handling, HTTPS, redirects, a routed server, query strings). Read this for the "how to use."

> The quickstart documents the **shipped, verified** API — `cargo test` is green across the default and `--features tls` builds.
