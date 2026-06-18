//! Lexical environment: the scope-chain backbone.
//!
//! An [`Env`] is a reference-counted, interior-mutable [`Environment`]. Each
//! frame holds its own bindings and an optional parent; lookup walks the chain
//! from local to global.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::error::RispError;
use crate::value::{Teardown, Value, dismantle};

/// A shared, mutable handle to an [`Environment`] frame.
pub type Env = Rc<RefCell<Environment>>;

/// A single lexical scope frame: its own bindings plus an optional parent.
#[derive(Debug)]
pub struct Environment {
    vars: HashMap<Rc<str>, Value>,
    parent: Option<Env>,
}

impl Environment {
    /// Move this frame's onward links (its parent and its bound values) out,
    /// leaving an empty frame. Used by the iterative teardown
    /// ([`crate::value::dismantle`]) so reclaiming a deep scope chain — or a deep
    /// chain of frame-capturing closures — never recurses the Rust stack.
    pub(crate) fn take_children(&mut self) -> (Option<Env>, Vec<Value>) {
        let parent = self.parent.take();
        let vals = std::mem::take(&mut self.vars).into_values().collect();
        (parent, vals)
    }
}

impl Drop for Environment {
    fn drop(&mut self) {
        // Fast path (the hot one): if we are NOT this frame's parent's last owner
        // and no bound value can hold a deep `Rc` graph, then ordinary field drop
        // recurses nowhere — let it happen, with no allocation. A call frame that
        // binds only atoms and shares its parent takes this path.
        let parent_unique = self
            .parent
            .as_ref()
            .is_some_and(|p| Rc::strong_count(p) == 1);
        let has_deep_value = self
            .vars
            .values()
            .any(|v| matches!(v, Value::Pair(_) | Value::Closure(_) | Value::Macro(_)));
        if !parent_unique && !has_deep_value {
            return;
        }

        // Slow path: this frame owns a (potentially deep) parent chain or holds a
        // value graph. Hand the onward links to the iterative teardown so nothing
        // can overflow the Rust stack.
        let (parent, vals) = self.take_children();
        let mut seed: Vec<Teardown> = Vec::with_capacity(vals.len() + 1);
        if let Some(p) = parent {
            seed.push(Teardown::Env(p));
        }
        seed.extend(vals.into_iter().map(Teardown::Val));
        dismantle(seed);
    }
}

/// Create a fresh global (root) environment with no parent.
pub fn new_global() -> Env {
    Rc::new(RefCell::new(Environment {
        vars: HashMap::new(),
        parent: None,
    }))
}

/// Create a child frame whose parent is `parent`.
pub fn child(parent: &Env) -> Env {
    Rc::new(RefCell::new(Environment {
        vars: HashMap::new(),
        parent: Some(parent.clone()),
    }))
}

/// Look up `name` starting at `env`, walking the parent chain ITERATIVELY so a
/// deep scope chain consumes constant Rust stack space.
pub fn lookup(env: &Env, name: &str) -> Option<Value> {
    let mut cursor = env.clone();
    loop {
        let next = {
            let frame = cursor.borrow();
            if let Some(v) = frame.vars.get(name) {
                return Some(v.clone());
            }
            frame.parent.clone()
        };
        match next {
            Some(parent) => cursor = parent,
            None => return None,
        }
    }
}

/// Mutate the NEAREST existing binding of `name`, walking the chain ITERATIVELY.
/// Returns [`RispError::UnboundSymbol`] if no such binding exists in scope.
pub fn assign(env: &Env, name: &str, val: Value) -> Result<(), RispError> {
    let mut cursor = env.clone();
    loop {
        let next = {
            let mut frame = cursor.borrow_mut();
            if let Some(slot) = frame.vars.get_mut(name) {
                *slot = val;
                return Ok(());
            }
            frame.parent.clone()
        };
        match next {
            Some(parent) => cursor = parent,
            None => return Err(RispError::UnboundSymbol(name.to_string())),
        }
    }
}

impl Environment {
    /// Look up `name`, searching this frame then walking up the parent chain
    /// iteratively (no recursion, so the Rust stack stays flat).
    pub fn get(&self, name: &str) -> Option<Value> {
        if let Some(v) = self.vars.get(name) {
            return Some(v.clone());
        }
        let mut cursor = self.parent.clone();
        while let Some(frame) = cursor {
            let next = {
                let f = frame.borrow();
                if let Some(v) = f.vars.get(name) {
                    return Some(v.clone());
                }
                f.parent.clone()
            };
            cursor = next;
        }
        None
    }

    /// Bind `name` to `val` in THIS frame (used by `def` and parameter binding).
    pub fn define(&mut self, name: Rc<str>, val: Value) {
        self.vars.insert(name, val);
    }

    /// Mutate the NEAREST existing binding of `name` (used by `set!`). Walks the
    /// parent chain iteratively. Returns [`RispError::UnboundSymbol`] if no such
    /// binding exists anywhere in scope.
    pub fn set(&mut self, name: &str, val: Value) -> Result<(), RispError> {
        if let Some(slot) = self.vars.get_mut(name) {
            *slot = val;
            return Ok(());
        }
        let mut cursor = self.parent.clone();
        while let Some(frame) = cursor {
            let next = {
                let mut f = frame.borrow_mut();
                if let Some(slot) = f.vars.get_mut(name) {
                    *slot = val;
                    return Ok(());
                }
                f.parent.clone()
            };
            cursor = next;
        }
        Err(RispError::UnboundSymbol(name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn define_and_get_same_frame() {
        let g = new_global();
        g.borrow_mut().define("x".into(), Value::Int(1));
        assert!(matches!(g.borrow().get("x"), Some(Value::Int(1))));
        assert!(g.borrow().get("missing").is_none());
    }

    #[test]
    fn get_walks_to_parent() {
        let g = new_global();
        g.borrow_mut().define("x".into(), Value::Int(10));
        let c = child(&g);
        assert!(matches!(c.borrow().get("x"), Some(Value::Int(10))));
    }

    #[test]
    fn child_shadows_without_mutating_parent() {
        let g = new_global();
        g.borrow_mut().define("x".into(), Value::Int(1));
        let c = child(&g);
        c.borrow_mut().define("x".into(), Value::Int(2));
        assert!(matches!(c.borrow().get("x"), Some(Value::Int(2))));
        assert!(matches!(g.borrow().get("x"), Some(Value::Int(1))));
    }

    #[test]
    fn set_mutates_nearest_existing() {
        let g = new_global();
        g.borrow_mut().define("x".into(), Value::Int(1));
        let c = child(&g);
        c.borrow_mut().set("x", Value::Int(99)).unwrap();
        assert!(matches!(g.borrow().get("x"), Some(Value::Int(99))));
    }

    #[test]
    fn set_unbound_errors() {
        let g = new_global();
        let err = g.borrow_mut().set("nope", Value::Int(1)).unwrap_err();
        assert!(matches!(err, RispError::UnboundSymbol(_)));
    }
}
