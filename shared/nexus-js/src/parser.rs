//! Tokens to a tree.
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use crate::lexer::{Spanned, Token};
use crate::Trouble;
pub type Program = Vec<Statement>;
#[derive(Debug, Clone)]
pub enum Statement {
    Variable { kind: VarKind, name: String, value: Option<Expression>, line: usize },
    Block(Program),
    If { condition: Expression, then: Box<Statement>, otherwise: Option<Box<Statement>>, line: usize },
    While { condition: Expression, body: Box<Statement>, line: usize },
    For { init: Option<ForInit>, condition: Option<Expression>, update: Option<Expression>, body: Box<Statement>, line: usize },
    ForOf { name: String, iterable: Expression, body: Box<Statement>, line: usize },
    Function { name: String, parameters: Vec<String>, body: Program, line: usize },
    Return { value: Option<Expression>, line: usize },
    Break { line: usize }, Continue { line: usize },
    Expression { expression: Expression, line: usize }, Empty { line: usize },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind { Var, Let, Const }
#[derive(Debug, Clone)]
pub enum ForInit { Variable(VarKind, String, Option<Expression>), Expression(Expression) }
#[derive(Debug, Clone)]
pub enum Expression {
    Number(f64), Str(String), Bool(bool), Null, Undefined, Name(String, usize),
    Unary { operator: Unary, of: Box<Expression>, line: usize },
    Binary { operator: Binary, left: Box<Expression>, right: Box<Expression>, line: usize },
    Assignment { target: AssignmentTarget, value: Box<Expression>, line: usize },
    Call { base: Box<Expression>, arguments: Vec<Expression>, line: usize },
    Member { base: Box<Expression>, property: String, line: usize },
    Index { base: Box<Expression>, index: Box<Expression>, line: usize },
    Array { elements: Vec<Expression>, line: usize },
    Object { entries: Vec<(String, Expression)>, line: usize },
    Function { name: Option<String>, parameters: Vec<String>, body: Program, line: usize },
}
#[derive(Debug, Clone)]
pub enum AssignmentTarget { Name(String), Member { base: Box<Expression>, property: String, line: usize } }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unary { Negate, Not }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binary {
    Add, Subtract, Multiply, Divide, Remainder, Equal, NotEqual, Less, LessOrEqual,
    Greater, GreaterOrEqual, LogicalOr, LogicalAnd,
}
pub fn parse(tokens: &[Spanned]) -> Result<Program, Trouble> {
    let mut parser = Parser { tokens, at: 0 }; let mut program = Vec::new();
    loop { match parser.peek() { Token::End=>break, Token::Semicolon=>{ let line=parser.line(); parser.take(); program.push(Statement::Empty{line}); } _=>program.push(parser.statement()?) } }
    Ok(program)
}
struct Parser<'a> { tokens: &'a [Spanned], at: usize }
impl Parser<'_> {
    fn peek(&self)->&Token { &self.tokens[self.at.min(self.tokens.len()-1)].token }
    fn line(&self)->usize { self.tokens[self.at.min(self.tokens.len()-1)].line }
    fn take(&mut self)->Token { let t=self.peek().clone(); if self.at<self.tokens.len()-1 { self.at+=1; } t }
    fn accept(&mut self, token:&Token)->bool { if self.peek()==token { self.take(); true } else { false } }
    fn want(&mut self, token:&Token, called:&str)->Result<(),Trouble>{ if self.accept(token){ Ok(()) } else { Err(Trouble::at(self.line(), alloc::format!("expected {called}, found {:?}", self.peek()))) } }
    fn block(&mut self)->Result<Program,Trouble>{ let mut out=Vec::new(); loop { match self.peek(){ Token::CloseBrace|Token::End=>return Ok(out), _=>out.push(self.statement()?) } } }
    fn statement(&mut self)->Result<Statement,Trouble> {
        let line=self.line();
        match self.peek() {
            Token::Var|Token::Let|Token::Const=>{
                let kind=match self.take(){ Token::Var=>VarKind::Var, Token::Let=>VarKind::Let, Token::Const=>VarKind::Const, _=>unreachable!() };
                let Token::Name(name)=self.take() else { return Err(Trouble::at(line,"a declaration wants a name")); };
                let value=if self.accept(&Token::Assign){ Some(self.expression()?) } else { None };
                if kind==VarKind::Const&&value.is_none(){ return Err(Trouble::at(line,"`const` requires an initializer")); }
                self.want(&Token::Semicolon,"`;`")?;
                Ok(Statement::Variable { kind, name, value, line })
            }
            Token::Function=>{
                self.take();
                let Token::Name(name)=self.take() else { return Err(Trouble::at(line,"`function` wants a name")); };
                self.want(&Token::OpenParen,"`(`")?;
                let parameters=self.parameters()?;
                self.want(&Token::OpenBrace,"`{`")?;
                let body=self.block()?;
                self.want(&Token::CloseBrace,"`}`")?;
                Ok(Statement::Function { name, parameters, body, line })
            }
            Token::Return=>{
                self.take();
                let value=match self.peek(){ Token::Semicolon|Token::CloseBrace=>None, _=>Some(self.expression()?) };
                self.want(&Token::Semicolon,"`;`")?;
                Ok(Statement::Return { value, line })
            }
            Token::If=>{
                self.take();
                self.want(&Token::OpenParen,"`(`")?;
                let condition=self.expression()?;
                self.want(&Token::CloseParen,"`)`")?;
                let then=Box::new(self.statement()?);
                let otherwise=if self.accept(&Token::Else){ Some(Box::new(self.statement()?)) } else { None };
                Ok(Statement::If { condition, then, otherwise, line })
            }
            Token::While=>{
                self.take();
                self.want(&Token::OpenParen,"`(`")?;
                let condition=self.expression()?;
                self.want(&Token::CloseParen,"`)`")?;
                let body=Box::new(self.statement()?);
                Ok(Statement::While { condition, body, line })
            }
            Token::For=>{
                self.take();
                self.want(&Token::OpenParen,"`(`")?;
                let mut init:Option<ForInit>=None; let mut condition:Option<Expression>=None; let mut update:Option<Expression>=None;
                match self.peek() {
                    Token::Semicolon=>{}
                    Token::Var|Token::Let|Token::Const=>{
                        let kind=match self.take(){ Token::Var=>VarKind::Var, Token::Let=>VarKind::Let, Token::Const=>VarKind::Const, _=>unreachable!() };
                        let Token::Name(name)=self.take() else { return Err(Trouble::at(line,"`for` wants a name")); };
                        if matches!(self.peek(), Token::Name(n) if n=="of") {
                            self.take(); let iterable=self.expression()?;
                            self.want(&Token::CloseParen,"`)`")?;
                            let body=Box::new(self.statement()?);
                            return Ok(Statement::ForOf { name, iterable, body, line });
                        }
                        let value=if self.accept(&Token::Assign){ Some(self.expression()?) } else { None };
                        self.want(&Token::Semicolon,"`;`")?;
                        init=Some(ForInit::Variable(kind, name, value));
                    }
                    _=>{
                        let expr=self.expression()?;
                        if matches!(self.peek(), Token::Name(n) if n=="of") {
                            let Expression::Name(name,_)=expr else { return Err(Trouble::at(line,"for-of expects a variable")); };
                            self.take(); let iterable=self.expression()?;
                            self.want(&Token::CloseParen,"`)`")?;
                            let body=Box::new(self.statement()?);
                            return Ok(Statement::ForOf { name, iterable, body, line });
                        }
                        self.want(&Token::Semicolon,"`;`")?;
                        init=Some(ForInit::Expression(expr));
                    }
                }
                if !self.accept(&Token::Semicolon){ condition=Some(self.expression()?); self.want(&Token::Semicolon,"`;`")?; }
                if !self.accept(&Token::CloseParen){ update=Some(self.expression()?); self.want(&Token::CloseParen,"`)`")?; }
                let body=Box::new(self.statement()?);
                Ok(Statement::For { init, condition, update, body, line })
            }
            Token::Break=>{ self.take(); self.want(&Token::Semicolon,"`;`")?; Ok(Statement::Break { line }) }
            Token::Continue=>{ self.take(); self.want(&Token::Semicolon,"`;`")?; Ok(Statement::Continue { line }) }
            Token::OpenBrace=>{
                self.take(); let body=self.block()?; self.want(&Token::CloseBrace,"`}`")?; Ok(Statement::Block(body))
            }
            Token::Semicolon=>{ let line=self.line(); self.take(); Ok(Statement::Empty { line }) }
            _=>{
                let expression=self.expression()?;
                self.want(&Token::Semicolon,"`;`")?;
                Ok(Statement::Expression { expression, line })
            }
        }
    }
    fn parameters(&mut self)->Result<Vec<String>,Trouble>{
        let mut out=Vec::new();
        while !self.accept(&Token::CloseParen) {
            let Token::Name(parameter)=self.take() else { return Err(Trouble::at(self.line(),"a parameter has to be a name")); };
            out.push(parameter);
            if !self.accept(&Token::Comma)&&self.peek()!=&Token::CloseParen { return Err(Trouble::at(self.line(),"expected `,` or `)`")); }
        }
        Ok(out)
    }
    fn expression(&mut self)->Result<Expression,Trouble>{ self.assignment() }
    fn assignment(&mut self)->Result<Expression,Trouble>{
        let line=self.line(); let left=self.logical_or()?;
        if self.accept(&Token::Assign) {
            let target=match left {
                Expression::Name(name,_)=>AssignmentTarget::Name(name),
                Expression::Member { base, property, line: mline }=>AssignmentTarget::Member { base, property, line: mline },
                _=>return Err(Trouble::at(line,"assignment target must be a name or a property")),
            };
            let value=self.assignment()?;
            return Ok(Expression::Assignment { target, value: Box::new(value), line });
        }
        Ok(left)
    }
    fn logical_or(&mut self)->Result<Expression,Trouble>{
        let mut left=self.logical_and()?;
        while self.peek()==&Token::LogicalOr { let line=self.line(); self.take(); let right=self.logical_and()?; left=Expression::Binary { operator: Binary::LogicalOr, left: Box::new(left), right: Box::new(right), line }; }
        Ok(left)
    }
    fn logical_and(&mut self)->Result<Expression,Trouble>{
        let mut left=self.equality()?;
        while self.peek()==&Token::LogicalAnd { let line=self.line(); self.take(); let right=self.equality()?; left=Expression::Binary { operator: Binary::LogicalAnd, left: Box::new(left), right: Box::new(right), line }; }
        Ok(left)
    }
    fn equality(&mut self)->Result<Expression,Trouble>{
        let mut left=self.relational()?;
        loop { let operator=match self.peek(){ Token::Equal=>Binary::Equal, Token::NotEqual=>Binary::NotEqual, _=>return Ok(left) }; let line=self.line(); self.take(); let right=self.relational()?; left=Expression::Binary { operator, left: Box::new(left), right: Box::new(right), line }; }
    }
    fn relational(&mut self)->Result<Expression,Trouble>{
        let mut left=self.additive()?;
        loop { let operator=match self.peek(){ Token::Less=>Binary::Less, Token::LessOrEqual=>Binary::LessOrEqual, Token::Greater=>Binary::Greater, Token::GreaterOrEqual=>Binary::GreaterOrEqual, _=>return Ok(left) }; let line=self.line(); self.take(); let right=self.additive()?; left=Expression::Binary { operator, left: Box::new(left), right: Box::new(right), line }; }
    }
    fn additive(&mut self)->Result<Expression,Trouble>{
        let mut left=self.multiplicative()?;
        loop { let operator=match self.peek(){ Token::Plus=>Binary::Add, Token::Minus=>Binary::Subtract, _=>return Ok(left) }; let line=self.line(); self.take(); let right=self.multiplicative()?; left=Expression::Binary { operator, left: Box::new(left), right: Box::new(right), line }; }
    }
    fn multiplicative(&mut self)->Result<Expression,Trouble>{
        let mut left=self.unary()?;
        loop { let operator=match self.peek(){ Token::Star=>Binary::Multiply, Token::Slash=>Binary::Divide, Token::Percent=>Binary::Remainder, _=>return Ok(left) }; let line=self.line(); self.take(); let right=self.unary()?; left=Expression::Binary { operator, left: Box::new(left), right: Box::new(right), line }; }
    }
    fn unary(&mut self)->Result<Expression,Trouble>{
        let line=self.line();
        let operator=match self.peek(){ Token::Minus=>Unary::Negate, Token::Not=>Unary::Not, _=>return self.call_member() };
        self.take(); let of=self.unary()?;
        Ok(Expression::Unary { operator, of: Box::new(of), line })
    }
    fn call_member(&mut self)->Result<Expression,Trouble>{
        let line=self.line(); let mut expression=self.primary()?;
        loop { match self.peek() {
            Token::OpenParen=>{
                self.take(); let mut arguments=Vec::new();
                while !self.accept(&Token::CloseParen) { arguments.push(self.expression()?); if !self.accept(&Token::Comma)&&self.peek()!=&Token::CloseParen { return Err(Trouble::at(self.line(),"expected `,` or `)`")); } }
                expression=Expression::Call { base: Box::new(expression), arguments, line };
            }
            Token::Dot=>{
                self.take(); let Token::Name(property)=self.take() else { return Err(Trouble::at(self.line(),"expected a property name")); };
                expression=Expression::Member { base: Box::new(expression), property, line };
            }
            Token::OpenBracket=>{
                self.take(); let index=self.expression()?;
                self.want(&Token::CloseBracket,"`]`")?;
                expression=Expression::Index { base: Box::new(expression), index: Box::new(index), line };
            }
            _=>return Ok(expression),
        } }
    }
    fn primary(&mut self)->Result<Expression,Trouble>{
        let line=self.line();
        let expression=match self.take() {
            Token::Number(v)=>Expression::Number(v), Token::Str(v)=>Expression::Str(v),
            Token::True=>Expression::Bool(true), Token::False=>Expression::Bool(false),
            Token::Null=>Expression::Null, Token::Undefined=>Expression::Undefined,
            Token::OpenParen=>{
                let saved=self.at;
                let mut params=Vec::new(); let mut ok=true;
                loop { match self.peek() {
                    Token::CloseParen=>{ self.take(); break; }
                    Token::Name(name)=>{ params.push(name.clone()); self.take(); if self.accept(&Token::CloseParen){ break; } if !self.accept(&Token::Comma){ ok=false; break; } }
                    _=>{ ok=false; break; }
                } }
                if ok&&self.accept(&Token::Arrow){ let body=self.arrow_body()?; Expression::Function { name: None, parameters: params, body, line } }
                else { self.at=saved; let inner=self.expression()?; self.want(&Token::CloseParen,"`)`")?; inner }
            }
            Token::OpenBracket=>{
                let mut elements=Vec::new();
                while !self.accept(&Token::CloseBracket){ elements.push(self.expression()?); if !self.accept(&Token::Comma)&&self.peek()!=&Token::CloseBracket { return Err(Trouble::at(self.line(),"expected `,` or `]`")); } }
                Expression::Array { elements, line }
            }
            Token::OpenBrace=>{
                let mut entries=Vec::new();
                while !self.accept(&Token::CloseBrace) {
                    let key=match self.take(){ Token::Name(k)=>k, Token::Str(k)=>k, other=>return Err(Trouble::at(line, alloc::format!("expected a property name, found {other:?}"))), };
                    self.want(&Token::Colon,"`:`")?;
                    let value=self.expression()?;
                    entries.push((key, value));
                    if !self.accept(&Token::Comma)&&self.peek()!=&Token::CloseBrace { return Err(Trouble::at(self.line(),"expected `,` or `}`")); }
                }
                Expression::Object { entries, line }
            }
            Token::Function=>{
                self.want(&Token::OpenParen,"`(`")?;
                let parameters=self.parameters()?;
                self.want(&Token::OpenBrace,"`{`")?;
                let body=self.block()?;
                self.want(&Token::CloseBrace,"`}`")?;
                Expression::Function { name: None, parameters, body, line }
            }
            Token::Name(name)=>{
                if self.accept(&Token::Arrow){ let body=self.arrow_body()?; return Ok(Expression::Function { name: None, parameters: alloc::vec![name], body, line }); }
                Expression::Name(name, line)
            }
            other=>return Err(Trouble::at(line, alloc::format!("expected a value, found {other:?}"))),
        };
        Ok(expression)
    }
    fn arrow_body(&mut self)->Result<Program,Trouble>{
        if self.accept(&Token::OpenBrace){ let body=self.block()?; self.want(&Token::CloseBrace,"`}`")?; Ok(body) }
        else { let expression=self.expression()?; Ok(alloc::vec![Statement::Return { value: Some(expression), line: self.line() }]) }
    }
}
