//! The reader: `Vec<Token>` -> [`Value`]. Because the output IS [`Value`], there
//! is no separate AST type.
//!
//! Besides ordinary lists, the reader understands dotted pairs `(a . b)` /
//! `(a b . rest)` and the reader-macro sugar `'x`, `` `x ``, `,x`, `,@x`, which
//! expand to `(quote x)`, `(quasiquote x)`, `(unquote x)`, and
//! `(unquote-splicing x)` respectively.
//!
//! Reading is ITERATIVE: an explicit stack of open-list frames replaces
//! recursive descent, so arbitrarily deep nesting in the source — `((((…))))` —
//! cannot overflow the Rust stack.

use std::rc::Rc;

use crate::error::{RispError, RispResult};
use crate::lexer::{Token, tokenize};
use crate::value::Value;

/// A cursor over a token slice.
struct Parser<'a> {
    toks: &'a [Token],
    pos: usize,
}

/// One open `(...)` while reading: the elements gathered so far, the
/// reader-macro wrappers captured when it was opened (applied when it closes),
/// and the dotted-tail state.
struct Frame {
    items: Vec<Value>,
    wrappers: Vec<Rc<str>>,
    seen_dot: bool,
    tail: Option<Value>,
}

/// Parse ALL top-level forms in `src` (file mode).
pub fn parse_all(src: &str) -> Result<Vec<Value>, RispError> {
    let toks = tokenize(src)?;
    let mut parser = Parser {
        toks: &toks,
        pos: 0,
    };
    let mut forms = Vec::new();
    while parser.pos < parser.toks.len() {
        forms.push(parser.read_form()?);
    }
    Ok(forms)
}

/// Parse exactly ONE top-level form (REPL mode).
///
/// Surfaces [`RispError::UnexpectedEof`] on incomplete input (so the REPL can
/// request another line). Trailing tokens after the first complete form are
/// ignored — callers that need strictness can use [`parse_all`].
pub fn parse_one(src: &str) -> RispResult {
    let toks = tokenize(src)?;
    let mut parser = Parser {
        toks: &toks,
        pos: 0,
    };
    if parser.pos >= parser.toks.len() {
        return Err(RispError::UnexpectedEof);
    }
    parser.read_form()
}

/// The outcome of parsing as many complete forms as possible from a buffer.
///
/// Used by the REPL so it can evaluate every complete form a user typed (or
/// pasted) on one line while keeping any trailing, not-yet-closed form for the
/// next continuation line.
#[derive(Debug)]
pub enum Prefix {
    /// The buffer held no tokens at all (blank / whitespace / comment-only).
    Empty,
    /// All tokens parsed into complete forms with nothing left over.
    Complete(Vec<Value>),
    /// One or more complete forms parsed, but the buffer ends mid-form (an
    /// open paren or trailing quote): the REPL should keep buffering.
    Incomplete(Vec<Value>),
}

/// Parse every complete top-level form in `src`, reporting whether the tail is
/// an incomplete (still-open) form. Genuine parse errors (e.g. a stray `)`)
/// propagate so the caller can report and reset.
pub fn parse_prefix(src: &str) -> Result<Prefix, RispError> {
    let toks = tokenize(src)?;
    if toks.is_empty() {
        return Ok(Prefix::Empty);
    }
    let mut parser = Parser {
        toks: &toks,
        pos: 0,
    };
    let mut forms = Vec::new();
    while parser.pos < parser.toks.len() {
        match parser.read_form() {
            Ok(form) => forms.push(form),
            // A truncated final form: everything before it is still valid.
            Err(RispError::UnexpectedEof) => return Ok(Prefix::Incomplete(forms)),
            Err(e) => return Err(e),
        }
    }
    Ok(Prefix::Complete(forms))
}

impl Parser<'_> {
    fn next(&mut self) -> Option<&Token> {
        let t = self.toks.get(self.pos);
        if t.is_some() {
            self.pos += 1;
        }
        t
    }

    /// Read exactly ONE complete form, ITERATIVELY.
    ///
    /// An explicit `frames` stack stands in for recursion: `(` pushes a frame,
    /// `)` pops one (and the completed list becomes an element of its parent, or
    /// the result if it was top level). Prefix reader macros accumulate in
    /// `pending` and wrap the next completed form. Because nothing recurses, a
    /// source nesting depth of millions reads in constant Rust stack.
    fn read_form(&mut self) -> RispResult {
        let mut frames: Vec<Frame> = Vec::new();
        let mut pending: Vec<Rc<str>> = Vec::new();

        loop {
            // Cloning the token detaches it from `self` so we can mutate the
            // frame stack freely; parsing is not a hot path.
            let Some(tok) = self.next().cloned() else {
                // Out of tokens mid-form (open frame or dangling wrapper).
                return Err(RispError::UnexpectedEof);
            };

            // Each iteration either `continue`s (structural token already
            // handled) or produces a `completed` value to place.
            let completed: Value = match tok {
                Token::Quote => {
                    pending.push(Rc::from("quote"));
                    continue;
                }
                Token::Quasiquote => {
                    pending.push(Rc::from("quasiquote"));
                    continue;
                }
                Token::Unquote => {
                    pending.push(Rc::from("unquote"));
                    continue;
                }
                Token::UnquoteSplice => {
                    pending.push(Rc::from("unquote-splicing"));
                    continue;
                }
                Token::LParen => {
                    frames.push(Frame {
                        items: Vec::new(),
                        wrappers: std::mem::take(&mut pending),
                        seen_dot: false,
                        tail: None,
                    });
                    continue;
                }
                // A `.` only has dotted-pair meaning INSIDE a list; at top level
                // it is an ordinary symbol.
                Token::Atom(ref a) if a == "." && !frames.is_empty() => {
                    let frame = frames.last_mut().expect("frame present");
                    if frame.items.is_empty() || frame.seen_dot || !pending.is_empty() {
                        return Err(RispError::BadDottedList);
                    }
                    frame.seen_dot = true;
                    continue;
                }
                Token::Atom(a) => apply_wrappers(classify_atom(&a)?, std::mem::take(&mut pending)),
                Token::Str(s) => apply_wrappers(
                    Value::Str(Rc::from(s.as_str())),
                    std::mem::take(&mut pending),
                ),
                Token::RParen => {
                    if !pending.is_empty() {
                        // A reader-macro prefix with nothing to wrap, e.g. `(a ')`.
                        return Err(RispError::UnexpectedClose);
                    }
                    let mut frame = frames.pop().ok_or(RispError::UnexpectedClose)?;
                    let value = if frame.seen_dot {
                        match frame.tail.take() {
                            Some(t) => Value::list_with_tail(std::mem::take(&mut frame.items), t),
                            None => return Err(RispError::BadDottedList), // `(a . )`
                        }
                    } else {
                        Value::list(std::mem::take(&mut frame.items))
                    };
                    apply_wrappers(value, frame.wrappers)
                }
            };

            // Place the completed form into the enclosing list, or return it if
            // it is the top-level form.
            match frames.last_mut() {
                Some(frame) => {
                    if frame.seen_dot {
                        if frame.tail.is_some() {
                            return Err(RispError::BadDottedList); // 2nd form after `.`
                        }
                        frame.tail = Some(completed);
                    } else {
                        frame.items.push(completed);
                    }
                }
                None => return Ok(completed),
            }
        }
    }
}

/// Wrap `v` in the captured reader-macro tags, innermost (last-read) first, so
/// `',x` becomes `(quote (unquote x))`.
fn apply_wrappers(mut v: Value, wrappers: Vec<Rc<str>>) -> Value {
    for tag in wrappers.into_iter().rev() {
        v = Value::list(vec![Value::Symbol(tag), v]);
    }
    v
}

/// Classify a bare lexeme into its concrete [`Value`].
///
/// Order: integer, then float, then the literal keywords (`#t`/`true`,
/// `#f`/`false`, `nil`), otherwise a symbol. Lexemes that "look numeric" but
/// fail to parse yield [`RispError::InvalidNumber`].
fn classify_atom(s: &str) -> RispResult {
    if let Ok(n) = s.parse::<i64>() {
        return Ok(Value::Int(n));
    }
    if let Ok(x) = s.parse::<f64>() {
        // Reject `inf`/`nan`/`infinity` words that f64 accepts but which read
        // more naturally as symbols.
        if !is_number_word(s) {
            return Ok(Value::Float(x));
        }
    }

    match s {
        "#t" | "true" => return Ok(Value::Bool(true)),
        "#f" | "false" => return Ok(Value::Bool(false)),
        "nil" => return Ok(Value::Nil),
        _ => {}
    }

    if looks_numeric(s) && !is_number_word(s) {
        return Err(RispError::InvalidNumber(s.to_string()));
    }

    Ok(Value::Symbol(Rc::from(s)))
}

/// Whether a lexeme parses to `inf`/`nan`/`infinity` (which `f64::parse`
/// accepts). We treat these as symbols, not numbers.
fn is_number_word(s: &str) -> bool {
    let lower = s.trim_start_matches(['+', '-']).to_ascii_lowercase();
    matches!(lower.as_str(), "inf" | "infinity" | "nan")
}

/// Heuristic: a lexeme "looks numeric" if it begins with a digit, or a sign or
/// dot immediately followed by a digit. Such lexemes that fail to parse are
/// reported as [`RispError::InvalidNumber`] rather than silently becoming
/// symbols. A lone `.` (the dotted-pair marker) is NOT numeric.
fn looks_numeric(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_digit() => true,
        Some('+' | '-' | '.') => {
            matches!(chars.next(), Some(c) if c.is_ascii_digit() || c == '.')
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(src: &str) -> Value {
        parse_one(src).unwrap()
    }

    #[test]
    fn classify_integers_and_floats() {
        assert!(matches!(one("42"), Value::Int(42)));
        assert!(matches!(one("-3"), Value::Int(-3)));
        match one("2.5") {
            Value::Float(x) => assert!((x - 2.5).abs() < 1e-9),
            v => panic!("expected float, got {v:?}"),
        }
    }

    #[test]
    fn classify_keywords() {
        assert!(matches!(one("#t"), Value::Bool(true)));
        assert!(matches!(one("true"), Value::Bool(true)));
        assert!(matches!(one("#f"), Value::Bool(false)));
        assert!(matches!(one("false"), Value::Bool(false)));
        assert!(matches!(one("nil"), Value::Nil));
        assert!(matches!(one("()"), Value::Nil));
    }

    #[test]
    fn classify_symbols() {
        assert!(matches!(one("foo"), Value::Symbol(_)));
        assert!(matches!(one("+"), Value::Symbol(_)));
        // A lone dot reads as a symbol outside list context.
        assert!(matches!(one("."), Value::Symbol(_)));
    }

    #[test]
    fn quote_sugar() {
        let v = one("'x");
        let parts = v.list_vec().unwrap();
        assert_eq!(parts.len(), 2);
        assert!(matches!(&parts[0], Value::Symbol(s) if &**s == "quote"));
        assert!(matches!(&parts[1], Value::Symbol(s) if &**s == "x"));
    }

    #[test]
    fn quasiquote_sugar_expands_to_forms() {
        assert_eq!(one("`x").to_string(), "(quasiquote x)");
        assert_eq!(one(",x").to_string(), "(unquote x)");
        assert_eq!(one(",@x").to_string(), "(unquote-splicing x)");
        // Stacked prefixes nest innermost-last.
        assert_eq!(one("',x").to_string(), "(quote (unquote x))");
    }

    #[test]
    fn dotted_pair_and_list() {
        assert_eq!(one("(1 . 2)").to_string(), "(1 . 2)");
        assert_eq!(one("(1 2 . 3)").to_string(), "(1 2 . 3)");
        // A Nil tail collapses to a proper list.
        assert_eq!(one("(1 2 . ())").to_string(), "(1 2)");
    }

    #[test]
    fn quoted_list_wraps_whole_list() {
        assert_eq!(one("'(a b)").to_string(), "(quote (a b))");
        assert_eq!(one("`(a ,b)").to_string(), "(quasiquote (a (unquote b)))");
    }

    #[test]
    fn malformed_dotted_is_error() {
        assert!(matches!(
            parse_one("(a . b c)"),
            Err(RispError::BadDottedList)
        ));
        assert!(matches!(parse_one("(a . )"), Err(RispError::BadDottedList)));
        assert!(matches!(parse_one("(a . b"), Err(RispError::UnexpectedEof)));
    }

    #[test]
    fn invalid_number() {
        assert!(matches!(
            parse_one("1.2.3"),
            Err(RispError::InvalidNumber(_))
        ));
    }

    #[test]
    fn unexpected_eof_and_close() {
        assert!(matches!(parse_one("(a b"), Err(RispError::UnexpectedEof)));
        assert!(matches!(parse_one(")"), Err(RispError::UnexpectedClose)));
        // A reader-macro prefix with nothing to wrap before `)`.
        assert!(matches!(
            parse_one("(a ')"),
            Err(RispError::UnexpectedClose)
        ));
    }

    #[test]
    fn parse_all_multiple_forms() {
        let forms = parse_all("(def x 1) (+ x 2)").unwrap();
        assert_eq!(forms.len(), 2);
    }

    #[test]
    fn deeply_nested_source_reads_displays_drops_without_overflow() {
        // The reader, Display, and Drop must ALL be iterative. Parse a deeply
        // nested form, render it, and drop it on a deliberately small (256 KiB)
        // stack: a recursive reader or Display would overflow it.
        let depth = 100_000;
        let ok = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || {
                let src: String = "(".repeat(depth) + &")".repeat(depth);
                let v = parse_one(&src).expect("deep nest must parse");
                let rendered = v.to_string(); // Display must be iterative
                drop(v); // Drop must be iterative
                rendered.len() >= depth
            })
            .expect("spawn small-stack thread")
            .join()
            .expect("reader/Display/Drop must not overflow");
        assert!(ok);
    }
}
