//! # risp
//!
//! A small, std-only Lisp interpreter in Rust.
//!
//! The pipeline is: `text -> lexer -> parser -> Value -> eval -> Value`.
//!
//! A single [`Value`] enum serves as BOTH the parsed AST and the runtime value
//! — homoiconicity made literal. Lists are classic cons cells ([`Value::Pair`]),
//! so `cons`/`car`/`cdr` are O(1) and dotted/improper pairs `(1 . 2)` are first
//! class; cloning a value stays O(1) (the cell is shared behind an `Rc`). A
//! hand-written iterative teardown reclaims arbitrarily long or deep `Rc` graphs
//! — list spines, `car` nests, and the scope chains captured by closures —
//! without overflowing the Rust stack. [`eval`] is an explicit-stack machine, so
//! neither deep tail recursion (constant space) nor a deeply nested non-tail
//! expression overflows the Rust stack — the continuation stack lives on the
//! heap. Macros (`defmacro` + quasiquote) expand over the same `Value` tree.
//!
//! ## Embedding
//!
//! ```
//! use risp::Interpreter;
//!
//! let interp = Interpreter::new();
//! let v = interp.eval_str("(+ 1 2 3)").unwrap();
//! assert_eq!(v.to_string(), "6");
//! ```

pub mod builtins;
pub mod bytecode;
pub mod compiler;
pub mod env;
pub mod error;
pub mod eval;
pub mod interp;
/// Optional Cranelift-backed native JIT for the integer subset. Compiled only
/// under `--features jit`; the default build is std-only with zero dependencies.
#[cfg(feature = "jit")]
pub mod jit;
pub mod lexer;
pub mod parser;
pub mod repl;
pub mod runner;
pub mod specials;
pub mod value;
pub mod vm;

pub use error::{RispError, RispResult};
pub use interp::Interpreter;
pub use value::Value;
