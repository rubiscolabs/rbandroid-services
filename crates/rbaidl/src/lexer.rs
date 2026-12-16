//! The AIDL lexer (`aidl_language_l.ll`): identifiers, `@annotations`, numbers, strings, `//` and `/* */` comments.
//!
//! `>>` is lexed as two `>` tokens that remember they were adjacent, so that
//! `List<List<String>>` and `a >> b` both parse.

use crate::ast::{Loc, ParseError};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Ident(String),
    /// `@Name` (without the `@`).
    Annotation(String),
    /// Integer literal text (digits, `0x...`, `_`, suffixes).
    Int(String),
    Float(String),
    /// The raw text between the quotes of a string literal (escapes untouched).
    Str(String),
    /// The raw text between the quotes of a char literal.
    Char(String),
    /// Punctuation and operators: `( ) < > { } [ ] : ; , . = + - * / % & | ^ ! ~ << && || <= >= == !=`.
    Sym(&'static str),
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub loc: Loc,
    /// Byte offset of the first char and one past the last (to tell adjacent `>` `>`).
    pub start: usize,
    pub end: usize,
}

const SYMS2: [&str; 7] = ["<<", "&&", "||", "<=", ">=", "==", "!="];
const SYMS1: [&str; 20] = [
    "(", ")", "<", ">", "{", "}", "[", "]", ":", ";", ",", ".", "=", "+", "-", "*", "/", "%", "&",
    "|",
];
const SYMS1B: [&str; 3] = ["^", "!", "~"];

pub fn lex(file: &str, src: &str) -> Result<Vec<Token>, ParseError> {
    let b: Vec<char> = src.chars().collect();
    // byte offsets for each char index
    let mut offs = Vec::with_capacity(b.len() + 1);
    let mut o = 0usize;
    for c in &b {
        offs.push(o);
        o += c.len_utf8();
    }
    offs.push(o);

    let mut toks = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    let err = |line: u32, col: u32, msg: String| ParseError { file: file.to_string(), line, col, msg };

    macro_rules! adv {
        () => {{
            if b[i] == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            i += 1;
        }};
    }

    while i < b.len() {
        let c = b[i];
        if c == '\n' || c == ' ' || c == '\t' || c == '\r' {
            adv!();
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '/' {
            while i < b.len() && b[i] != '\n' {
                adv!();
            }
            continue;
        }
        if c == '/' && i + 1 < b.len() && b[i + 1] == '*' {
            let (sl, sc) = (line, col);
            adv!();
            adv!();
            loop {
                if i + 1 >= b.len() {
                    return Err(err(sl, sc, "unterminated comment".into()));
                }
                if b[i] == '*' && b[i + 1] == '/' {
                    adv!();
                    adv!();
                    break;
                }
                adv!();
            }
            continue;
        }
        let (sl, sc, si) = (line, col, i);
        let loc = Loc { line: sl, col: sc };
        let push = |toks: &mut Vec<Token>, tok: Tok, i_end: usize| {
            toks.push(Token { tok, loc, start: offs[si], end: offs[i_end] });
        };
        if c.is_ascii_alphabetic() || c == '_' {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                adv!();
            }
            let s: String = b[si..i].iter().collect();
            push(&mut toks, Tok::Ident(s), i);
            continue;
        }
        if c == '@' {
            adv!();
            if i >= b.len() || !(b[i].is_ascii_alphabetic() || b[i] == '_') {
                return Err(err(sl, sc, "expected an annotation name after '@'".into()));
            }
            let s0 = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                adv!();
            }
            let s: String = b[s0..i].iter().collect();
            push(&mut toks, Tok::Annotation(s), i);
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
            let hex = c == '0' && i + 1 < b.len() && (b[i + 1] == 'x' || b[i + 1] == 'X');
            if hex {
                adv!();
                adv!();
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == '_') {
                    adv!();
                }
                let s: String = b[si..i].iter().collect();
                push(&mut toks, Tok::Int(s), i);
                continue;
            }
            // decimal or float
            let mut is_float = false;
            while i < b.len() {
                let d = b[i];
                if d.is_ascii_digit() || d == '_' {
                    adv!();
                } else if d == '.' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
                    is_float = true;
                    adv!();
                } else if (d == 'e' || d == 'E')
                    && i + 1 < b.len()
                    && (b[i + 1].is_ascii_digit()
                        || ((b[i + 1] == '+' || b[i + 1] == '-')
                            && i + 2 < b.len()
                            && b[i + 2].is_ascii_digit()))
                {
                    is_float = true;
                    adv!();
                    adv!();
                } else {
                    break;
                }
            }
            // suffixes: f, l, L, u8, u32, u64
            while i < b.len() && (b[i].is_ascii_alphanumeric()) {
                if b[i] == 'f' || b[i] == 'F' {
                    is_float = true;
                }
                adv!();
            }
            let s: String = b[si..i].iter().collect();
            push(&mut toks, if is_float { Tok::Float(s) } else { Tok::Int(s) }, i);
            continue;
        }
        if c == '"' {
            adv!();
            let s0 = i;
            loop {
                if i >= b.len() || b[i] == '\n' {
                    return Err(err(sl, sc, "unterminated string literal".into()));
                }
                if b[i] == '\\' && i + 1 < b.len() {
                    adv!();
                    adv!();
                    continue;
                }
                if b[i] == '"' {
                    break;
                }
                adv!();
            }
            let s: String = b[s0..i].iter().collect();
            adv!();
            push(&mut toks, Tok::Str(s), i);
            continue;
        }
        if c == '\'' {
            // the lexer accepts `'.'` (one char); allow a simple escape too
            let mut j = i + 1;
            if j < b.len() && b[j] == '\\' {
                j += 1;
            }
            j += 1;
            if j < b.len() && b[j] == '\'' {
                let s: String = b[i + 1..j].iter().collect();
                while i <= j {
                    adv!();
                }
                push(&mut toks, Tok::Char(s), i);
                continue;
            }
            return Err(err(sl, sc, "malformed character literal".into()));
        }
        // two-char symbols
        if i + 1 < b.len() {
            let two: String = [b[i], b[i + 1]].iter().collect();
            if let Some(s) = SYMS2.iter().find(|s| **s == two) {
                adv!();
                adv!();
                push(&mut toks, Tok::Sym(s), i);
                continue;
            }
        }
        let one = c.to_string();
        if let Some(s) = SYMS1.iter().chain(SYMS1B.iter()).find(|s| **s == one) {
            adv!();
            push(&mut toks, Tok::Sym(s), i);
            continue;
        }
        return Err(err(sl, sc, format!("unrecognized character '{c}'")));
    }
    toks.push(Token { tok: Tok::Eof, loc: Loc { line, col }, start: o, end: o });
    Ok(toks)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toks(s: &str) -> Vec<Tok> {
        lex("t.aidl", s).unwrap().into_iter().map(|t| t.tok).collect()
    }

    #[test]
    fn basic_tokens() {
        assert_eq!(
            toks("@nullable Foo a = 0x1fL; // c\n/* x */ <<"),
            vec![
                Tok::Annotation("nullable".into()),
                Tok::Ident("Foo".into()),
                Tok::Ident("a".into()),
                Tok::Sym("="),
                Tok::Int("0x1fL".into()),
                Tok::Sym(";"),
                Tok::Sym("<<"),
                Tok::Eof
            ]
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(toks("10")[0], Tok::Int("10".into()));
        assert_eq!(toks("1_000u64")[0], Tok::Int("1_000u64".into()));
        assert_eq!(toks("1.5f")[0], Tok::Float("1.5f".into()));
        assert_eq!(toks("2e-3")[0], Tok::Float("2e-3".into()));
        assert_eq!(toks(".5")[0], Tok::Float(".5".into()));
        assert_eq!(toks("10f")[0], Tok::Float("10f".into()));
        assert_eq!(toks("1 .foo")[0], Tok::Int("1".into()));
    }

    #[test]
    fn shift_right_is_two_adjacent_gt() {
        let t = lex("t", "a>>b").unwrap();
        assert_eq!(t[1].tok, Tok::Sym(">"));
        assert_eq!(t[2].tok, Tok::Sym(">"));
        assert_eq!(t[1].end, t[2].start);
    }

    #[test]
    fn strings_chars_and_positions() {
        let t = lex("f.aidl", "\n  \"a\\\"b\" 'x'").unwrap();
        assert_eq!(t[0].tok, Tok::Str("a\\\"b".into()));
        assert_eq!(t[0].loc, Loc { line: 2, col: 3 });
        assert_eq!(t[1].tok, Tok::Char("x".into()));
    }

    #[test]
    fn errors_have_positions() {
        let e = lex("f.aidl", "a\n  #").unwrap_err();
        assert_eq!((e.line, e.col), (2, 3));
        assert_eq!(e.to_string(), "f.aidl:2:3: unrecognized character '#'");
        assert!(lex("f", "/* x").is_err());
        assert!(lex("f", "\"abc").is_err());
    }
}
