//! What a JavaScript expression evaluates to.
use alloc::rc::Rc;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::cell::RefCell;
use crate::parser::Program;
#[derive(Debug, Clone)]
pub enum Value {
    Number(f64), Str(Rc<String>), Bool(bool), Null, Undefined,
    Array(Rc<RefCell<Vec<Value>>>), Object(Rc<RefCell<Vec<(String, Value)>>>),
    Document { title: Rc<RefCell<String>> },
    Function { name: Option<String>, parameters: Vec<String>, body: Program, line: usize },
}
impl Value {
    #[must_use] pub fn string(text: impl Into<String>) -> Self { Self::Str(Rc::new(text.into())) }
    #[must_use] pub const fn kind(&self) -> &'static str {
        match self { Self::Number(_)=>"a number", Self::Str(_)=>"a string", Self::Bool(_)=>"a boolean", Self::Null=>"null", Self::Undefined=>"undefined", Self::Array(_)=>"an array", Self::Object(_)=>"an object", Self::Document {..}=>"a document", Self::Function {..}=>"a function" }
    }
    #[must_use] pub fn is_truthy(&self) -> bool {
        match self { Self::Number(n)=>!n.is_nan()&&*n!=0.0, Self::Str(t)=>!t.is_empty(), Self::Bool(f)=>*f, Self::Null=>false, Self::Undefined=>false, Self::Array(_)|Self::Object(_)|Self::Document {..}|Self::Function {..}=>true }
    }
    #[must_use] pub fn show(&self) -> String {
        match self {
            Self::Number(v)=>v.to_string(), Self::Str(t)=>t.as_ref().clone(),
            Self::Bool(true)=>"true".to_string(), Self::Bool(false)=>"false".to_string(),
            Self::Null=>"null".to_string(), Self::Undefined=>"undefined".to_string(),
            Self::Array(c)=>{let c=c.borrow();let p:Vec<String>=c.iter().map(Value::show).collect();alloc::format!("[{}]",p.join(", "))}
            Self::Object(e)=>{let e=e.borrow();let p:Vec<String>=e.iter().map(|(k,v)|alloc::format!("{k}: {}",v.show())).collect();alloc::format!("{{{}}}",p.join(", "))}
            Self::Document { title }=>alloc::format!("Document {{ title: {} }}",title.borrow()),
            Self::Function { name, .. }=>match name{Some(n)=>alloc::format!("<function {n}>"),None=>"<function>".to_string()},
        }
    }
    #[must_use] pub fn eq_values(&self, other: &Value) -> bool {
        match (self, other) {
            (Self::Number(a),Self::Number(b))=>(a-b).abs()<f64::EPSILON,
            (Self::Str(a),Self::Str(b))=>a==b,(Self::Bool(a),Self::Bool(b))=>a==b,
            (Self::Null,Self::Null)=>true,(Self::Undefined,Self::Undefined)=>true,
            (Self::Array(a),Self::Array(b))=>{let a=a.borrow();let b=b.borrow();a.len()==b.len()&&a.iter().zip(b.iter()).all(|(l,r)|l.eq_values(r))}
            (Self::Object(a),Self::Object(b))=>{let a=a.borrow();let b=b.borrow();a.len()==b.len()&&a.iter().all(|(k,v)|b.iter().find(|(ok,_)|ok==k).map_or(false,|(_,ov)|v.eq_values(ov)))}
            _=>false,
        }
    }
}
impl PartialEq for Value { fn eq(&self, o: &Self) -> bool { self.eq_values(o) } }
