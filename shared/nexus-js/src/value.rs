//! What a JavaScript expression evaluates to.

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;

use crate::parser::Program;

/// A value the interpreter can hold.
///
/// Numbers are doubles, like JavaScript. Everything else is exact: strings,
/// booleans and `null`.
#[derive(Debug, Clone)]
pub enum Value {
    Number(f64),
    Str(Rc<String>),
    Bool(bool),
    Null,
    /// A named collection of properties: `console`, `document`, ...
    Object(BTreeMap<String, Value>),
    /// A built-in function, called with its argument values.
    Builtin(fn(&[Value]) -> Result<Value, String>),
    /// A function written in this script.
    Function {
        parameters: Vec<String>,
        body: Program,
        line: usize,
    },
}

impl Value {
    /// Whether this counts as true in a condition.
    ///
    /// JavaScript's rule: `undefined`, `null`, `false`, `0`, `NaN` and the
    /// empty string are false; everything else is true.
    pub fn is_truthy(&self) -> bool {
        match self {
            Value::Number(n) => !n.is_nan() && *n != 0.0,
            Value::Bool(b) => *b,
            Value::Str(text) => !text.is_empty(),
            Value::Null => false,
            Value::Object(_) | Value::Builtin(_) | Value::Function { .. } => true,
        }
    }

    /// How this shows in `console.log`.
    pub fn show(&self) -> String {
        match self {
            Value::Number(n) => n.to_string(),
            Value::Str(text) => text.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Null => "null".to_string(),
            Value::Object(_) => "[object Object]".to_string(),
            Value::Builtin(_) => "[function]".to_string(),
            Value::Function { .. } => "[function]".to_string(),
        }
    }

    /// Whether two values are equal. Types are not converted: `"5"` is not `5`.
    pub fn eq(&self, other: &Value) -> bool {
        match (self, other) {
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::Str(a), Value::Str(b)) => a == b,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Null, Value::Null) => true,
            _ => false,
        }
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&Rc<String>> {
        match self {
            Value::Str(text) => Some(text),
            _ => None,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.eq(other)
    }
}

impl Eq for Value {}

/// Add two values: numbers add, texts join, anything else refuses.
pub fn add(left: &Value, right: &Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a + b)),
        (Value::Str(a), Value::Str(b)) => {
            let mut joined = a.to_string();
            joined.push_str(b);
            Ok(Value::Str(Rc::new(joined)))
        }
        _ => Err("cannot add those".to_string()),
    }
}

pub fn subtract(left: &Value, right: &Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a - b)),
        _ => Err("cannot subtract those".to_string()),
    }
}

pub fn multiply(left: &Value, right: &Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a * b)),
        _ => Err("cannot multiply those".to_string()),
    }
}

pub fn divide(left: &Value, right: &Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Number(_), Value::Number(0.0)) => Err("division by zero".to_string()),
        (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a / b)),
        _ => Err("cannot divide those".to_string()),
    }
}

pub fn remainder(left: &Value, right: &Value) -> Result<Value, String> {
    match (left, right) {
        (Value::Number(_), Value::Number(0.0)) => Err("remainder by zero".to_string()),
        (Value::Number(a), Value::Number(b)) => Ok(Value::Number(a % b)),
        _ => Err("cannot take the remainder of those".to_string()),
    }
}

pub fn compare(left: &Value, right: &Value) -> Result<core::cmp::Ordering, String> {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a
            .partial_cmp(b)
            .ok_or_else(|| "cannot compare those".to_string()),
        (Value::Str(a), Value::Str(b)) => Ok(a.cmp(b)),
        (Value::Bool(a), Value::Bool(b)) => Ok(a.cmp(b)),
        _ => Err("cannot compare those".to_string()),
    }
}

/// Join what every argument shows, with spaces — what `console.log` prints.
pub fn console_log(args: &[Value]) -> Result<Value, String> {
    let joined: String = args.iter().map(Value::show).collect::<Vec<_>>().join(" ");
    Ok(Value::Str(Rc::new(joined)))
}

/// `console.alert` is the same text, flagged so a page can show it as an alert.
pub fn console_alert(args: &[Value]) -> Result<Value, String> {
    console_log(args)
}

/// `document.write` appends text to the page.
pub fn document_write(args: &[Value]) -> Result<Value, String> {
    console_log(args)
}
