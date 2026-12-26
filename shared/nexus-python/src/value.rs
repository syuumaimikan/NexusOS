//! What a Python expression evaluates to.

use alloc::rc::Rc;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::parser::Program;

/// A value.
///
/// Strings, lists and dictionaries are reference counted, because copying one
/// on every assignment would make `b = a` cost as much as building `a` did.
/// Lists and dictionaries live inside `RefCell`, because `a[0] = 1` changes
/// what every name pointing at that list sees -- and that is the point of
/// them. Nothing here can form a reference cycle on its own... except a list
/// that contains itself, which leaks, because this interpreter has no
/// garbage collector. That is written down rather than left to be discovered.
#[derive(Debug, Clone)]
pub enum Value {
    Int(i64),
    Str(Rc<String>),
    Bool(bool),
    None,
    List(Rc<RefCell<Vec<Value>>>),
    Dict(Rc<RefCell<Vec<(String, Value)>>>),
    Function {
        name: String,
        parameters: Vec<String>,
        body: Program,
        line: usize,
    },
}

impl Value {
    /// A string value from anything that is one.
    #[must_use]
    pub fn string(text: impl Into<String>) -> Self {
        Self::Str(Rc::new(text.into()))
    }

    /// What this is called when an error message has to name it.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Int(_) => "a number",
            Self::Str(_) => "a string",
            Self::Bool(_) => "a boolean",
            Self::None => "nothing",
            Self::List(_) => "a list",
            Self::Dict(_) => "a dictionary",
            Self::Function { .. } => "a function",
        }
    }

    /// Whether a condition made of this is taken.
    ///
    /// `None`, zero, the empty string, the empty list and the empty dictionary
    /// are false; everything else is true. That is Python's rule.
    #[must_use]
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Int(number) => *number != 0,
            Self::Str(text) => !text.is_empty(),
            Self::Bool(flag) => *flag,
            Self::None => false,
            Self::List(cells) => !cells.borrow().is_empty(),
            Self::Dict(entries) => !entries.borrow().is_empty(),
            Self::Function { .. } => true,
        }
    }

    /// How it is written when printed.
    ///
    /// Strings show without quotes: `print("hello")` puts `hello` on the
    /// screen, which is what somebody means by it.
    #[must_use]
    pub fn show(&self) -> String {
        match self {
            Self::Int(value) => value.to_string(),
            Self::Str(text) => text.as_ref().clone(),
            Self::Bool(true) => "true".to_string(),
            Self::Bool(false) => "false".to_string(),
            Self::None => "None".to_string(),
            Self::List(cells) => {
                let cells = cells.borrow();
                let pieces: Vec<String> = cells.iter().map(Value::show).collect();
                alloc::format!("[{}]", pieces.join(", "))
            }
            Self::Dict(entries) => {
                let entries = entries.borrow();
                let pieces: Vec<String> = entries
                    .iter()
                    .map(|(key, value)| alloc::format!("{key}: {}", value.show()))
                    .collect();
                alloc::format!("{{{}}}", pieces.join(", "))
            }
            Self::Function { name, .. } => alloc::format!("<function {name}>"),
        }
    }

    /// Whether two values are equal, Python-style: numbers compare with
    /// numbers, strings with strings, and different kinds never match.
    #[must_use]
    pub fn eq_values(&self, other: &Value) -> bool {
        match (self, other) {
            (Self::Int(left), Self::Int(right)) => left == right,
            (Self::Str(left), Self::Str(right)) => left == right,
            (Self::Bool(left), Self::Bool(right)) => left == right,
            (Self::None, Self::None) => true,
            (Self::List(left), Self::List(right)) => {
                let left = left.borrow();
                let right = right.borrow();
                left.len() == right.len()
                    && left
                        .iter()
                        .zip(right.iter())
                        .all(|(l, r)| l.eq_values(r))
            }
            (Self::Dict(left), Self::Dict(right)) => {
                let left = left.borrow();
                let right = right.borrow();
                if left.len() != right.len() {
                    return false;
                }
                left.iter().all(|(key, value)| {
                    right
                        .iter()
                        .find(|(other_key, _)| other_key == key)
                        .map_or(false, |(_, other_value)| value.eq_values(other_value))
                })
            }
            // A boolean and a number compare equal when they are the same
            // number, because `True` is `1` and `False` is `0`.
            (Self::Bool(left), Self::Int(right)) => (*left as i64) == *right,
            (Self::Int(left), Self::Bool(right)) => *left == (*right as i64),
            _ => false,
        }
    }
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        self.eq_values(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printing_a_string_has_no_quotes_round_it() {
        assert_eq!(Value::string("hello").show(), "hello");
    }

    #[test]
    fn empty_values_are_falsy() {
        assert!(!Value::Int(0).is_truthy());
        assert!(!Value::string("").is_truthy());
        assert!(!Value::None.is_truthy());
        assert!(!Value::List(Rc::new(RefCell::new(Vec::new()))).is_truthy());
        assert!(!Value::Dict(Rc::new(RefCell::new(Vec::new()))).is_truthy());
        assert!(Value::Int(1).is_truthy());
        assert!(Value::string(" ").is_truthy());
    }
}
