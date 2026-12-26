//! Tokens to a tree.
//!
//! Recursive descent over the token stream. The subset: functions with `int`
//! and `char` parameters, declarations, `if` / `else if` / `else`, `while` and
//! `for` loops, `return`, expressions with the arithmetic, comparison,
//! logical and bitwise operators, assignment, local variables, string
//! literals, and `printf()` calls. `printf` is a keyword, so it is always a
//! call to the built-in and never a variable.

use alloc::string::String;
use alloc::vec::Vec;
use alloc::boxed::Box;

use crate::lexer::{Token, TokenKind};

/// The name index under which a call to the built-in `printf` is recorded.
/// `printf` is lexed as a keyword, so it never collides with a variable.
pub const PRINTF_NAME: u32 = u32::MAX;

/// A type: `int` and `char` compile to the same thing (a 64-bit slot), but the
/// distinction is part of the language, and `void` means no return value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Type {
    Int,
    Char,
    Void,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expression {
    Lit(u64),
    /// A string literal: its value is the address of its bytes in the data
    /// section, indexed into the string arena.
    Str(u32),
    /// A local variable, indexed into the string arena by name.
    Var(u32),
    Assign {
        name: u32,
        expression: Box<Expression>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expression>,
        right: Box<Expression>,
    },
    Unary {
        op: UnaryOp,
        expression: Box<Expression>,
    },
    Call {
        name: u32,
        arguments: Vec<Expression>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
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
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Debug, Clone)]
pub enum Statement {
    Decl {
        type_: Type,
        name: u32,
        init: Option<Expression>,
    },
    If {
        condition: Expression,
        then: Box<Statement>,
        else_branch: Option<Box<Statement>>,
    },
    While {
        condition: Expression,
        body: Box<Statement>,
    },
    For {
        init: Option<Box<Statement>>,
        condition: Option<Expression>,
        next: Option<Expression>,
        body: Box<Statement>,
    },
    Return {
        expression: Option<Expression>,
    },
    Expr {
        expression: Expression,
    },
    Block {
        statements: Vec<Statement>,
    },
}

#[derive(Clone)]
pub struct Function {
    pub ret_type: Type,
    pub name: u32,
    pub parameters: Vec<(Type, u32)>,
    pub body: Statement,
}

#[derive(Clone)]
pub struct Program {
    pub functions: Vec<Function>,
    pub strings: Vec<String>,
}

/// One pass over the token stream.
pub struct Parser {
    tokens: Vec<Token>,
    strings: Vec<String>,
    at: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>, strings: Vec<String>) -> Self {
        Self {
            tokens,
            strings,
            at: 0,
        }
    }

    /// Parse the whole source: a sequence of function definitions.
    pub fn parse(&mut self) -> Result<Program, String> {
        let mut functions = Vec::new();
        loop {
            match self.peek().kind {
                TokenKind::Eof => break,
                TokenKind::KwInt | TokenKind::KwChar | TokenKind::KwVoid => {
                    functions.push(self.function_definition()?);
                }
                _ => {
                    return Err(alloc::format!(
                        "line {}: expected a function definition",
                        self.peek().line
                    ))
                }
            }
        }
        Ok(Program {
            functions,
            strings: core::mem::take(&mut self.strings),
        })
    }

    /// `type name ( parameters ) { block }`
    fn function_definition(&mut self) -> Result<Function, String> {
        let ret_type = match self.next().kind {
            TokenKind::KwInt => Type::Int,
            TokenKind::KwChar => Type::Char,
            TokenKind::KwVoid => Type::Void,
            _ => unreachable!(),
        };
        let name = self.expect_ident()?;
        self.expect(TokenKind::LParen)?;
        let parameters = self.parameters()?;
        self.expect(TokenKind::RParen)?;
        let body = self.block_statement()?;
        Ok(Function {
            ret_type,
            name,
            parameters,
            body,
        })
    }

    /// Parameters: `void`, or `type name` separated by commas.
    fn parameters(&mut self) -> Result<Vec<(Type, u32)>, String> {
        let mut parameters = Vec::new();
        if matches!(self.peek().kind, TokenKind::KwVoid) {
            self.next();
            return Ok(parameters);
        }
        if matches!(self.peek().kind, TokenKind::RParen) {
            return Ok(parameters);
        }
        loop {
            let type_ = match self.next().kind {
                TokenKind::KwInt => Type::Int,
                TokenKind::KwChar => Type::Char,
                _ => {
                    return Err(alloc::format!(
                        "line {}: expected a parameter type",
                        self.peek().line
                    ))
                }
            };
            let name = self.expect_ident()?;
            parameters.push((type_, name));
            if !self.consume(TokenKind::Comma) {
                break;
            }
        }
        Ok(parameters)
    }

    /// A statement: declaration, return, if, while, for, block, or expression.
    fn statement(&mut self) -> Result<Statement, String> {
        Ok(match self.peek().kind {
            TokenKind::KwInt | TokenKind::KwChar => self.declaration()?,
            TokenKind::KwReturn => self.return_statement()?,
            TokenKind::KwIf => self.if_statement()?,
            TokenKind::KwWhile => self.while_statement()?,
            TokenKind::KwFor => self.for_statement()?,
            TokenKind::LBrace => self.block_statement()?,
            _ => {
                let expression = self.expression()?;
                self.expect(TokenKind::Semi)?;
                Statement::Expr { expression }
            },
        })
    }

    /// A declaration: `type name = expression;`
    fn declaration(&mut self) -> Result<Statement, String> {
        let type_ = match self.next().kind {
            TokenKind::KwInt => Type::Int,
            TokenKind::KwChar => Type::Char,
            _ => unreachable!(),
        };
        let name = self.expect_ident()?;
        let init = if self.consume(TokenKind::Assign) {
            Some(self.expression()?)
        } else {
            None
        };
        self.expect(TokenKind::Semi)?;
        Ok(Statement::Decl {
            type_,
            name,
            init,
        })
    }

    fn if_statement(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::KwIf)?;
        self.expect(TokenKind::LParen)?;
        let condition = self.expression()?;
        self.expect(TokenKind::RParen)?;
        let then = self.statement()?;
        let else_branch = if self.consume(TokenKind::KwElse) {
            Some(Box::new(self.statement()?))
        } else {
            None
        };
        Ok(Statement::If {
            condition,
            then: Box::new(then),
            else_branch,
        })
    }

    fn while_statement(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::KwWhile)?;
        self.expect(TokenKind::LParen)?;
        let condition = self.expression()?;
        self.expect(TokenKind::RParen)?;
        let body = self.statement()?;
        Ok(Statement::While {
            condition,
            body: Box::new(body),
        })
    }

    fn for_statement(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::KwFor)?;
        self.expect(TokenKind::LParen)?;
        // The init (a declaration or expression) is followed by one `;` which
        // is consumed here, after parsing whatever init is present.
        let init = match self.peek().kind {
            TokenKind::Semi => None,
            TokenKind::KwInt | TokenKind::KwChar => {
                let type_ = match self.next().kind {
                    TokenKind::KwInt => Type::Int,
                    TokenKind::KwChar => Type::Char,
                    _ => unreachable!(),
                };
                let name = self.expect_ident()?;
                let init = if self.consume(TokenKind::Assign) {
                    Some(self.expression()?)
                } else {
                    None
                };
                Some(Box::new(Statement::Decl { type_, name, init }))
            }
            _ => {
                let expression = self.expression()?;
                Some(Box::new(Statement::Expr { expression }))
            }
        };
        self.expect(TokenKind::Semi)?;
        let condition = if matches!(self.peek().kind, TokenKind::Semi) {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(TokenKind::Semi)?;
        let next = if matches!(self.peek().kind, TokenKind::RParen) {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(TokenKind::RParen)?;
        let body = self.statement()?;
        Ok(Statement::For {
            init,
            condition,
            next,
            body: Box::new(body),
        })
    }

    fn return_statement(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::KwReturn)?;
        let expression = if self.consume(TokenKind::Semi) {
            None
        } else {
            let expression = self.expression()?;
            self.expect(TokenKind::Semi)?;
            Some(expression)
        };
        Ok(Statement::Return { expression })
    }

    /// A block: `{ statement* }`.
    fn block_statement(&mut self) -> Result<Statement, String> {
        self.expect(TokenKind::LBrace)?;
        let mut statements = Vec::new();
        while !self.consume(TokenKind::RBrace) {
            statements.push(self.statement()?);
        }
        Ok(Statement::Block { statements })
    }

    /// `expression`: the lowest-precedence level is assignment, which is
    /// right associative.
    fn expression(&mut self) -> Result<Expression, String> {
        let expression = self.logical_or()?;
        if self.peek().kind == TokenKind::Assign {
            let line = self.peek().line;
            self.next(); // consume the `=`
            match &expression {
                Expression::Var(name) => Ok(Expression::Assign {
                    name: *name,
                    expression: Box::new(self.expression()?),
                }),
                _ => Err(alloc::format!(
                    "line {line}: assignment to something that is not a variable"
                )),
            }
        } else {
            Ok(expression)
        }
    }

    /// `||`.
    fn logical_or(&mut self) -> Result<Expression, String> {
        let mut expression = self.logical_and()?;
        while self.consume(TokenKind::Or) {
            let right = self.logical_and()?;
            expression = Expression::Binary {
                op: BinaryOp::Or,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `&&`.
    fn logical_and(&mut self) -> Result<Expression, String> {
        let mut expression = self.bit_or()?;
        while self.consume(TokenKind::And) {
            let right = self.bit_or()?;
            expression = Expression::Binary {
                op: BinaryOp::And,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `|`.
    fn bit_or(&mut self) -> Result<Expression, String> {
        let mut expression = self.bit_xor()?;
        while self.consume(TokenKind::BitOr) {
            let right = self.bit_xor()?;
            expression = Expression::Binary {
                op: BinaryOp::BitOr,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `^`.
    fn bit_xor(&mut self) -> Result<Expression, String> {
        let mut expression = self.bit_and()?;
        while self.consume(TokenKind::BitXor) {
            let right = self.bit_and()?;
            expression = Expression::Binary {
                op: BinaryOp::BitXor,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `&`.
    fn bit_and(&mut self) -> Result<Expression, String> {
        let mut expression = self.equality()?;
        while self.consume(TokenKind::BitAnd) {
            let right = self.equality()?;
            expression = Expression::Binary {
                op: BinaryOp::BitAnd,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `==` and `!=`.
    fn equality(&mut self) -> Result<Expression, String> {
        let mut expression = self.comparison()?;
        while matches!(
            self.peek().kind,
            TokenKind::Eq | TokenKind::Ne
        ) {
            let op = match self.next().kind {
                TokenKind::Eq => BinaryOp::Eq,
                TokenKind::Ne => BinaryOp::Ne,
                _ => unreachable!(),
            };
            let right = self.comparison()?;
            expression = Expression::Binary {
                op,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `<`, `<=`, `>`, `>=`.
    fn comparison(&mut self) -> Result<Expression, String> {
        let mut expression = self.shift()?;
        while matches!(
            self.peek().kind,
            TokenKind::Lt | TokenKind::Le | TokenKind::Gt | TokenKind::Ge
        ) {
            let op = match self.next().kind {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => unreachable!(),
            };
            let right = self.shift()?;
            expression = Expression::Binary {
                op,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `<<` and `>>`.
    fn shift(&mut self) -> Result<Expression, String> {
        let mut expression = self.add()?;
        while matches!(self.peek().kind, TokenKind::Shl | TokenKind::Shr) {
            let op = match self.next().kind {
                TokenKind::Shl => BinaryOp::Shl,
                TokenKind::Shr => BinaryOp::Shr,
                _ => unreachable!(),
            };
            let right = self.add()?;
            expression = Expression::Binary {
                op,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `+` and `-`.
    fn add(&mut self) -> Result<Expression, String> {
        let mut expression = self.mul()?;
        while matches!(self.peek().kind, TokenKind::Add | TokenKind::Sub) {
            let op = match self.next().kind {
                TokenKind::Add => BinaryOp::Add,
                TokenKind::Sub => BinaryOp::Sub,
                _ => unreachable!(),
            };
            let right = self.mul()?;
            expression = Expression::Binary {
                op,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `*`, `/` and `%`.
    fn mul(&mut self) -> Result<Expression, String> {
        let mut expression = self.unary()?;
        while matches!(
            self.peek().kind,
            TokenKind::Mul | TokenKind::Div | TokenKind::Mod
        ) {
            let op = match self.next().kind {
                TokenKind::Mul => BinaryOp::Mul,
                TokenKind::Div => BinaryOp::Div,
                TokenKind::Mod => BinaryOp::Mod,
                _ => unreachable!(),
            };
            let right = self.unary()?;
            expression = Expression::Binary {
                op,
                left: Box::new(expression),
                right: Box::new(right),
            };
        }
        Ok(expression)
    }

    /// `-`, `!`, `~`, or a postfix expression.
    fn unary(&mut self) -> Result<Expression, String> {
        Ok(match self.peek().kind {
            TokenKind::Sub => {
                self.next();
                Expression::Unary {
                    op: UnaryOp::Neg,
                    expression: Box::new(self.unary()?),
                }
            }
            TokenKind::Not => {
                self.next();
                Expression::Unary {
                    op: UnaryOp::Not,
                    expression: Box::new(self.unary()?),
                }
            }
            TokenKind::BitNot => {
                self.next();
                Expression::Unary {
                    op: UnaryOp::BitNot,
                    expression: Box::new(self.unary()?),
                }
            }
            _ => self.postfix()?,
        })
    }

    /// A call or a primary expression.
    fn postfix(&mut self) -> Result<Expression, String> {
        if self.consume(TokenKind::KwPrintf) {
            self.expect(TokenKind::LParen)?;
            let mut arguments = Vec::new();
            if !self.consume(TokenKind::RParen) {
                loop {
                    arguments.push(self.expression()?);
                    if !self.consume(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen)?;
            }
            return Ok(Expression::Call {
                name: PRINTF_NAME,
                arguments,
            });
        }
        let expression = self.primary()?;
        if self.consume(TokenKind::LParen) {
            let name = match &expression {
                Expression::Var(name) => *name,
                _ => {
                    return Err(alloc::format!(
                        "line {}: calling something that is not a function",
                        self.peek().line
                    ))
                }
            };
            let mut arguments = Vec::new();
            if !self.consume(TokenKind::RParen) {
                loop {
                    arguments.push(self.expression()?);
                    if !self.consume(TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(TokenKind::RParen)?;
            }
            return Ok(Expression::Call { name, arguments });
        }
        Ok(expression)
    }

    /// A literal, a string, a variable, or a parenthesised expression.
    fn primary(&mut self) -> Result<Expression, String> {
        let token = self.next();
        Ok(match token.kind {
            TokenKind::Integer => Expression::Lit(token.data),
            TokenKind::Str => Expression::Str(token.data as u32),
            TokenKind::CharLit => Expression::Lit(token.data),
            TokenKind::Ident => Expression::Var(token.data as u32),
            TokenKind::LParen => {
                let expression = self.expression()?;
                self.expect(TokenKind::RParen)?;
                expression
            }
            _ => return Err(alloc::format!(
                "line {}: expected an expression",
                token.line
            )),
        })
    }

    fn peek(&self) -> Token {
        self.tokens
            .get(self.at)
            .copied()
            .unwrap_or(Token::at(TokenKind::Eof, self.line(), 0))
    }

    fn line(&self) -> usize {
        self.tokens
            .get(self.at.saturating_sub(1))
            .map(|token| token.line)
            .unwrap_or(1)
    }

    fn next(&mut self) -> Token {
        let token = self.peek();
        self.at += 1;
        token
    }

    fn consume(&mut self, kind: TokenKind) -> bool {
        if self.peek().kind == kind {
            self.next();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind) -> Result<Token, String> {
        let token = self.next();
        if token.kind == kind {
            Ok(token)
        } else {
            Err(alloc::format!(
                "line {}: expected {:?}, found {:?}",
                token.line, kind, token.kind
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<u32, String> {
        let token = self.next();
        if let TokenKind::Ident = token.kind {
            Ok(token.data as u32)
        } else {
            Err(alloc::format!(
                "line {}: expected a name, found {:?}",
                token.line, token.kind
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Program {
        let (tokens, arena) = crate::lexer::Lexer::new(source).lex().unwrap();
        Parser::new(tokens, arena).parse().unwrap()
    }

    #[test]
    fn a_tiny_program() {
        let program = parse("int main() { return 42; }");
        assert_eq!(program.functions.len(), 1);
        let main = &program.functions[0];
        assert_eq!(
            main.name,
            program.strings.iter().position(|s| s == "main").unwrap() as u32
        );
        assert!(matches!(main.body, Statement::Block { .. }));
    }

    #[test]
    fn expressions_parse() {
        let program = parse("int f(int x, char y) { return x + y * 2 == 10 && z || !q; }");
        assert_eq!(program.functions.len(), 1);
    }

    #[test]
    fn control_flow_parses() {
        let source = "int main() {
            int i = 0;
            if (i == 0) {
                return 1;
            } else {
                while (i < 10) {
                    i = i + 1;
                }
            }
            for (int j = 0; j < 5; j = j + 1) {
            }
            return 0;
        }";
        let program = parse(source);
        assert_eq!(program.functions.len(), 1);
    }

    #[test]
    fn printf_parses() {
        let program = parse(r#"int main() { printf("hi %d\n", 5); return 0; }"#);
        assert_eq!(program.functions.len(), 1);
    }

    #[test]
    fn undeclared_return_type_is_an_error() {
        let (tokens, strings) = crate::lexer::Lexer::new("main() { }").lex().unwrap();
        assert!(Parser::new(tokens, strings).parse().is_err());
    }
}
