//! Walking the tree.
use alloc::rc::Rc;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::cell::RefCell;
use crate::parser::{Binary, Expression, Program, Statement, AssignmentTarget, Unary, VarKind};
use crate::value::Value;
use crate::Trouble;
const DEEPEST: usize = 64;
const MOST_STEPS: u64 = 10_000_000;
enum Flow { Normal, Return(Value), Break, Continue }
struct Frame { locals: Vec<(String, Value, BindingKind)> }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BindingKind { Var, Let, Const }
impl Frame { fn new() -> Self { Self { locals: Vec::new() } } }
pub struct Interpreter<'a> {
    frames: Vec<Frame>, output: Vec<String>, console: &'a dyn Fn(&str), depth: usize, steps: u64,
}
impl<'a> Interpreter<'a> {
    #[must_use] pub fn new(console: &'a dyn Fn(&str)) -> Self {
        let mut global = Frame::new();
        global.locals.push(("document".to_string(), Value::Document { title: Rc::new(RefCell::new(String::new())) }, BindingKind::Var));
        Self { frames: alloc::vec![global], output: Vec::new(), console, depth: 0, steps: 0 }
    }
    #[must_use] pub fn take_output(&mut self) -> Vec<String> { core::mem::take(&mut self.output) }
    pub fn run(&mut self, program: &Program) -> Result<(), Trouble> {
        match self.block(program)? { Flow::Normal=>Ok(()), Flow::Return(_)=>Err(Trouble::at(0,"return outside function")), Flow::Break=>Err(Trouble::at(0,"break outside loop")), Flow::Continue=>Err(Trouble::at(0,"continue outside loop")) }
    }
    fn block(&mut self, program: &Program) -> Result<Flow, Trouble> {
        for statement in program {
            self.steps += 1;
            if self.steps > MOST_STEPS { return Err(Trouble::at(line_of(statement),"this program has run for too long; is a loop going nowhere?")); }
            let flow = self.statement(statement)?;
            match flow { Flow::Normal=>{}, other=>return Ok(other), }
        }
        Ok(Flow::Normal)
    }
    fn statement(&mut self, statement: &Statement) -> Result<Flow, Trouble> {
        match statement {
            Statement::Expression { expression, .. }=>{ self.eval(expression)?; Ok(Flow::Normal) }
            Statement::Variable { kind, name, value, line }=>{
                let value = match value { Some(e)=>self.eval(e)?, None=>Value::Undefined };
                self.declare(*kind, name.clone(), value, *line)?; Ok(Flow::Normal)
            }
            Statement::If { condition, then, otherwise, .. }=>{
                if self.eval(condition)?.is_truthy() { return self.statement(then); }
                if let Some(o)=otherwise { return self.statement(o); }
                Ok(Flow::Normal)
            }
            Statement::While { condition, body, line }=>{
                loop {
                    self.steps+=1;
                    if self.steps>MOST_STEPS { return Err(Trouble::at(*line,"this program has run for too long")); }
                    if !self.eval(condition)?.is_truthy() { break; }
                    match self.statement(body)? { Flow::Break=>break, Flow::Continue=>continue, Flow::Return(v)=>return Ok(Flow::Return(v)), Flow::Normal=>{} }
                }
                Ok(Flow::Normal)
            }
            Statement::For { init, condition, update, body, line }=>{
                if let Some(i)=init { self.for_init(i)?; }
                loop {
                    self.steps+=1;
                    if self.steps>MOST_STEPS { return Err(Trouble::at(*line,"this program has run for too long")); }
                    let keep = match condition { Some(c)=>self.eval(c)?.is_truthy(), None=>true };
                    if !keep { break; }
                    match self.statement(body)? { Flow::Break=>break, Flow::Continue=>continue, Flow::Return(v)=>return Ok(Flow::Return(v)), Flow::Normal=>{} }
                    if let Some(u)=update { self.eval(u)?; }
                }
                Ok(Flow::Normal)
            }
            Statement::ForOf { name, iterable, body, line }=>{
                let iterable = self.eval(iterable)?;
                match iterable {
                    Value::Array(cells)=>{ let cells=cells.borrow();
                        for item in cells.iter() {
                            self.declare_or_assign(name.clone(), item.clone(), *line)?;
                            match self.statement(body)? { Flow::Break=>break, Flow::Continue=>continue, Flow::Return(v)=>return Ok(Flow::Return(v)), Flow::Normal=>{} }
                        }
                    }
                    Value::Str(text)=>{ for ch in text.chars() {
                        self.declare_or_assign(name.clone(), Value::string(ch.to_string()), *line)?;
                        match self.statement(body)? { Flow::Break=>break, Flow::Continue=>continue, Flow::Return(v)=>return Ok(Flow::Return(v)), Flow::Normal=>{} }
                    }}
                    other=>return Err(Trouble::at(*line, alloc::format!("cannot iterate over {}", other.kind()))),
                }
                Ok(Flow::Normal)
            }
            Statement::Function { name, parameters, body, line }=>{
                let value = Value::Function { name: Some(name.clone()), parameters: parameters.clone(), body: body.clone(), line: *line };
                self.declare(VarKind::Var, name.clone(), value, *line)?; Ok(Flow::Normal)
            }
            Statement::Return { value, .. }=>{
                let value = match value { Some(e)=>self.eval(e)?, None=>Value::Undefined };
                Ok(Flow::Return(value))
            }
            Statement::Break {..}=>Ok(Flow::Break), Statement::Continue {..}=>Ok(Flow::Continue),
            Statement::Empty {..}=>Ok(Flow::Normal),
            Statement::Block(program)=>{ self.frames.push(Frame::new()); let flow=self.block(program); self.frames.pop(); flow }
        }
    }
    fn declare(&mut self, kind: VarKind, name: String, value: Value, line: usize) -> Result<(), Trouble> {
        let binding = match kind { VarKind::Var=>BindingKind::Var, VarKind::Let=>BindingKind::Let, VarKind::Const=>BindingKind::Const };
        let frame = self.frames.last_mut().expect("there is always a frame");
        if let Some((_, existing_value, existing_kind)) = frame.locals.iter_mut().find(|(en,_,_)| en==&name) {
            match (*existing_kind, binding) { (BindingKind::Var, BindingKind::Var)=>{ *existing_value = value; } _=>{ return Err(Trouble::at(line, alloc::format!("{name} is already declared"))); } }
        } else { frame.locals.push((name, value, binding)); }
        Ok(())
    }
    fn assign_name(&mut self, name: &str, value: Value, line: usize) -> Result<(), Trouble> {
        let mut found: Option<(usize,usize)> = None;
        for (fi, frame) in self.frames.iter().enumerate().rev() {
            if let Some(pos) = frame.locals.iter().position(|(en,_,_)| en==name) { found=Some((fi,pos)); break; }
        }
        match found {
            Some((fi,pos))=>{
                let (_,_,kind)=&self.frames[fi].locals[pos];
                if *kind==BindingKind::Const { return Err(Trouble::at(line, alloc::format!("assignment to constant variable '{name}'"))); }
                self.frames[fi].locals[pos].1 = value; Ok(())
            }
            None=>{ let frame=self.frames.first_mut().expect("there is always a frame"); frame.locals.push((name.to_string(), value, BindingKind::Var)); Ok(()) }
        }
    }
    fn assign_target(&mut self, target: &AssignmentTarget, value: Value, line: usize) -> Result<(), Trouble> {
        match target {
            AssignmentTarget::Name(name)=>self.assign_name(name, value, line),
            AssignmentTarget::Member { base, property, line: mline }=>{
                let base = self.eval(base)?;
                match base {
                    Value::Object(entries)=>{
                        let mut e=entries.borrow_mut();
                        match e.iter_mut().find(|(ex,_)| ex==property) { Some((_, ex)) => *ex = value, None => e.push((property.clone(), value)) }
                        Ok(())
                    }
                    Value::Document { title } if property=="title"=>{
                        let Value::Str(text)=value else { return Err(Trouble::at(*mline,"document.title must be a string")); };
                        *title.borrow_mut() = text.as_ref().clone(); Ok(())
                    }
                    other=>Err(Trouble::at(*mline, alloc::format!("cannot assign to property '{}' of {}", property, other.kind()))),
                }
            }
        }
    }
    fn declare_or_assign(&mut self, name: String, value: Value, _line: usize) -> Result<(), Trouble> {
        let frame=self.frames.last_mut().expect("there is always a frame");
        if let Some((_,existing,_))=frame.locals.iter_mut().find(|(en,_,_)| en==&name) { *existing = value; }
        else { frame.locals.push((name, value, BindingKind::Let)); }
        Ok(())
    }
    fn for_init(&mut self, init: &crate::parser::ForInit) -> Result<(), Trouble> {
        match init {
            crate::parser::ForInit::Variable(kind, name, value)=>{
                let value = match value { Some(e)=>self.eval(e)?, None=>Value::Undefined };
                self.declare(*kind, name.clone(), value, 0)
            }
            crate::parser::ForInit::Expression(e)=>{ self.eval(e)?; Ok(()) }
        }
    }
    fn lookup(&self, name: &str, line: usize) -> Result<Value, Trouble> {
        for frame in self.frames.iter().rev() {
            if let Some((_,value,_))=frame.locals.iter().find(|(en,_,_)| en==name) { return Ok(value.clone()); }
        }
        Err(Trouble::at(line, alloc::format!("'{name}' is not defined")))
    }
    fn eval(&mut self, expression: &Expression) -> Result<Value, Trouble> {
        match expression {
            Expression::Number(v)=>Ok(Value::Number(*v)), Expression::Str(t)=>Ok(Value::string(t.clone())),
            Expression::Bool(f)=>Ok(Value::Bool(*f)), Expression::Null=>Ok(Value::Null), Expression::Undefined=>Ok(Value::Undefined),
            Expression::Name(name, line)=>self.lookup(name, *line),
            Expression::Unary { operator, of, line }=>{
                let of = self.eval(of)?;
                match operator {
                    Unary::Negate=>match &of { Value::Number(n)=>Ok(Value::Number(-n)), _=>Err(Trouble::at(*line, alloc::format!("bad operand type for unary -: {}", of.kind()))) },
                    Unary::Not=>Ok(Value::Bool(!of.is_truthy())),
                }
            }
            Expression::Binary { operator, left, right, line }=>{
                let left = self.eval(left)?;
                match operator {
                    Binary::LogicalOr=>{ if left.is_truthy() { return Ok(left); } self.eval(right) }
                    Binary::LogicalAnd=>{ if !left.is_truthy() { return Ok(left); } self.eval(right) }
                    _=>{ let right = self.eval(right)?; self.binary(*operator, left, right, *line) }
                }
            }
            Expression::Assignment { target, value, line }=>{
                let value = self.eval(value)?;
                self.assign_target(target, value.clone(), *line)?; Ok(value)
            }
            Expression::Call { base, arguments, line }=>{
                if let Expression::Member { base, property, .. } = base.as_ref() {
                    if let Expression::Name(name, _) = base.as_ref() {
                        let args: Result<Vec<Value>, Trouble> = arguments.iter().map(|a| self.eval(a)).collect();
                        let args = args?;
                        let text = args.iter().map(Value::show).collect::<Vec<String>>().join(" ");
                        if name=="console" && property=="log" { (self.console)(&text); self.output.push(text.clone()); return Ok(Value::Undefined); }
                        if name=="console" && property=="alert" { (self.console)(&alloc::format!("Alert: {text}")); self.output.push(alloc::format!("Alert: {text}")); return Ok(Value::Undefined); }
                        if name=="document" && property=="write" { (self.console)(&text); self.output.push(text.clone()); return Ok(Value::Undefined); }
                    }
                }
                if let Expression::Name(name, _) = base.as_ref() {
                    if name=="alert" {
                        let args: Result<Vec<Value>, Trouble> = arguments.iter().map(|a| self.eval(a)).collect();
                        let args = args?;
                        let text = args.iter().map(Value::show).collect::<Vec<String>>().join(" ");
                        (self.console)(&alloc::format!("Alert: {text}")); self.output.push(alloc::format!("Alert: {text}"));
                        return Ok(Value::Undefined);
                    }
                }
                let base = self.eval(base)?;
                let args: Result<Vec<Value>, Trouble> = arguments.iter().map(|a| self.eval(a)).collect();
                let args = args?;
                match base {
                    Value::Function { parameters, body, line: fl, .. }=>self.call(&parameters, &body, fl, args.as_slice(), *line),
                    other=>Err(Trouble::at(*line, alloc::format!("{} object is not callable", other.kind()))),
                }
            }
            Expression::Member { base, property, line }=>{
                let base = self.eval(base)?;
                match base {
                    Value::Object(entries)=>{
                        let e=entries.borrow();
                        match e.iter().find(|(ex,_)| ex==property) { Some((_,v))=>Ok(v.clone()), None=>Err(Trouble::at(*line, alloc::format!("property '{property}' not found"))) }
                    }
                    Value::Document { title } if property=="title"=>Ok(Value::string(title.borrow().clone())),
                    other=>Err(Trouble::at(*line, alloc::format!("{} has no property '{}'", other.kind(), property))),
                }
            }
            Expression::Index { base, index, line }=>{
                let base = self.eval(base)?; let index = self.eval(index)?;
                match base {
                    Value::Array(cells)=>{
                        let at = index_as_int(&index, *line)?;
                        let len = cells.borrow().len() as i64; let at = normalize_index(at, len);
                        if at<0 || at>=len { return Err(Trouble::at(*line,"array index out of range")); }
                        Ok(cells.borrow()[at as usize].clone())
                    }
                    Value::Object(entries)=>{
                        let Value::Str(key)=index else { return Err(Trouble::at(*line,"object keys must be strings")); };
                        let e=entries.borrow();
                        match e.iter().find(|(ex,_)| ex==key.as_ref()) { Some((_,v))=>Ok(v.clone()), None=>Err(Trouble::at(*line, alloc::format!("key '{}' not found", key))) }
                    }
                    other=>Err(Trouble::at(*line, alloc::format!("{} object is not subscriptable", other.kind()))),
                }
            }
            Expression::Array { elements, line: _ }=>{
                let mut cells=Vec::new(); for el in elements { cells.push(self.eval(el)?); }
                Ok(Value::Array(Rc::new(RefCell::new(cells))))
            }
            Expression::Object { entries, line: _ }=>{
                let mut map=Vec::new(); for (k,v) in entries { let v=self.eval(v)?; map.push((k.clone(), v)); }
                Ok(Value::Object(Rc::new(RefCell::new(map))))
            }
            Expression::Function { name, parameters, body, line }=>Ok(Value::Function { name: name.clone(), parameters: parameters.clone(), body: body.clone(), line: *line }),
        }
    }
    fn binary(&mut self, op: Binary, l: Value, r: Value, line: usize) -> Result<Value, Trouble> {
        match op {
            Binary::Add=>add(&l,&r,line), Binary::Subtract=>sub_number(&l,&r,line).map(Value::Number),
            Binary::Multiply=>mul_number(&l,&r,line).map(Value::Number), Binary::Divide=>div_number(&l,&r,line).map(Value::Number),
            Binary::Remainder=>rem_number(&l,&r,line).map(Value::Number), Binary::Equal=>Ok(Value::Bool(l.eq_values(&r))),
            Binary::NotEqual=>Ok(Value::Bool(!l.eq_values(&r))),
            Binary::Less=>compare(&l,&r,core::cmp::Ordering::Less,line),
            Binary::LessOrEqual=>match compare(&l,&r,core::cmp::Ordering::Greater,line)?{ Value::Bool(f)=>Ok(Value::Bool(!f)), o=>Ok(o) },
            Binary::Greater=>compare(&l,&r,core::cmp::Ordering::Greater,line),
            Binary::GreaterOrEqual=>match compare(&l,&r,core::cmp::Ordering::Less,line)?{ Value::Bool(f)=>Ok(Value::Bool(!f)), o=>Ok(o) },
            Binary::LogicalOr|Binary::LogicalAnd=>unreachable!(),
        }
    }
    fn call(&mut self, params: &[String], body: &Program, fl: usize, args: &[Value], line: usize) -> Result<Value, Trouble> {
        if args.len()!=params.len() { return Err(Trouble::at(line, alloc::format!("function takes {} arguments but {} were given", params.len(), args.len()))); }
        if self.depth>=DEEPEST { return Err(Trouble::at(fl,"maximum recursion depth exceeded")); }
        self.depth+=1;
        let mut frame=Frame::new();
        for (p,a) in params.iter().zip(args) { frame.locals.push((p.clone(), a.clone(), BindingKind::Var)); }
        self.frames.push(frame);
        let result = match self.block(body)? { Flow::Return(v)=>v, Flow::Normal=>Value::Undefined, Flow::Break|Flow::Continue=>{ self.frames.pop(); self.depth-=1; return Err(Trouble::at(line,"break or continue outside loop")); } };
        self.frames.pop(); self.depth-=1; Ok(result)
    }
}
fn add(l:&Value, r:&Value, line:usize)->Result<Value, Trouble> {
    match (l,r) {
        (Value::Number(a),Value::Number(b))=>{ let r=*a+*b; if r.is_finite(){ Ok(Value::Number(r)) } else { Err(Trouble::at(line,"number overflow")) } }
        (Value::Str(a),Value::Str(b))=>Ok(Value::string(alloc::format!("{a}{b}"))),
        (Value::Array(a),Value::Array(b))=>{ let mut c=a.borrow().clone(); c.extend_from_slice(&b.borrow()); Ok(Value::Array(Rc::new(RefCell::new(c)))) }
        (a,b)=>Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for +: '{}' and '{}'", a.kind(), b.kind()))),
    }
}
fn sub_number(l:&Value, r:&Value, line:usize)->Result<f64,Trouble>{
    match (l,r){(Value::Number(a),Value::Number(b))=>{ let r=*a-*b; r.is_finite().then_some(r).ok_or_else(||Trouble::at(line,"number overflow"))}_=>Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for -: '{}' and '{}'", l.kind(), r.kind())))}
}
fn mul_number(l:&Value, r:&Value, line:usize)->Result<f64,Trouble>{
    match (l,r){(Value::Number(a),Value::Number(b))=>{ let r=*a*(*b); r.is_finite().then_some(r).ok_or_else(||Trouble::at(line,"number overflow"))}_=>Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for *: '{}' and '{}'", l.kind(), r.kind())))}
}
fn div_number(l:&Value, r:&Value, line:usize)->Result<f64,Trouble>{
    match (l,r){(Value::Number(a),Value::Number(b))=>{ if *b==0.0 { return Err(Trouble::at(line,"division by zero")); } Ok(*a/(*b)) } _=>Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for /: '{}' and '{}'", l.kind(), r.kind())))}
}
fn rem_number(l:&Value, r:&Value, line:usize)->Result<f64,Trouble>{
    match (l,r){(Value::Number(a),Value::Number(b))=>{ if *b==0.0 { return Err(Trouble::at(line,"division by zero")); } Ok(*a%(*b)) } _=>Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for %: '{}' and '{}'", l.kind(), r.kind())))}
}
fn compare(l:&Value, r:&Value, wanted: core::cmp::Ordering, line:usize)->Result<Value,Trouble>{
    let order = match (l,r) {
        (Value::Number(a),Value::Number(b))=>a.partial_cmp(b).ok_or_else(||Trouble::at(line,"cannot compare NaN"))?,
        (Value::Str(a),Value::Str(b))=>a.as_ref().cmp(b.as_ref()),
        (Value::Bool(a),Value::Bool(b))=>a.cmp(b),
        _=>{ return Err(Trouble::at(line, alloc::format!("unsupported operand type(s) for comparison: '{}' and '{}'", l.kind(), r.kind()))); }
    };
    Ok(Value::Bool(order==wanted))
}
fn index_as_int(index:&Value, line:usize)->Result<i64,Trouble>{ let Value::Number(at)=index else { return Err(Trouble::at(line,"array indices must be numbers")); }; Ok(*at as i64) }
fn normalize_index(at:i64, len:i64)->i64 { if at<0 { at+len } else { at } }
fn line_of(s:&Statement)->usize {
    match s { Statement::Expression { line,.. }|Statement::Variable { line,.. }|Statement::If { line,.. }|Statement::While { line,.. }|Statement::For { line,.. }|Statement::ForOf { line,.. }|Statement::Function { line,.. }|Statement::Return { line,.. }|Statement::Break { line,.. }|Statement::Continue { line,.. }|Statement::Empty { line,.. }=>*line, Statement::Block(_)=>0 }
}
