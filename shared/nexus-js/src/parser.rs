//! Tokens to a tree.
//!
//! Recursive descent: one function per level of the grammar, and the call
//! order *is* the precedence table. Statements end at a semicolon or at a
//! closing brace.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::lexer::{Spanned, Token};
use crate::Trouble;

/// What a program is.
pub type Program = Vec<Statement>;

#[derive(Debug, Clone)]
pub enum Statement {
    /// An expression on its own, for its effect. A call, in practice.
    Expr {
        expression: Expression,
        line: usize,
    },
    /// `let name = value` or `var name = value`.
    VarDecl {
        kind: Token,
        name: String,
        value: Option<Expression>,
        line: usize,
    },
    /// `name = value` or `obj.prop = value`.
    Assign {
        target: Target,
        value: Expression,
        line: usize,
    },
    /// `if (condition) then else else?`
    If {
        condition: Expression,
        then: Program,
        otherwise: Option<Program>,
        line: usize,
    },
    /// `while (condition) body`
    While {
        condition: Expression,
        body: Program,
        line: usize,
    },
    /// `for (init?; condition?; update?) body`
    For {
        init: Option<Box<Statement>>,
        condition: Option<Expression>,
        update: Option<Box<Statement>>,
        body: Program,
        line: usize,
    },
    /// `function name(params) { body }`
    Function {
        name: String,
        parameters: Vec<String>,
        body: Program,
        line: usize,
    },
    /// `return` or `return value`.
    Return {
        value: Option<Expression>,
        line: usize,
    },
    /// `break`.
    Break {
        line: usize,
    },
    /// `continue`.
    Continue {
        line: usize,
    },
    /// `{ statements }`
    Block {
        body: Program,
        line: usize,
    },
}

#[derive(Debug, Clone)]
pub enum Target {
    Name(String),
    /// `obj.prop`
    Member {
        object: Box<Expression>,
        property: String,
        line: usize,
    },
}

#[derive(Debug, Clone)]
pub enum Expression {
    Number(f64, usize),
    Str(String, usize),
    Bool(bool, usize),
    Null(usize),
    Name(String, usize),
    Unary {
        operator: Unary,
        of: Box<Expression>,
        line: usize,
    },
    Binary {
        operator: Binary,
        left: Box<Expression>,
        right: Box<Expression>,
        line: usize,
    },
    /// `callee(arguments)` or `obj.prop(arguments)`.
    Call {
        callee: Box<Expression>,
        arguments: Vec<Expression>,
        line: usize,
    },
    /// `obj.prop`.
    Member {
        object: Box<Expression>,
        property: String,
        line: usize,
    },
}

impl Expression {
    pub fn line(&self) -> usize {
        match self {
            Expression::Number(_, line)
            | Expression::Str(_, line)
            | Expression::Bool(_, line)
            | Expression::Null(line)
            | Expression::Name(_, line)
            | Expression::Unary { line, .. }
            | Expression::Binary { line, .. }
            | Expression::Call { line, .. }
            | Expression::Member { line, .. } => *line,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unary {
    Negate,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binary {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    And,
    Or,
}

/// A position and an error are reported together.
struct Parser {
    tokens: Vec<Spanned>,
    pos: usize,
}

impl Parser {
    fn new(tokens: Vec<Spanned>) -> Self {
        Self { tokens, pos: 0 }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos].token
    }

    fn line_of(&self) -> usize {
        self.tokens[self.pos].line
    }

    fn advance(&mut self) -> Spanned {
        let token = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        token
    }

    fn expect(&mut self, wanted: Token) -> Result<(), Trouble> {
        match self.peek() {
            token if *token == wanted => {
                self.advance();
                Ok(())
            }
            token => Err(Trouble::at(
                self.line_of(),
                format!("expected {wanted:?}, found {token:?}"),
            )),
        }
    }

    /// A semicolon, or the end of a block or program.
    fn end_of_statement(&mut self) -> Result<(), Trouble> {
        match self.peek() {
            Token::Semicolon => {
                self.advance();
                Ok(())
            }
            Token::CloseBrace | Token::End => Ok(()),
            other => Err(Trouble::at(
                self.line_of(),
                format!("expected ';', found {other:?}"),
            )),
        }
    }

    fn is_binary(token: &Token) -> bool {
        matches!(
            token,
            Token::LogicalOr
                | Token::LogicalAnd
                | Token::Equal
                | Token::NotEqual
                | Token::Less
                | Token::LessOrEqual
                | Token::Greater
                | Token::GreaterOrEqual
                | Token::Plus
                | Token::Minus
                | Token::Star
                | Token::Slash
                | Token::Percent
        )
    }

    fn precedence(token: &Token) -> usize {
        match token {
            Token::LogicalOr => 1,
            Token::LogicalAnd => 2,
            Token::Equal | Token::NotEqual => 3,
            Token::Less | Token::LessOrEqual | Token::Greater | Token::GreaterOrEqual => 4,
            Token::Plus | Token::Minus => 5,
            Token::Star | Token::Slash | Token::Percent => 6,
            _ => 0,
        }
    }

    pub fn parse(tokens: &[Spanned]) -> Result<Program, Trouble> {
        let last_line = tokens.last().map(|t| t.line).unwrap_or(1);
        let mut tokens = tokens.to_vec();
        tokens.push(Spanned {
            token: Token::End,
            line: last_line,
        });
        let mut this = Self::new(tokens);
        let mut body = Vec::new();
        while *this.peek() != Token::End {
            body.push(this.parse_statement()?);
        }
        Ok(body)
    }

    fn parse_statement(&mut self) -> Result<Statement, Trouble> {
        let line = self.line_of();
        match self.peek() {
            Token::Let | Token::Const | Token::Var => self.var_decl(),
            Token::If => self.if_stmt(),
            Token::While => self.while_stmt(),
            Token::For => self.for_stmt(),
            Token::Function => self.function_decl(),
            Token::Return => self.return_stmt(),
            Token::Break => {
                let _ = self.advance();
                self.end_of_statement()?;
                Ok(Statement::Break { line })
            }
            Token::Continue => {
                let _ = self.advance();
                self.end_of_statement()?;
                Ok(Statement::Continue { line })
            }
            Token::OpenBrace => {
                let _ = self.advance();
                let mut body = Vec::new();
                while *self.peek() != Token::CloseBrace && *self.peek() != Token::End {
                    body.push(self.parse_statement()?);
                }
                self.expect(Token::CloseBrace)?;
                Ok(Statement::Block { body, line })
            }
            _ => {
                let first = self.parse_expression()?;
                if matches!(self.peek(), Token::Assign) && is_assignable(&first) {
                    let target = target_of(first)?;
                    let _ = self.advance();
                    let value = self.parse_expression()?;
                    self.end_of_statement()?;
                    Ok(Statement::Assign {
                        target,
                        value,
                        line,
                    })
                } else {
                    self.end_of_statement()?;
                    Ok(Statement::Expr { expression: first, line })
                }
            }
        }
    }

    fn var_decl(&mut self) -> Result<Statement, Trouble> {
        let kind = self.advance().token;
        let line = self.line_of();
        let name = match self.advance().token {
            Token::Name(name) => name,
            token => return Err(Trouble::at(line, format!("expected a name, found {token:?}"))),
        };
        let value = if matches!(self.peek(), Token::Assign) {
            let _ = self.advance();
            Some(self.parse_expression()?)
        } else {
            None
        };
        self.end_of_statement()?;
        Ok(Statement::VarDecl {
            kind,
            name,
            value,
            line,
        })
    }

    fn if_stmt(&mut self) -> Result<Statement, Trouble> {
        let _ = self.advance();
        let line = self.line_of();
        self.expect(Token::OpenParen)?;
        let condition = self.parse_expression()?;
        self.expect(Token::CloseParen)?;
        let then = self.parse_statement_or_block()?;
        let otherwise = if matches!(self.peek(), Token::Else) {
            let _ = self.advance();
            Some(self.parse_statement_or_block()?)
        } else {
            None
        };
        Ok(Statement::If {
            condition,
            then,
            otherwise,
            line,
        })
    }

    fn while_stmt(&mut self) -> Result<Statement, Trouble> {
        let _ = self.advance();
        let line = self.line_of();
        self.expect(Token::OpenParen)?;
        let condition = self.parse_expression()?;
        self.expect(Token::CloseParen)?;
        let body = self.parse_statement_or_block()?;
        Ok(Statement::While {
            condition,
            body,
            line,
        })
    }

    fn for_stmt(&mut self) -> Result<Statement, Trouble> {
        let _ = self.advance();
        let line = self.line_of();
        self.expect(Token::OpenParen)?;
        let init = if matches!(self.peek(), Token::Semicolon) {
            None
        } else if matches!(self.peek(), Token::Let | Token::Const | Token::Var) {
            Some(Box::new(self.var_decl()?))
        } else {
            let expr = self.parse_expression()?;
            self.end_of_statement()?;
            Some(Box::new(Statement::Expr { expression: expr, line }))
        };
        let condition = if matches!(self.peek(), Token::Semicolon) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(Token::Semicolon)?;
        // The update may be a plain expression or an assignment such as
        // `i = i + 1`. Parse the left-hand side first, then check for `=`.
        let update = if matches!(self.peek(), Token::CloseParen) {
            None
        } else {
            let first_line = self.line_of();
            let first = self.parse_expression()?;
            if matches!(self.peek(), Token::Assign) && is_assignable(&first) {
                let target = target_of(first)?;
                let _ = self.advance();
                let value = self.parse_expression()?;
                Some(Box::new(Statement::Assign {
                    target,
                    value,
                    line: first_line,
                }))
            } else {
                Some(Box::new(Statement::Expr {
                    expression: first,
                    line: first_line,
                }))
            }
        };
        self.expect(Token::CloseParen)?;
        let body = self.parse_statement_or_block()?;
        Ok(Statement::For {
            init,
            condition,
            update,
            body,
            line,
        })
    }

    fn function_decl(&mut self) -> Result<Statement, Trouble> {
        let _ = self.advance();
        let line = self.line_of();
        let name = match self.advance().token {
            Token::Name(name) => name,
            token => return Err(Trouble::at(line, format!("expected a name, found {token:?}"))),
        };
        self.expect(Token::OpenParen)?;
        let mut parameters = Vec::new();
        while !matches!(self.peek(), Token::CloseParen) {
            match self.advance().token {
                Token::Name(parameter) => parameters.push(parameter),
                token => {
                    return Err(Trouble::at(
                        line,
                        format!("expected a parameter, found {token:?}"),
                    ))
                }
            }
            if matches!(self.peek(), Token::Comma) {
                let _ = self.advance();
            }
        }
        self.expect(Token::CloseParen)?;
        let body = self.parse_statement_or_block()?;
        Ok(Statement::Function {
            name,
            parameters,
            body,
            line,
        })
    }

    fn return_stmt(&mut self) -> Result<Statement, Trouble> {
        let _ = self.advance();
        let line = self.line_of();
        let value = if matches!(
            self.peek(),
            Token::Semicolon | Token::CloseBrace | Token::End
        ) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.end_of_statement()?;
        Ok(Statement::Return { value, line })
    }

    /// A single statement, or a braced block.
    fn parse_statement_or_block(&mut self) -> Result<Program, Trouble> {
        if matches!(self.peek(), Token::OpenBrace) {
            let _ = self.advance();
            let mut body = Vec::new();
            while *self.peek() != Token::CloseBrace && *self.peek() != Token::End {
                body.push(self.parse_statement()?);
            }
            self.expect(Token::CloseBrace)?;
            Ok(body)
        } else {
            Ok(vec![self.parse_statement()?])
        }
    }

    fn parse_expression(&mut self) -> Result<Expression, Trouble> {
        self.parse_binary(0)
    }

    fn parse_binary(&mut self, min_precedence: usize) -> Result<Expression, Trouble> {
        let mut left = self.parse_unary()?;
        let mut left_line = left.line();
        loop {
            let token = self.peek();
            let Some(precedence) = binary_precedence(token) else {
                break;
            };
            if precedence < min_precedence {
                break;
            }
            let operator = binary_operator(token)?;
            let _ = self.advance();
            let mut right = self.parse_binary(precedence + 1)?;
            while let Some(next) = binary_precedence(self.peek()) {
                if next <= precedence {
                    break;
                }
                right = self.parse_binary(next)?;
            }
            left = Expression::Binary {
                operator,
                left: Box::new(left),
                right: Box::new(right),
                line: left_line,
            };
            left_line = left.line();
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expression, Trouble> {
        let line = self.line_of();
        match self.peek() {
            Token::Plus => {
                let _ = self.advance();
                self.parse_unary()
            }
            Token::Minus => {
                let _ = self.advance();
                let of = self.parse_unary()?;
                Ok(Expression::Unary {
                    operator: Unary::Negate,
                    of: Box::new(of),
                    line,
                })
            }
            Token::Not => {
                let _ = self.advance();
                let of = self.parse_unary()?;
                Ok(Expression::Unary {
                    operator: Unary::Not,
                    of: Box::new(of),
                    line,
                })
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expression, Trouble> {
        let mut expression = self.parse_primary()?;
        loop {
            match self.peek() {
                Token::OpenParen => {
                    let _ = self.advance();
                    let mut arguments = Vec::new();
                    while !matches!(self.peek(), Token::CloseParen) {
                        arguments.push(self.parse_expression()?);
                        if matches!(self.peek(), Token::Comma) {
                            let _ = self.advance();
                        }
                    }
                    self.expect(Token::CloseParen)?;
                    let line = expression.line();
                    expression = Expression::Call {
                        callee: Box::new(expression),
                        arguments,
                        line,
                    };
                }
                Token::Dot => {
                    let _ = self.advance();
                    let property = match self.advance().token {
                        Token::Name(property) => property,
                        token => {
                            return Err(Trouble::at(
                                self.line_of(),
                                format!("expected a property name, found {token:?}"),
                            ))
                        }
                    };
                    let line = expression.line();
                    expression = Expression::Member {
                        object: Box::new(expression),
                        property,
                        line,
                    };
                }
                _ => break,
            }
        }
        Ok(expression)
    }

    fn parse_primary(&mut self) -> Result<Expression, Trouble> {
        let line = self.line_of();
        let token = self.advance().token;
        Ok(match token {
            Token::Number(value) => Expression::Number(value, line),
            Token::Str(text) => Expression::Str(text, line),
            Token::True => Expression::Bool(true, line),
            Token::False => Expression::Bool(false, line),
            Token::Null => Expression::Null(line),
            Token::Name(name) => Expression::Name(name, line),
            Token::OpenParen => {
                let expression = self.parse_expression()?;
                self.expect(Token::CloseParen)?;
                expression
            }
            token => {
                return Err(Trouble::at(
                    line,
                    format!("expected an expression, found {token:?}"),
                ))
            }
        })
    }
}

fn is_assignable(expression: &Expression) -> bool {
    matches!(
        expression,
        Expression::Name(..) | Expression::Member { .. }
    )
}

fn target_of(expression: Expression) -> Result<Target, Trouble> {
    match expression {
        Expression::Name(name, _line) => Ok(Target::Name(name)),
        Expression::Member {
            object,
            property,
            line,
        } => Ok(Target::Member {
            object,
            property,
            line,
        }),
        _ => Err(Trouble::at(0, "cannot assign to that")),
    }
}

fn binary_precedence(token: &Token) -> Option<usize> {
    if Parser::is_binary(token) {
        Some(Parser::precedence(token))
    } else {
        None
    }
}

fn binary_operator(token: &Token) -> Result<Binary, Trouble> {
    Ok(match token {
        Token::Plus => Binary::Add,
        Token::Minus => Binary::Subtract,
        Token::Star => Binary::Multiply,
        Token::Slash => Binary::Divide,
        Token::Percent => Binary::Remainder,
        Token::Equal => Binary::Equal,
        Token::NotEqual => Binary::NotEqual,
        Token::Less => Binary::Less,
        Token::LessOrEqual => Binary::LessOrEqual,
        Token::Greater => Binary::Greater,
        Token::GreaterOrEqual => Binary::GreaterOrEqual,
        Token::LogicalAnd => Binary::And,
        Token::LogicalOr => Binary::Or,
        token => return Err(Trouble::at(0, format!("not an operator: {token:?}"))),
    })
}

/// エントリポイント: トークン列をプログラム木に変換する。
pub fn parse(tokens: &[Spanned]) -> Result<Program, Trouble> {
    Parser::parse(tokens)
}
