//! Characters to tokens.
//!
//! A single pass over the source text. White space and comments go away;
//! keywords, identifiers, integer, character and string literals, and the
//! punctuation the subset uses become tokens. Tokens that carry text name a
//! string in the arena this pass builds, and the arena travels with the token
//! stream so the parser and the code generator can read the text back.

use alloc::string::String;
use alloc::vec::Vec;

/// One token, and the line of the source it starts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    /// For `Ident` and `Str`, the index of the text in the string arena; for
    /// `Integer` and `CharLit`, the value.
    pub data: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// Keywords.
    KwInt,
    KwChar,
    KwVoid,
    KwReturn,
    KwIf,
    KwElse,
    KwWhile,
    KwFor,
    KwPrintf,
    /// Data-carrying tokens.
    Ident,
    Integer,
    Str,
    CharLit,
    /// Punctuation and operators.
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Not,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    Shl,
    Shr,
    /// End of source.
    Eof,
}

impl Token {
    #[must_use]
    pub fn at(kind: TokenKind, line: usize, data: u64) -> Self {
        Self { kind, line, data }
    }
}

/// One pass over the source text.
pub struct Lexer<'a> {
    source: &'a [u8],
    at: usize,
    line: usize,
    arena: Vec<String>,
}

impl<'a> Lexer<'a> {
    /// A lexer over `source`, starting at line one.
    pub fn new(source: &'a str) -> Self {
        Self {
            source: source.as_bytes(),
            at: 0,
            line: 1,
            arena: Vec::new(),
        }
    }

    /// Lex the whole source: the tokens, and the string arena they index.
    pub fn lex(&mut self) -> Result<(Vec<Token>, Vec<String>), String> {
        let mut tokens = Vec::new();
        loop {
            let token = self.next_token()?;
            let eof = matches!(token.kind, TokenKind::Eof);
            tokens.push(token);
            if eof {
                break;
            }
        }
        Ok((tokens, core::mem::take(&mut self.arena)))
    }

    /// The next token, or the first trouble found.
    fn next_token(&mut self) -> Result<Token, String> {
        self.skip_white_space_and_comments()?;
        let line = self.line;
        if self.at >= self.source.len() {
            return Ok(Token::at(TokenKind::Eof, line, 0));
        }
        let byte = self.source[self.at];
        Ok(match byte {
            b'0'..=b'9' => self.integer(line)?,
            b'_' | b'A'..=b'Z' | b'a'..=b'z' => self.identifier(line)?,
            b'"' => self.string_literal(line)?,
            b'\'' => self.char_literal(line)?,
            b'(' => self.punct(TokenKind::LParen),
            b')' => self.punct(TokenKind::RParen),
            b'{' => self.punct(TokenKind::LBrace),
            b'}' => self.punct(TokenKind::RBrace),
            b',' => self.punct(TokenKind::Comma),
            b';' => self.punct(TokenKind::Semi),
            b'=' => {
                if self.peek() == Some(b'=') {
                    self.at += 2;
                    Token::at(TokenKind::Eq, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::Assign, line, 0)
                }
            }
            b'+' => self.punct_op(TokenKind::Add),
            b'-' => self.punct_op(TokenKind::Sub),
            b'*' => self.punct(TokenKind::Mul),
            b'/' => self.punct(TokenKind::Div),
            b'%' => self.punct(TokenKind::Mod),
            b'<' => {
                if self.peek() == Some(b'=') {
                    self.at += 2;
                    Token::at(TokenKind::Le, line, 0)
                } else if self.peek() == Some(b'<') {
                    self.at += 2;
                    Token::at(TokenKind::Shl, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::Lt, line, 0)
                }
            }
            b'>' => {
                if self.peek() == Some(b'=') {
                    self.at += 2;
                    Token::at(TokenKind::Ge, line, 0)
                } else if self.peek() == Some(b'>') {
                    self.at += 2;
                    Token::at(TokenKind::Shr, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::Gt, line, 0)
                }
            }
            b'!' => {
                if self.peek() == Some(b'=') {
                    self.at += 2;
                    Token::at(TokenKind::Ne, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::Not, line, 0)
                }
            }
            b'&' => {
                if self.peek() == Some(b'&') {
                    self.at += 2;
                    Token::at(TokenKind::And, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::BitAnd, line, 0)
                }
            }
            b'|' => {
                if self.peek() == Some(b'|') {
                    self.at += 2;
                    Token::at(TokenKind::Or, line, 0)
                } else {
                    self.at += 1;
                    Token::at(TokenKind::BitOr, line, 0)
                }
            }
            b'^' => self.punct(TokenKind::BitXor),
            b'~' => self.punct(TokenKind::BitNot),
            _ => {
                return Err(alloc::format!(
                    "line {}: unexpected character {:?}",
                    line,
                    byte as char
                ))
            }
        })
    }

    fn peek(&self) -> Option<u8> {
        self.source.get(self.at + 1).copied()
    }

    fn punct(&mut self, kind: TokenKind) -> Token {
        let line = self.line;
        self.at += 1;
        Token::at(kind, line, 0)
    }

    fn punct_op(&mut self, kind: TokenKind) -> Token {
        let line = self.line;
        self.at += 1;
        Token::at(kind, line, 0)
    }

    fn skip_white_space_and_comments(&mut self) -> Result<(), String> {
        loop {
            while self.at < self.source.len() {
                match self.source[self.at] {
                    b' ' | b'\t' | b'\r' | b'\x0B' | b'\x0C' => {
                        self.at += 1;
                    }
                    b'\n' => {
                        self.at += 1;
                        self.line += 1;
                    }
                    b'/' if self.peek() == Some(b'/') => {
                        self.at += 2;
                        while self.at < self.source.len() && self.source[self.at] != b'\n' {
                            self.at += 1;
                        }
                    }
                    b'/' if self.peek() == Some(b'*') => {
                        self.at += 2;
                        let mut closed = false;
                        while self.at + 1 < self.source.len() {
                            if self.source[self.at] == b'*' && self.source[self.at + 1] == b'/' {
                                self.at += 2;
                                closed = true;
                                break;
                            }
                            if self.source[self.at] == b'\n' {
                                self.line += 1;
                            }
                            self.at += 1;
                        }
                        if !closed {
                            return Err(alloc::format!("line {}: unterminated comment", self.line));
                        }
                    }
                    _ => break,
                }
            }
            break;
        }
        Ok(())
    }

    fn identifier(&mut self, line: usize) -> Result<Token, String> {
        let start = self.at;
        while self.at < self.source.len() {
            let byte = self.source[self.at];
            if !(byte == b'_' || byte.is_ascii_alphanumeric()) {
                break;
            }
            self.at += 1;
        }
        let text = core::str::from_utf8(&self.source[start..self.at]).unwrap();
        let index = self.intern(text) as u64;
        let kind = match text {
            "int" => TokenKind::KwInt,
            "char" => TokenKind::KwChar,
            "void" => TokenKind::KwVoid,
            "return" => TokenKind::KwReturn,
            "if" => TokenKind::KwIf,
            "else" => TokenKind::KwElse,
            "while" => TokenKind::KwWhile,
            "for" => TokenKind::KwFor,
            "printf" => TokenKind::KwPrintf,
            _ => TokenKind::Ident,
        };
        Ok(Token::at(kind, line, index))
    }

    fn integer(&mut self, line: usize) -> Result<Token, String> {
        let start = self.at;
        while self.at < self.source.len() && self.source[self.at].is_ascii_digit() {
            self.at += 1;
        }
        let text = core::str::from_utf8(&self.source[start..self.at]).unwrap();
        let value = text
            .parse::<u64>()
            .map_err(|_| alloc::format!("line {line}: integer literal is too large"))?;
        Ok(Token::at(TokenKind::Integer, line, value))
    }

    fn string_literal(&mut self, line: usize) -> Result<Token, String> {
        // The opening quote is at self.at.
        self.at += 1;
        let mut bytes = Vec::new();
        loop {
            if self.at >= self.source.len() {
                return Err(alloc::format!("line {line}: unterminated string literal"));
            }
            let byte = self.source[self.at];
            if byte == b'"' {
                self.at += 1;
                break;
            }
            if byte == b'\\' {
                self.at += 1;
                if self.at >= self.source.len() {
                    return Err(alloc::format!("line {line}: unterminated escape in string literal"));
                }
                bytes.push(match self.source[self.at] {
                    b'n' => b'\n',
                    b't' => b'\t',
                    b'\\' => b'\\',
                    b'"' => b'"',
                    b'0' => b'\0',
                    other => other,
                });
                self.at += 1;
                continue;
            }
            bytes.push(byte);
            self.at += 1;
        }
        let text = String::from_utf8_lossy(&bytes);
        let index = self.intern(&text) as u64;
        Ok(Token::at(TokenKind::Str, line, index))
    }

    fn char_literal(&mut self, line: usize) -> Result<Token, String> {
        self.at += 1;
        if self.at >= self.source.len() {
            return Err(alloc::format!("line {line}: unterminated character literal"));
        }
        let value = if self.source[self.at] == b'\\' {
            self.at += 1;
            if self.at >= self.source.len() {
                return Err(alloc::format!("line {line}: unterminated escape in character literal"));
            }
            let value = match self.source[self.at] {
                b'n' => b'\n',
                b't' => b'\t',
                b'\\' => b'\\',
                b'\'' => b'\'',
                b'0' => b'\0',
                other => other,
            } as u64;
            value
        } else {
            self.source[self.at] as u64
        };
        self.at += 1;
        if self.at >= self.source.len() || self.source[self.at] != b'\'' {
            return Err(alloc::format!("line {line}: character literal must be one character"));
        }
        self.at += 1;
        Ok(Token::at(TokenKind::CharLit, line, value))
    }

    fn intern(&mut self, text: &str) -> u32 {
        if let Some(index) = self.arena.iter().position(|s| s == text) {
            return index as u32;
        }
        let index = self.arena.len();
        self.arena.push(String::from(text));
        index as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn lex(source: &str) -> Vec<(TokenKind, u64)> {
        let (tokens, _arena) = Lexer::new(source).lex().unwrap();
        tokens
            .iter()
            .map(|token| (token.kind, token.data))
            .collect()
    }

    #[test]
    fn keywords_and_operators() {
        let pairs = lex("int x = 2 + 3 * 4; return x == 5 && y != 6;");
        let kinds: Vec<TokenKind> = pairs.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::KwInt,
                TokenKind::Ident,
                TokenKind::Assign,
                TokenKind::Integer,
                TokenKind::Add,
                TokenKind::Integer,
                TokenKind::Mul,
                TokenKind::Integer,
                TokenKind::Semi,
                TokenKind::KwReturn,
                TokenKind::Ident,
                TokenKind::Eq,
                TokenKind::Integer,
                TokenKind::And,
                TokenKind::Ident,
                TokenKind::Ne,
                TokenKind::Integer,
                TokenKind::Semi,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn strings_and_escapes() {
        let (tokens, arena) = Lexer::new(r#"printf("a\nb", "c");"#).lex().unwrap();
        assert_eq!(tokens[0].kind, TokenKind::KwPrintf);
        assert_eq!(tokens[1].kind, TokenKind::LParen);
        assert_eq!(tokens[2].kind, TokenKind::Str);
        assert_eq!(arena[tokens[2].data as usize], "a\nb");
        assert_eq!(tokens[3].kind, TokenKind::Comma);
        assert_eq!(tokens[4].kind, TokenKind::Str);
        assert_eq!(arena[tokens[4].data as usize], "c");
    }

    #[test]
    fn char_literals() {
        let pairs = lex("'A' '\\n' '0';");
        let kinds: Vec<TokenKind> = pairs.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::CharLit,
                TokenKind::CharLit,
                TokenKind::CharLit,
                TokenKind::Semi,
                TokenKind::Eof
            ]
        );
        assert_eq!(pairs[0].1, b'A' as u64);
        assert_eq!(pairs[1].1, b'\n' as u64);
        assert_eq!(pairs[2].1, b'0' as u64);
    }

    #[test]
    fn comments() {
        let pairs = lex("int /* a comment */ x; // line comment\nint y;");
        let kinds: Vec<TokenKind> = pairs.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(
            kinds,
            vec![
                TokenKind::KwInt,
                TokenKind::Ident,
                TokenKind::Semi,
                TokenKind::KwInt,
                TokenKind::Ident,
                TokenKind::Semi,
                TokenKind::Eof
            ]
        );
    }

    #[test]
    fn unterminated_string_is_an_error() {
        assert!(Lexer::new("\"unterminated").lex().is_err());
    }
}
