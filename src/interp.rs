//! The [`Interpreter`] facade: ties together the global environment, the
//! standard library, and `eval`. This is the embeddable, testable API shared by
//! the REPL and the file runner.

use crate::env::{self, Env};
use crate::error::RispResult;
use crate::eval;
use crate::value::Value;
use crate::{builtins, parser};

/// An interpreter instance owning a global environment pre-loaded with the
/// standard library.
pub struct Interpreter {
    /// The global (root) environment frame.
    pub global: Env,
}

impl Interpreter {
    /// Create a fresh interpreter with the standard library installed.
    pub fn new() -> Self {
        let global = env::new_global();
        builtins::install(&global);
        let interp = Interpreter { global };
        interp.load_prelude();
        interp
    }

    /// Load the risp-level standard library (`prelude.lisp`, then `http.lisp`)
    /// into the global environment. Both are fixed source, so a failure here is
    /// an interpreter-internal bug, not user input — hence the panic. Load order
    /// matters: `http.lisp` is built on the prelude's `fold`/`map`.
    fn load_prelude(&self) {
        const PRELUDE: &str = include_str!("prelude.lisp");
        self.run_source(PRELUDE)
            .expect("prelude.lisp must evaluate cleanly");
        const HTTP: &str = include_str!("http.lisp");
        self.run_source(HTTP)
            .expect("http.lisp must evaluate cleanly");
    }

    /// Parse and evaluate a single form from `src` (used by tests and `-e`).
    pub fn eval_str(&self, src: &str) -> RispResult {
        let form = parser::parse_one(src)?;
        eval::eval(&form, &self.global)
    }

    /// Evaluate an already-parsed `form` against the global environment.
    pub fn eval_form(&self, form: &Value) -> RispResult {
        eval::eval(form, &self.global)
    }

    /// Parse ALL top-level forms in `src`, evaluate them in order, and return
    /// the last value (used by the file runner). Fails fast on the first error.
    pub fn run_source(&self, src: &str) -> RispResult {
        let forms = parser::parse_all(src)?;
        let mut result = Value::Nil;
        for form in &forms {
            result = eval::eval(form, &self.global)?;
        }
        Ok(result)
    }
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}
