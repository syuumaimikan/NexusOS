//! Characters to tokens.
//!
//! JavaScript syntax: statements are separated by semicolons, blocks are
//! braced, and conditions are parenthesised. A comment runs from `//` to the
//! end of the line, or `/* ... */` across lines.
//!
//! Numbers are doubles, like JavaScript.

use alloc::string::String;
use alloc::vec::Vec;

use crate::Trouble;

/// One thing the parser sees.
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    Number(f64),
    Str(String),
    Name(String),

    Var, Let, Const,
    Function, Return,
    If, Else,
    While, For,
    True, False, Null, Undefined,
    Break, Continue,

    Assign,
    Equal, NotEqual,
    Less, LessOrEqual, Greater, GreaterOrEqual,
    Plus, Minus, Star, Slash, Percent,
    LogicalAnd, LogicalOr,
    Not,

    OpenParen, CloseParen,
    OpenBrace, CloseBrace,
    OpenBracket, CloseBracket,
    Comma, Dot, Semicolon, Colon,

    /// The end, so the parser never has to check whether there is more.
    End,
}

/// A token and the line it was on.
#[derive(Debug, Clone, PartialEq)]
pub struct Spanned {
    pub token: Token,
    pub line: usize,
}

/// Turn a program into tokens.
///
/// A comment runs from `//` to the end of the line, or from `/*` to `*/`.
/// Strings may be single-quoted, double-quoted or template-literal backtick
/// quoted (all three read the same way here).
///
/// # Errors
///
/// A character that begins nothing, a string or comment with no end, or a
/// malformed number.
pub fn lex(source: &str) -> Result<Vec<Spanned>, Trouble> {
    let chars: Vec<char> = source.chars().collect();
    let mut out: Vec<Spanned> = Vec::new();
    let mut at = 0usize;
    let mut line = 1usize;

    while at < chars.len() {
        let character = chars[at];
        if character == '\n' {
            at += 1;
            line += 1;
            continue;
        }
        if character == ' ' || character == '\t' || character == '\r' {
            at += 1;
            continue;
        }
        // A line comment runs to the end of the line.
        if character == '/' && at + 1 < chars.len() && chars[at + 1] == '/' {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
            continue;
        }
        // A block comment runs to `*/`, counting newlines so line numbers stay
        // right inside it.
        if character == '/' && at + 1 < chars.len() && chars[at + 1] == '*' {
            at += 2;
            let mut closed = false;
            while at < chars.len() {
                if chars[at] == '*' && at + 1 < chars.len() && chars[at + 1] == '/' {
                    at += 2;
                    closed = true;
                    break;
                }
                if chars[at] == '\n' {
                    line += 1;
                }
                at += 1;
            }
            if !closed {
                return Err(Trouble::at(line, "this comment never ends"));
            }
            continue;
        }

        if character.is_ascii_digit()
            || (character == '.' && at + 1 < chars.len() && chars[at + 1].is_ascii_digit())
        {
            let from = at;
            while at < chars.len() && chars[at].is_ascii_digit() {
                at += 1;
            }
            if at < chars.len() && chars[at] == '.' {
                at += 1;
                while at < chars.len() && chars[at].is_ascii_digit() {
                    at += 1;
                }
            }
            let text: String = chars[from..at].iter().collect();
            let number = text
                .parse::<f64>()
                .map_err(|_| Trouble::at(line, "this number is malformed"))?;
            out.push(Spanned {
                token: Token::Number(number),
                line,
            });
            continue;
        }

        if character.is_alphabetic() || character == '_' || character == '$' {
            let from = at;
            while at < chars.len()
                && (chars[at].is_alphanumeric() || chars[at] == '_' || chars[at] == '$')
            {
                at += 1;
            }
            let text: String = chars[from..at].iter().collect();
            let token = match text.as_str() {
                "var" => Token::Var,
                "let" => Token::Let,
                "const" => Token::Const,
                "function" => Token::Function,
                "return" => Token::Return,
                "if" => Token::If,
                "else" => Token::Else,
                "while" => Token::While,
                "for" => Token::For,
                "true" => Token::True,
                "false" => Token::False,
                "null" => Token::Null,
                "undefined" => Token::Undefined,
                "break" => Token::Break,
                "continue" => Token::Continue,
                _ => Token::Name(text),
            };
            out.push(Spanned { token, line });
            continue;
        }

        if character == '"' || character == '\'' || character == '`' {
            let quote = character;
            at += 1;
            let mut text = String::new();
            loop {
                if at >= chars.len() {
                    return Err(Trouble::at(line, "this string never ends"));
                }
                match chars[at] {
                    c if c == quote => {
                        at += 1;
                        break;
                    }
                    '\n' => return Err(Trouble::at(line, "this string never ends")),
                    '\\' if at + 1 < chars.len() => {
                        at += 1;
                        text.push(match chars[at] {
                            'n' => '\n',
                            't' => '\t',
                            '\\' => '\\',
                            '"' => '"',
                            '\'' => '\'',
                            other => other,
                        });
                        at += 1;
                    }
                    other => {
                        text.push(other);
                        at += 1;
                    }
                }
            }
            out.push(Spanned {
                token: Token::Str(text),
                line,
            });
            continue;
        }

        // Two-character operators first.
        let two = if at + 1 < chars.len() {
            Some((character, chars[at + 1]))
        } else {
            None
        };
        let token = match two {
            Some(('=', '=')) => Some(Token::Equal),
            Some(('!', '=')) => Some(Token::NotEqual),
            Some(('&', '&')) => Some(Token::LogicalAnd),
            Some(('|', '|')) => Some(Token::LogicalOr),
            _ => None,
        };
        if let Some(token) = token {
            out.push(Spanned { token, line });
            at += 2;
            continue;
        }

        let token = match character {
            '+' => Token::Plus,
            '-' => Token::Minus,
            '*' => Token::Star,
            '/' => Token::Slash,
            '%' => Token::Percent,
            '=' => Token::Assign,
            '<' => Token::Less,
            '>' => Token::Greater,
            '!' => Token::Not,
            '(' => Token::OpenParen,
            ')' => Token::CloseParen,
            '{' => Token::OpenBrace,
            '}' => Token::CloseBrace,
            '[' => Token::OpenBracket,
            ']' => Token::CloseBracket,
            ',' => Token::Comma,
            '.' => Token::Dot,
            ';' => Token::Semicolon,
            ':' => Token::Colon,
            other => {
                return Err(Trouble::at(
                    line,
                    alloc::format!("there is no use for {other:?} here"),
                ));
            }
        };
        out.push(Spanned { token, line });
        at += 1;
    }

    out.push(Spanned {
        token: Token::End,
        line,
    });
    Ok(out)
}
