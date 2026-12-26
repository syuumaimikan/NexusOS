//! Tokens to a tree.
//!
//! Recursive descent: one function per level of the grammar, and the call
//! order *is* the precedence table. Every statement sits on its own line and
//! every block sits between an `Indent` and its matching `Dedent`.

use alloc::boxed::Box;
use alloc::string::String;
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
    /// `name = value` or `name[index] = value`.
    Assign {
        target: Target,
        value: Expression,
        line: usize,
    },
    /// `if condition: .. elif condition: .. else: ..`
    If {
        condition: Expression,
        then: Program,
        otherwise: Program,
        line: usize,
    },
    /// `while condition: ..`
    While {
        condition: Expression,
        body: Program,
        line: usize,
    },
    /// `for target in iterable: ..`
    For {
        target: String,
        iterable: Expression,
        body: Program,
        line: usize,
    },
    /// `def name(parameters): ..`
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
    /// `pass`.
    Pass {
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
}

#[derive(Debug, Clone)]
pub enum Target {
    Name(String),
    /// `name[index]`
    Subscript {
        name: String,
        index: Expression,
        line: usize,
    },
}

#[derive(Debug, Clone)]
pub enum Expression {
    Int(i64),
    Str(String),
    Bool(bool),
    None,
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
    Call {
        name: String,
        arguments: Vec<Expression>,
        line: usize,
    },
    /// `base(arguments)`: the base is evaluated and then called.
    CallValue {
        base: Box<Expression>,
        arguments: Vec<Expression>,
        line: usize,
    },
    List {
        elements: Vec<Expression>,
        line: usize,
    },
    Dict {
        entries: Vec<(Expression, Expression)>,
        line: usize,
    },
    /// `base[index]`.
    Subscript {
        base: Box<Expression>,
        index: Box<Expression>,
        line: usize,
    },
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
    FloorDiv,
    Remainder,
    Power,
    Equal,
    NotEqual,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
    And,
    Or,
}

/// Turn tokens into a program.
///
/// # Errors
///
/// The first thing that does not fit, with the line it was on.
pub fn parse(tokens: &[Spanned]) -> Result<Program, Trouble> {
    let mut parser = Parser { tokens, at: 0 };
    let program = parser.block(&[])?;
    while parser.accept(&Token::Dedent) {}
    parser.want(&Token::End, "the end of the program")?;
    Ok(program)
}

struct Parser<'a> {
    tokens: &'a [Spanned],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> &Token {
        &self.tokens[self.at.min(self.tokens.len() - 1)].token
    }

    fn line(&self) -> usize {
        self.tokens[self.at.min(self.tokens.len() - 1)].line
    }

    fn take(&mut self) -> Token {
        let token = self.peek().clone();
        if self.at < self.tokens.len() - 1 {
            self.at += 1;
        }
        token
    }

    fn accept(&mut self, token: &Token) -> bool {
        if self.peek() == token {
            self.take();
            return true;
        }
        false
    }

    fn want(&mut self, token: &Token, called: &str) -> Result<(), Trouble> {
        if self.accept(token) {
            return Ok(());
        }
        Err(Trouble::at(
            self.line(),
            alloc::format!("expected {called}, found {:?}", self.peek()),
        ))
    }

    /// Statements until a `Dedent`, `End`, or one of `stop`.
    fn block(&mut self, stop: &[Token]) -> Result<Program, Trouble> {
        let mut out = Vec::new();
        loop {
            match self.peek() {
                Token::End | Token::Dedent => return Ok(out),
                token if stop.contains(token) => return Ok(out),
                _ => out.push(self.statement()?),
            }
        }
    }

    /// An indented block: `Indent`, statements, `Dedent`.
    fn indented(&mut self) -> Result<Program, Trouble> {
        self.want(&Token::Indent, "an indented block")?;
        let body = self.block(&[Token::Dedent])?;
        if body.is_empty() {
            return Err(Trouble::at(self.line(), "expected an indented block"));
        }
        self.want(&Token::Dedent, "the end of the block")?;
        Ok(body)
    }

    fn statement(&mut self) -> Result<Statement, Trouble> {
        let line = self.line();
        match self.peek().clone() {
            Token::If => {
                self.take();
                let condition = self.expression()?;
                self.want(&Token::Colon, "`:`")?;
                let then = self.indented()?;
                let mut elifs: Vec<(Expression, Program)> = Vec::new();
                while self.accept(&Token::Elif) {
                    let condition = self.expression()?;
                    self.want(&Token::Colon, "`:`")?;
                    let branch = self.indented()?;
                    elifs.push((condition, branch));
                }
                let mut otherwise = if self.accept(&Token::Else) {
                    self.want(&Token::Colon, "`:`")?;
                    self.indented()?
                } else {
                    Vec::new()
                };
                // An `elif` is an `if` nested in the `otherwise` of the one
                // before it, so the chain is built from the last branch back
                // to the first: only the final `otherwise` runs when nothing
                // above it matched.
                for (condition, then) in elifs.iter().rev() {
                    otherwise = alloc::vec![Statement::If {
                        condition: condition.clone(),
                        then: then.clone(),
                        otherwise,
                        line,
                    }];
                }
                Ok(Statement::If {
                    condition,
                    then,
                    otherwise,
                    line,
                })
            }
            Token::While => {
                self.take();
                let condition = self.expression()?;
                self.want(&Token::Colon, "`:`")?;
                let body = self.indented()?;
                Ok(Statement::While {
                    condition,
                    body,
                    line,
                })
            }
            Token::For => {
                self.take();
                let Token::Name(target) = self.take() else {
                    return Err(Trouble::at(line, "`for` wants a name"));
                };
                self.want(&Token::In, "`in`")?;
                let iterable = self.expression()?;
                self.want(&Token::Colon, "`:`")?;
                let body = self.indented()?;
                Ok(Statement::For {
                    target,
                    iterable,
                    body,
                    line,
                })
            }
            Token::Def => {
                self.take();
                let Token::Name(name) = self.take() else {
                    return Err(Trouble::at(line, "`def` wants a name"));
                };
                self.want(&Token::OpenParen, "`(`")?;
                let mut parameters = Vec::new();
                while !self.accept(&Token::CloseParen) {
                    let Token::Name(parameter) = self.take() else {
                        return Err(Trouble::at(line, "a parameter has to be a name"));
                    };
                    parameters.push(parameter);
                    if !self.accept(&Token::Comma) && self.peek() != &Token::CloseParen {
                        return Err(Trouble::at(self.line(), "expected `,` or `)`"));
                    }
                }
                self.want(&Token::Colon, "`:`")?;
                let body = self.indented()?;
                Ok(Statement::Function {
                    name,
                    parameters,
                    body,
                    line,
                })
            }
            Token::Return => {
                self.take();
                let value = match self.peek() {
                    Token::Dedent
                    | Token::End
                    | Token::If
                    | Token::Elif
                    | Token::Else
                    | Token::While
                    | Token::For
                    | Token::Def
                    | Token::Return
                    | Token::Pass
                    | Token::Break
                    | Token::Continue => None,
                    _ => Some(self.expression()?),
                };
                Ok(Statement::Return { value, line })
            }
            Token::Pass => {
                self.take();
                Ok(Statement::Pass { line })
            }
            Token::Break => {
                self.take();
                Ok(Statement::Break { line })
            }
            Token::Continue => {
                self.take();
                Ok(Statement::Continue { line })
            }
            Token::Name(name) => {
                // A name followed by `=` or `[` is an assignment; otherwise it
                // is an expression statement. One token of look-ahead tells
                // them apart, which is why `=` is not an operator here.
                let next = self
                    .tokens
                    .get(self.at + 1)
                    .map(|spanned| &spanned.token);
                if matches!(next, Some(Token::Assign) | Some(Token::OpenBracket)) {
                    self.take();
                    if self.accept(&Token::Assign) {
                        let value = self.expression()?;
                        return Ok(Statement::Assign {
                            target: Target::Name(name),
                            value,
                            line,
                        });
                    }
                    self.want(&Token::OpenBracket, "`[`")?;
                    let index = self.expression()?;
                    self.want(&Token::CloseBracket, "`]`")?;
                    self.want(&Token::Assign, "`=`")?;
                    let value = self.expression()?;
                    return Ok(Statement::Assign {
                        target: Target::Subscript {
                            name,
                            index,
                            line,
                        },
                        value,
                        line,
                    });
                }
                let value = self.expression()?;
                Ok(Statement::Expr { expression: value, line })
            }
            _ => {
                let value = self.expression()?;
                Ok(Statement::Expr { expression: value, line })
            }
        }
    }

    // The precedence table, lowest first. Each level calls the next and then
    // loops on its own operators, so the order of these functions *is* the
    // table -- there is no second place for it to disagree with.

    fn expression(&mut self) -> Result<Expression, Trouble> {
        self.or()
    }

    fn or(&mut self) -> Result<Expression, Trouble> {
        let mut left = self.and()?;
        while self.peek() == &Token::Or {
            let line = self.line();
            self.take();
            let right = self.and()?;
            left = Expression::Binary {
                operator: Binary::Or,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Expression, Trouble> {
        let mut left = self.not()?;
        while self.peek() == &Token::And {
            let line = self.line();
            self.take();
            let right = self.not()?;
            left = Expression::Binary {
                operator: Binary::And,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
        Ok(left)
    }

    fn not(&mut self) -> Result<Expression, Trouble> {
        if self.accept(&Token::Not) {
            let line = self.line();
            let of = self.not()?;
            return Ok(Expression::Unary {
                operator: Unary::Not,
                of: Box::new(of),
                line,
            });
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Result<Expression, Trouble> {
        let mut left = self.sum()?;
        loop {
            let operator = match self.peek() {
                Token::Equal => Binary::Equal,
                Token::NotEqual => Binary::NotEqual,
                Token::Less => Binary::Less,
                Token::LessOrEqual => Binary::LessOrEqual,
                Token::Greater => Binary::Greater,
                Token::GreaterOrEqual => Binary::GreaterOrEqual,
                _ => return Ok(left),
            };
            let line = self.line();
            self.take();
            let right = self.sum()?;
            left = Expression::Binary {
                operator,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
    }

    fn sum(&mut self) -> Result<Expression, Trouble> {
        let mut left = self.product()?;
        loop {
            let operator = match self.peek() {
                Token::Plus => Binary::Add,
                Token::Minus => Binary::Subtract,
                _ => return Ok(left),
            };
            let line = self.line();
            self.take();
            let right = self.product()?;
            left = Expression::Binary {
                operator,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
    }

    fn product(&mut self) -> Result<Expression, Trouble> {
        let mut left = self.power()?;
        loop {
            let operator = match self.peek() {
                Token::Star => Binary::Multiply,
                Token::Slash => Binary::Divide,
                Token::SlashSlash => Binary::FloorDiv,
                Token::Percent => Binary::Remainder,
                _ => return Ok(left),
            };
            let line = self.line();
            self.take();
            let right = self.power()?;
            left = Expression::Binary {
                operator,
                left: Box::new(left),
                right: Box::new(right),
                line,
            };
        }
    }

    /// `**` binds to the right: `2 ** 3 ** 2` is `2 ** (3 ** 2)`, and unary
    /// minus binds looser than it on the left, so `-2 ** 2` is `-(2 ** 2)`.
    fn power(&mut self) -> Result<Expression, Trouble> {
        let base = self.unary()?;
        if self.accept(&Token::StarStar) {
            let line = self.line();
            let exponent = self.power()?;
            return Ok(Expression::Binary {
                operator: Binary::Power,
                left: Box::new(base),
                right: Box::new(exponent),
                line,
            });
        }
        Ok(base)
    }

    fn unary(&mut self) -> Result<Expression, Trouble> {
        let line = self.line();
        let operator = match self.peek() {
            Token::Minus => Unary::Negate,
            _ => return self.primary(),
        };
        self.take();
        let of = self.power()?;
        Ok(Expression::Unary {
            operator,
            of: Box::new(of),
            line,
        })
    }

    /// A literal, a name, a parenthesised expression, a list or a dictionary,
    /// followed by any number of calls and subscripts.
    fn primary(&mut self) -> Result<Expression, Trouble> {
        let line = self.line();
        let mut expression = match self.take() {
            Token::Int(value) => Expression::Int(value),
            Token::Str(value) => Expression::Str(value),
            Token::True => Expression::Bool(true),
            Token::False => Expression::Bool(false),
            Token::None => Expression::None,
            Token::OpenParen => {
                let inner = self.expression()?;
                self.want(&Token::CloseParen, "`)`")?;
                inner
            }
            Token::OpenBracket => {
                let mut elements = Vec::new();
                while !self.accept(&Token::CloseBracket) {
                    elements.push(self.expression()?);
                    if !self.accept(&Token::Comma) && self.peek() != &Token::CloseBracket {
                        return Err(Trouble::at(self.line(), "expected `,` or `]`"));
                    }
                }
                Expression::List {
                    elements,
                    line,
                }
            }
            Token::OpenBrace => {
                let mut entries = Vec::new();
                while !self.accept(&Token::CloseBrace) {
                    let key = self.expression()?;
                    self.want(&Token::Colon, "`:`")?;
                    let value = self.expression()?;
                    entries.push((key, value));
                    if !self.accept(&Token::Comma) && self.peek() != &Token::CloseBrace {
                        return Err(Trouble::at(self.line(), "expected `,` or `}`"));
                    }
                }
                Expression::Dict { entries, line }
            }
            Token::Name(name) => {
                if !self.accept(&Token::OpenParen) {
                    Expression::Name(name, line)
                } else {
                    let mut arguments = Vec::new();
                    while !self.accept(&Token::CloseParen) {
                        arguments.push(self.expression()?);
                        if !self.accept(&Token::Comma) && self.peek() != &Token::CloseParen {
                            return Err(Trouble::at(self.line(), "expected `,` or `)`"));
                        }
                    }
                    Expression::Call {
                        name,
                        arguments,
                        line,
                    }
                }
            }
            other => {
                return Err(Trouble::at(
                    line,
                    alloc::format!("expected a value, found {other:?}"),
                ));
            }
        };

        loop {
            match self.peek() {
                Token::OpenBracket => {
                    self.take();
                    let index = self.expression()?;
                    self.want(&Token::CloseBracket, "`]`")?;
                    expression = Expression::Subscript {
                        base: Box::new(expression),
                        index: Box::new(index),
                        line,
                    };
                }
                Token::OpenParen => {
                    self.take();
                    let mut arguments = Vec::new();
                    while !self.accept(&Token::CloseParen) {
                        arguments.push(self.expression()?);
                        if !self.accept(&Token::Comma) && self.peek() != &Token::CloseParen {
                            return Err(Trouble::at(self.line(), "expected `,` or `)`"));
                        }
                    }
                    expression = Expression::CallValue {
                        base: Box::new(expression),
                        arguments,
                        line,
                    };
                }
                _ => return Ok(expression),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::lex;

    fn tree(source: &str) -> Program {
        parse(&lex(source).expect("should lex")).expect("should parse")
    }

    #[test]
    fn multiplication_binds_tighter_than_addition() {
        let program = tree("x = 1 + 2 * 3");
        let Statement::Assign { value, .. } = &program[0] else {
            panic!("expected an assignment");
        };
        let Expression::Binary {
            operator: Binary::Add,
            right,
            ..
        } = value
        else {
            panic!("the top should be the addition, was {value:?}");
        };
        assert!(matches!(
            **right,
            Expression::Binary {
                operator: Binary::Multiply,
                ..
            }
        ));
    }

    #[test]
    fn power_binds_to_the_right() {
        let program = tree("x = 2 ** 3 ** 2");
        let Statement::Assign { value, .. } = &program[0] else {
            panic!("expected an assignment");
        };
        assert!(matches!(
            value,
            Expression::Binary {
                operator: Binary::Power,
                right,
                ..
            } if matches!(**right, Expression::Binary { operator: Binary::Power, .. })
        ));
    }

    #[test]
    fn unary_minus_binds_looser_than_power() {
        let program = tree("x = -2 ** 2");
        let Statement::Assign { value, .. } = &program[0] else {
            panic!("expected an assignment");
        };
        assert!(matches!(
            value,
            Expression::Unary {
                operator: Unary::Negate,
                ..
            }
        ));
    }

    #[test]
    fn a_name_followed_by_assign_is_an_assignment() {
        assert!(matches!(tree("x = 1")[0], Statement::Assign { .. }));
        assert!(matches!(tree("x[0] = 1")[0], Statement::Assign { .. }));
        assert!(matches!(tree("x")[0], Statement::Expr { .. }));
    }

    #[test]
    fn elif_is_a_nested_if_in_otherwise() {
        let program = tree("if a:\n    pass\nelif b:\n    pass");
        let Statement::If { otherwise, .. } = &program[0] else {
            panic!("expected an if");
        };
        assert_eq!(otherwise.len(), 1);
        assert!(matches!(otherwise[0], Statement::If { .. }));
    }

    #[test]
    fn an_unexpected_indent_is_refused() {
        let tokens = lex("x = 1\n  y = 2\n").expect("should lex");
        let trouble = parse(&tokens).expect_err("an indent needs a header line");
        assert_eq!(trouble.line, 2);
    }
}
