//! Characters to tokens.
//!
//! Indentation becomes `Indent` and `Dedent` tokens, so the parser never has
//! to count spaces. Blank lines and comments carry no tokens at all.

use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;

use crate::Trouble;

/// One thing the parser sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Int(i64),
    Str(String),
    Name(String),

    And,
    Or,
    Not,
    If,
    Elif,
    Else,
    While,
    For,
    In,
    Def,
    Return,
    None,
    True,
    False,
    Pass,
    Break,
    Continue,

    Plus,
    Minus,
    Star,
    StarStar,
    Slash,
    SlashSlash,
    Percent,
    Assign,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,

    OpenParen,
    CloseParen,
    OpenBracket,
    CloseBracket,
    OpenBrace,
    CloseBrace,
    Comma,
    Colon,

    /// A new level of indentation: a block begins.
    Indent,
    /// One level less: the block ends.
    Dedent,

    /// The end, so the parser never has to check whether there is more.
    End,
}

/// A token and the line it was on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spanned {
    pub token: Token,
    pub line: usize,
}

/// Turn a program into tokens.
///
/// Only spaces count as indentation: a tab inside the indentation is counted
/// as one space and mixed indentation almost always trips up later, which is
/// the honest way to behave. A comment runs from `#` to the end of the line.
///
/// # Errors
///
/// A character that begins nothing, a string with no end, or indentation that
/// does not match any outer level.
pub fn lex(source: &str) -> Result<Vec<Spanned>, Trouble> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut at = 0usize;
    let mut line = 1usize;
    let mut indents: Vec<usize> = alloc::vec![0];
    let mut at_line_start = true;

    while at < chars.len() {
        if at_line_start {
            let mut indent = 0usize;
            while at < chars.len() && chars[at] == ' ' {
                indent += 1;
                at += 1;
            }
            while at < chars.len() && chars[at] == '\t' {
                indent += 1;
                at += 1;
            }
            // A blank line says nothing at all, however deeply it is indented.
            if at < chars.len() && chars[at] == '\n' {
                at += 1;
                line += 1;
                continue;
            }
            // A comment line says nothing either.
            if at < chars.len() && chars[at] == '#' {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
                continue;
            }
            match indent.cmp(&indents[indents.len() - 1]) {
                Ordering::Greater => {
                    indents.push(indent);
                    out.push(Spanned {
                        token: Token::Indent,
                        line,
                    });
                }
                Ordering::Less => {
                    while indents.len() > 1 && indents[indents.len() - 1] > indent {
                        indents.pop();
                        out.push(Spanned {
                            token: Token::Dedent,
                            line,
                        });
                    }
                    if indents[indents.len() - 1] != indent {
                        return Err(Trouble::at(
                            line,
                            "unindent does not match any outer indentation level",
                        ));
                    }
                }
                Ordering::Equal => {}
            }
            at_line_start = false;
            continue;
        }

        let character = chars[at];
        if character == '\n' {
            at += 1;
            line += 1;
            at_line_start = true;
            continue;
        }
        if character == ' ' || character == '\t' || character == '\r' {
            at += 1;
            continue;
        }
        // A comment runs to the end of the line.
        if character == '#' {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
            continue;
        }

        if character.is_ascii_digit() {
            let from = at;
            while at < chars.len() && chars[at].is_ascii_digit() {
                at += 1;
            }
            let text: String = chars[from..at].iter().collect();
            let number = text
                .parse::<i64>()
                .map_err(|_| Trouble::at(line, "this number is too large"))?;
            out.push(Spanned {
                token: Token::Int(number),
                line,
            });
            continue;
        }

        if character.is_alphabetic() || character == '_' {
            let from = at;
            while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            let text: String = chars[from..at].iter().collect();
            let token = match text.as_str() {
                "and" => Token::And,
                "or" => Token::Or,
                "not" => Token::Not,
                "if" => Token::If,
                "elif" => Token::Elif,
                "else" => Token::Else,
                "while" => Token::While,
                "for" => Token::For,
                "in" => Token::In,
                "def" => Token::Def,
                "return" => Token::Return,
                "None" => Token::None,
                "True" => Token::True,
                "False" => Token::False,
                "pass" => Token::Pass,
                "break" => Token::Break,
                "continue" => Token::Continue,
                _ => Token::Name(text),
            };
            out.push(Spanned { token, line });
            continue;
        }

        if character == '"' || character == '\'' {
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

        // Two-character operators first, or `//` reads as two divisions.
        let two = if at + 1 < chars.len() {
            Some((character, chars[at + 1]))
        } else {
            None
        };
        let token = match two {
            Some(('*', '*')) => Some(Token::StarStar),
            Some(('/', '/')) => Some(Token::SlashSlash),
            Some(('=', '=')) => Some(Token::Equal),
            Some(('!', '=')) => Some(Token::NotEqual),
            Some(('<', '=')) => Some(Token::LessOrEqual),
            Some(('>', '=')) => Some(Token::GreaterOrEqual),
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
            '(' => Token::OpenParen,
            ')' => Token::CloseParen,
            '[' => Token::OpenBracket,
            ']' => Token::CloseBracket,
            '{' => Token::OpenBrace,
            '}' => Token::CloseBrace,
            ',' => Token::Comma,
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

    // Close every block that is still open at the end of the file.
    while indents.len() > 1 {
        indents.pop();
        out.push(Spanned {
            token: Token::Dedent,
            line,
        });
    }

    out.push(Spanned {
        token: Token::End,
        line,
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;
    use alloc::string::ToString as _;

    fn kinds(source: &str) -> Vec<Token> {
        lex(source)
            .expect("should lex")
            .into_iter()
            .map(|spanned| spanned.token)
            .collect()
    }

    #[test]
    fn it_reads_the_pieces_of_a_statement() {
        assert_eq!(
            kinds("x = 1 + 2"),
            alloc::vec![
                Token::Name("x".to_string()),
                Token::Assign,
                Token::Int(1),
                Token::Plus,
                Token::Int(2),
                Token::End
            ]
        );
    }

    #[test]
    fn it_turns_indentation_into_tokens() {
        assert_eq!(
            kinds("if x:\n    print(1)\nprint(2)"),
            alloc::vec![
                Token::If,
                Token::Name("x".to_string()),
                Token::Colon,
                Token::Indent,
                Token::Name("print".to_string()),
                Token::OpenParen,
                Token::Int(1),
                Token::CloseParen,
                Token::Dedent,
                Token::Name("print".to_string()),
                Token::OpenParen,
                Token::Int(2),
                Token::CloseParen,
                Token::End
            ]
        );
    }

    #[test]
    fn elif_and_else_close_their_blocks() {
        assert_eq!(
            kinds("if x:\n    pass\nelif y:\n    pass\nelse:\n    pass"),
            alloc::vec![
                Token::If,
                Token::Name("x".to_string()),
                Token::Colon,
                Token::Indent,
                Token::Pass,
                Token::Dedent,
                Token::Elif,
                Token::Name("y".to_string()),
                Token::Colon,
                Token::Indent,
                Token::Pass,
                Token::Dedent,
                Token::Else,
                Token::Colon,
                Token::Indent,
                Token::Pass,
                Token::Dedent,
                Token::End
            ]
        );
    }

    #[test]
    fn it_counts_lines_for_the_error_message() {
        let trouble = lex("x = 1\ny = ?").expect_err("`?` is not a token");
        assert_eq!(trouble.line, 2);
    }

    #[test]
    fn a_string_that_never_ends_is_refused() {
        assert!(lex("x = 'oh").is_err());
        assert!(lex(r#"x = "oh
y = 1"#).is_err());
    }

    #[test]
    fn comments_run_to_the_end_of_the_line() {
        assert_eq!(
            kinds("1 # two\n3"),
            alloc::vec![Token::Int(1), Token::Int(3), Token::End]
        );
    }

    #[test]
    fn comments_and_blank_lines_carry_no_tokens() {
        assert_eq!(
            kinds("1\n\n# two\n\n3"),
            alloc::vec![Token::Int(1), Token::Int(3), Token::End]
        );
    }

    #[test]
    fn an_indent_without_a_header_is_a_parse_error() {
        let trouble =
            parse(&lex("x = 1\n  y = 2\n").unwrap()).expect_err("an indent needs a header line");
        assert_eq!(trouble.line, 2);
    }

    #[test]
    fn a_mismatched_dedent_is_refused() {
        let trouble = lex("if x:\n    if y:\n        pass\n  z = 1\n").expect_err("bad unindent");
        assert!(trouble.what.contains("unindent"), "{}", trouble.what);
    }

    /// Wrapping would make a program mean something nobody wrote.
    #[test]
    fn a_number_too_large_is_refused() {
        assert!(lex("99999999999999999999").is_err());
    }
}
