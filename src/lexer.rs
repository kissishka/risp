//! Pure tokenizer: source `&str` -> `Vec<Token>`. No Lisp semantics here; atom
//! classification happens in the parser.

use crate::error::RispError;

/// A lexical token.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `'` (quote reader sugar)
    Quote,
    /// `` ` `` (quasiquote reader sugar)
    Quasiquote,
    /// `,` (unquote reader sugar)
    Unquote,
    /// `,@` (unquote-splicing reader sugar)
    UnquoteSplice,
    /// A bare lexeme to be classified later (number, symbol, `#t`, ...).
    Atom(String),
    /// A string literal (already unescaped).
    Str(String),
}

/// Tokenize `src` into a flat list of [`Token`]s.
///
/// Skips whitespace and `;` line comments; emits structural tokens for `(`,
/// `)`, `'`, `` ` ``, `,`, and `,@`; reads `"..."` string literals with
/// `\n \t \\ \"` escapes; and accumulates everything else into [`Token::Atom`].
pub fn tokenize(src: &str) -> Result<Vec<Token>, RispError> {
    let mut tokens = Vec::new();
    let mut chars = src.chars().peekable();

    while let Some(&c) = chars.peek() {
        match c {
            c if c.is_whitespace() => {
                chars.next();
            }
            ';' => {
                // Line comment: consume to end of line.
                for cc in chars.by_ref() {
                    if cc == '\n' {
                        break;
                    }
                }
            }
            '(' => {
                chars.next();
                tokens.push(Token::LParen);
            }
            ')' => {
                chars.next();
                tokens.push(Token::RParen);
            }
            '\'' => {
                chars.next();
                tokens.push(Token::Quote);
            }
            '`' => {
                chars.next();
                tokens.push(Token::Quasiquote);
            }
            ',' => {
                chars.next(); // consume ','
                if chars.peek() == Some(&'@') {
                    chars.next(); // consume '@'
                    tokens.push(Token::UnquoteSplice);
                } else {
                    tokens.push(Token::Unquote);
                }
            }
            '"' => {
                chars.next(); // opening quote
                let mut s = String::new();
                loop {
                    match chars.next() {
                        None => return Err(RispError::UnterminatedString),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            None => return Err(RispError::UnterminatedString),
                            Some('n') => s.push('\n'),
                            Some('r') => s.push('\r'),
                            Some('t') => s.push('\t'),
                            Some('\\') => s.push('\\'),
                            Some('"') => s.push('"'),
                            // Unknown escape: keep the char verbatim.
                            Some(other) => s.push(other),
                        },
                        Some(other) => s.push(other),
                    }
                }
                tokens.push(Token::Str(s));
            }
            _ => {
                // Bare lexeme: read until whitespace, a structural char, a
                // reader-macro char, a comment, or the start of a string.
                let mut lexeme = String::new();
                while let Some(&cc) = chars.peek() {
                    if cc.is_whitespace()
                        || cc == '('
                        || cc == ')'
                        || cc == '\''
                        || cc == '`'
                        || cc == ','
                        || cc == ';'
                        || cc == '"'
                    {
                        break;
                    }
                    lexeme.push(cc);
                    chars.next();
                }
                tokens.push(Token::Atom(lexeme));
            }
        }
    }

    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_parens() {
        let t = tokenize("(a (b c))").unwrap();
        assert_eq!(
            t,
            vec![
                Token::LParen,
                Token::Atom("a".into()),
                Token::LParen,
                Token::Atom("b".into()),
                Token::Atom("c".into()),
                Token::RParen,
                Token::RParen,
            ]
        );
    }

    #[test]
    fn comments_and_whitespace() {
        let t = tokenize("  a ; this is ignored\n b").unwrap();
        assert_eq!(t, vec![Token::Atom("a".into()), Token::Atom("b".into())]);
    }

    #[test]
    fn quote_prefix() {
        let t = tokenize("'a").unwrap();
        assert_eq!(t, vec![Token::Quote, Token::Atom("a".into())]);
    }

    #[test]
    fn quasiquote_and_unquote() {
        let t = tokenize("`(a ,b ,@c)").unwrap();
        assert_eq!(
            t,
            vec![
                Token::Quasiquote,
                Token::LParen,
                Token::Atom("a".into()),
                Token::Unquote,
                Token::Atom("b".into()),
                Token::UnquoteSplice,
                Token::Atom("c".into()),
                Token::RParen,
            ]
        );
    }

    #[test]
    fn string_escapes() {
        let t = tokenize(r#""a\nb\t\\\"c""#).unwrap();
        assert_eq!(t, vec![Token::Str("a\nb\t\\\"c".into())]);
    }

    #[test]
    fn unterminated_string() {
        assert!(matches!(
            tokenize("\"abc"),
            Err(RispError::UnterminatedString)
        ));
    }

    #[test]
    fn atom_terminated_by_paren() {
        let t = tokenize("foo)").unwrap();
        assert_eq!(t, vec![Token::Atom("foo".into()), Token::RParen]);
    }

    #[test]
    fn dot_is_a_bare_atom() {
        // The reader (not the lexer) gives `.` its dotted-pair meaning.
        let t = tokenize("(a . b)").unwrap();
        assert_eq!(
            t,
            vec![
                Token::LParen,
                Token::Atom("a".into()),
                Token::Atom(".".into()),
                Token::Atom("b".into()),
                Token::RParen,
            ]
        );
    }
}
