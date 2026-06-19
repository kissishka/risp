# Rust Learning Resources

A curated, de-duplicated list (~55 verified resources), weighted toward intermediate/advanced
and interpreter/VM/JIT material relevant to risp (a Lisp interpreter with a bytecode VM and
integer JIT).

## ⭐ Start here for risp specifically

These map most directly onto risp's bytecode-VM + integer-JIT architecture:

- **[Crafting Interpreters](https://craftinginterpreters.com/)** — *Free.* Part III builds `clox`, a bytecode VM with compiler, stack, constant table, and GC. The single closest match to risp's architecture — just port the C to Rust.
- **[Writing Interpreters in Rust: a Guide](https://rust-hosted-langs.github.io/book/)** — *Free.* Builds a bytecode VM **plus a custom allocator/GC in Rust**, for an s-expression language. On-target in your exact language.
- **[Create Your Own Lang with Rust](https://createlang.rs/)** — *Free.* Culminates in **JIT compilation via LLVM/`inkwell`** — the path to graduate risp's integer fast-path toward real native codegen.
- **[cranelift-jit-demo](https://github.com/bytecodealliance/cranelift-jit-demo)** — *Free.* Official Bytecode Alliance tutorial JIT (toy lang → machine code). The canonical alternative codegen backend to hand-rolled emission in `jit.rs`.
- **[The Rust Performance Book](https://nnethercote.github.io/perf-book/)** — *Free.* Nethercote's profiling/benchmarking/allocation-avoidance catalog — directly applicable to the VM dispatch loop.
- **[Rust for Rustaceans](https://nostarch.com/rust-rustaceans)** — *Paid.* Gjengset on traits, variance, unsafe, FFI, crate structure. Best single text for the intermediate→advanced jump and clean VM/JIT boundaries.
- **[The Little Book of Rust Macros](https://veykril.github.io/tlborm/)** — *Free.* `macro_rules!` deep dive — relevant to the `sum-of`/fusion layer and generating opcode boilerplate.
- **[Risp (in (Rust) (Lisp))](https://stopa.io/post/222)** — *Free.* The literal namesake — Norvig-style Lisp in Rust; sanity-check core evaluator design.

## Official & foundational

- **[The Rust Book](https://doc.rust-lang.org/book/)** — *Free.* The canonical intro (tracks 1.90+/2024 edition). Even for veterans, Ch. 4/10/15/19-20 pin down the exact mental model the ecosystem assumes.
- **[The Book — Brown interactive edition](https://rust-book.cs.brown.edu/)** — *Free.* Adds inline quizzes that expose ownership/borrow-checker misconceptions you didn't know you had.
- **[Rust by Example](https://doc.rust-lang.org/rust-by-example/)** — *Free.* Runnable annotated examples; a "show me the syntax" lookup.
- **[std library docs](https://doc.rust-lang.org/std/)** + **[docs.rs](https://docs.rs/)** — *Free.* Daily-driver API reference; lean on sidebar search and `[src]` links.
- **[The Rust Reference](https://doc.rust-lang.org/reference/)** — *Free.* What a construct *means*, not how to use it.
- **[The Cargo Book](https://doc.rust-lang.org/cargo/)** + **[rustc Book](https://doc.rust-lang.org/rustc/)** — *Free.* Workspaces/features/profiles, and `-C` codegen flags for tuning JIT/release builds.
- **[The Edition Guide](https://doc.rust-lang.org/edition-guide/)** + **[rustup Book](https://rust-lang.github.io/rustup/)** — *Free.* Edition migration; toolchain/components/cross-compile management.
- **[The Rust Playground](https://play.rust-lang.org/)** — *Free.* Browser compiler — switch to Release and view **ASM/LLVM-IR/MIR** output (handy for a JIT project).
- **[Async Book](https://rust-lang.github.io/async-book/)** / **[Embedded Book](https://doc.rust-lang.org/embedded-book/)** — *Free.* Only if risp grows async I/O or drops `std`.

## Books — free

- **[Comprehensive Rust](https://google.github.io/comprehensive-rust/)** (Google) — Dense practitioner course used to teach experienced engineers; full concurrency/async/`no_std`/unsafe coverage.
- **[Effective Rust](https://www.lurklurk.org/effective-rust/)** (Drysdale) — 35 *Effective C++*-style rules for idiomatic, robust Rust.
- **[Rust Atomics and Locks](https://marabos.nl/atomics/)** (Mara Bos) — *Advanced.* Definitive low-level concurrency/memory-model book (free online; [paid O'Reilly print](https://www.oreilly.com/library/view/rust-atomics-and/9781098119430/)).
- **[Rust Design Patterns](https://rust-unofficial.github.io/patterns/)** — Idioms/patterns/anti-patterns for ownership-aware architecture.
- **[Rust in Easy English](https://dhghomon.github.io/easy_rust/)** (MacLeod) — Low-friction refresher in deliberately simple English.

## Books — paid

- **[Programming Rust, 2nd ed.](https://www.oreilly.com/library/view/programming-rust-2nd/9781492052586/)** (O'Reilly) — Strongest all-rounder; rigorous systems desk reference.
- **[Rust in Action](https://www.manning.com/books/rust-in-action)** (McNamara) — Hands-on systems tour incl. a CPU emulator; pairs with the bytecode-interpreter mindset.
- **[Zero to Production in Rust](https://www.zero2prod.com/)** (Palmieri) — Production backend from scratch; testing + type-driven domain modeling.
- **[Command-Line Rust](https://www.oreilly.com/library/view/command-line-rust/9781098109424/)** (Youens-Clark) — Reimplement Unix tools with testing discipline.
- **[Hands-On Rust](https://pragprog.com/titles/hwrust/hands-on-rust/)** (Wolverson) — Learn by building a roguelike (ECS, state machines).
- **[Black Hat Rust](https://kerkour.com/black-hat-rust)** (Kerkour) — Applied offensive-security; non-trivial systems projects.

## Video & courses

- **[Crust of Rust](https://www.youtube.com/playlist?list=PLqbS7AVVErFiWDOAVrPt7aYmnuuOLYvOa)** (Gjengset) — *Free.* Live reimplementation of std internals + crate dissections. The gold standard for watching an expert reason through hard Rust.
- **[RustConf talks](https://www.youtube.com/channel/UCaYhcUwRBNscFNUKTjgPFiA)** + **[RustConf 2025 playlist](https://www.youtube.com/playlist?list=PL2b0df3jKKiRFEuVNk76ufXagOgEJ9sBZ)** — *Free.* Compiler internals, perf, language design.
- **[ZTM: Complete Rust](https://zerotomastery.io/courses/learn-rust/)** / **[Udemy 100 Projects](https://www.udemy.com/course/rust-programming-bootcamp/)** — *Paid.* Structured project-driven video if you prefer it over books.

## Practice, exercises & build-your-own

- **[100 Exercises To Learn Rust](https://rust-exercises.com/100-exercises/)** (Palmieri) — *Free.* Gold-standard structured drills: syntax → traits → error handling → concurrency.
- **[Exercism Rust track](https://exercism.org/tracks/rust)** — *Free.* ~99 TDD exercises with free human mentoring (the differentiator).
- **[Rust By Practice](https://practice.course.rs/)** — *Free.* Browser exercises graded up to "super hard": async, unsafe, optimization.
- **[Rust Quiz](https://github.com/dtolnay/rust-quiz)** (dtolnay) — *Free.* Hard "what does this print?" puzzles probing trait resolution & macro hygiene.
- **[Rustlings](https://github.com/rust-lang/rustlings)** — *Free.* Official compile-to-pass exercises (likely below your level; good for gap-filling).
- **[CodeCrafters — Build Your Own Interpreter](https://app.codecrafters.io/courses/interpreter/overview)** — Build a Lox interpreter in Rust; maps onto risp's scanner→parser→evaluator pipeline.
- **[CodeCrafters Rust track](https://app.codecrafters.io/tracks/rust)** — Build-your-own Redis/Git/SQLite/Shell with a hidden test suite gating each stage.
- **[build-your-own-x](https://github.com/codecrafters-io/build-your-own-x)** + **[awesome-compilers](https://github.com/aalhour/awesome-compilers)** — Curated indexes; filter for Rust interpreter/compiler entries.
- **[Advent of Code](https://adventofcode.com/)** — Pair with [maneatingape's <1s solutions](https://github.com/maneatingape/advent-of-code-rust) to study perf-idiomatic Rust. Plus [Codewars](https://www.codewars.com/) / [LeetCode](https://leetcode.com/) (both support Rust).

## Interpreters / compilers / VM / JIT in Rust

*(The risp-critical category — top 4 are in the shortlist above; these are the rest.)*

- **[tdp2110/crafting-interpreters-rs](https://github.com/tdp2110/crafting-interpreters-rs)** — Maintained Rust port of Lox (tree-walker **and** bytecode VM); reference for rendering `clox` idiomatically à la `vm.rs`.
- **[Writing An Interpreter / A Compiler In Go](https://interpreterbook.com/)** (Ball) — Same compile-AST→bytecode→stack-VM pipeline as risp; many [free Rust ports](https://github.com/chr4/writing_an_interpreter_in_rust).
- **[Building a Minimal JIT with Cranelift (2025)](https://tuttlem.github.io/2025/05/18/building-a-minimal-jit-compiler-in-rust-with-cranelift.html)** — Gentler companion to the Cranelift demo, relevant to extending `jit.rs`.
- **[Compiling Brainfuck: a Cranelift JIT](https://rodrigodd.github.io/2022/11/26/bf_compiler-part3.html)** — End-to-end interpreter→JIT progression with perf comparisons at each step.
- **[Build Your Own Lisp](https://www.buildyourownlisp.com/)** — Reader, S-expr eval, environments, builtins (in C); port the design ideas to `builtins.rs`.

## Advanced topic deep-dives

- **[The Rustonomicon](https://doc.rust-lang.org/nomicon/)** — Unsafe Rust: raw pointers, aliasing, `Send`/`Sync`, drop order. For fast value representation and GC/stack.
- **[Too Many Linked Lists](https://rust-unofficial.github.io/too-many-lists/)** — The exact borrow-checker-vs-graph-structures fight you hit modeling cons cells and environments.
- **[Learn Rust the Dangerous Way](https://cliffle.com/p/dangerust/)** (Biffle) — Optimized C → unsafe-then-safe-and-fast Rust; mindset for hot pointer-heavy interpreter code.
- **[The Tokio Tutorial](https://tokio.rs/tokio/tutorial)** — Async runtime; relevant if you build out `src/http.lisp` into an async REPL/server.

## Community & staying current

- **[This Week in Rust](https://this-week-in-rust.org/)** — Highest-leverage weekly newsletter across the whole ecosystem.
- **[The Rust Blog](https://blog.rust-lang.org/)** + **[Inside Rust](https://blog.rust-lang.org/inside-rust/)** — Releases, and in-progress compiler/language work.
- **[fasterthanli.me](https://fasterthanli.me/)** (Amos) — Long-form systems-level intuition: memory layout, performance.
- **[matklad](https://matklad.github.io/)** (rust-analyzer founder) — Parsing, IDE/compiler architecture; see his lexer & "Resilient LL Parsing" posts — unusually on-point for your lexer/parser.
- **[Baby Steps](https://smallcultfollowing.com/babysteps/)** (Matsakis) / **[without.boats](https://without.boats/)** — The deep "why" of the type system, lifetimes, async design.
- **[Rustacean Station](https://rustacean-station.org/)** podcast · **[No Boilerplate](https://www.youtube.com/@NoBoilerplate/videos)** YouTube — Low-effort ecosystem absorption.
