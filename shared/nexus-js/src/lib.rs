//! **Nexus JS**: a small, real subset of JavaScript for NexusOS.
//!
//! A tree-walking interpreter: characters to tokens, tokens to a tree, and the
//! tree evaluated directly. No bytecode, no optimiser, no garbage collector --
//! values are reference counted and a reference cycle leaks, which is written
//! down here rather than left to be discovered.
//!
//! # What it has
//!
//! `let`/`const`/`var` variables, numbers, strings, booleans and `null`,
//! `if`/`else`, `while`, `for`, functions with `return`, the arithmetic and
//! comparison operators, `console.log` and `alert`, and a small `document`
//! (`document.title`, `document.write`) for pages. Errors carry the line they
//! happen on.
//!
//! # What it deliberately does not have
//!
//! No classes, no modules, no closures, no regex, no dates, no prototypes.
//! Each is a real feature and named here rather than half-built.
//!
//! ```text
//! let total = 0
//! for (let i = 0; i < 10; i = i + 1) {
//!   total = total + i
//! }
//! console.log(total)
//! ```

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod interpreter;
pub mod lexer;
pub mod parser;
pub mod value;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub use interpreter::Interpreter;
pub use value::Value;

/// Anything that went wrong, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub line: usize,
    pub what: String,
}

impl Trouble {
    #[must_use]
    pub fn at(line: usize, what: impl Into<String>) -> Self {
        Self { line, what: what.into() }
    }
}

impl core::fmt::Display for Trouble {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

/// Run a program, collecting everything it prints.
pub fn run(
    source: &str,
    console: &dyn Fn(&str),
) -> Result<Vec<String>, Trouble> {
    let tokens = lexer::lex(source)?;
    let program = parser::parse(&tokens)?;
    let mut interpreter = interpreter::Interpreter::new(console);
    interpreter.run(&program)?;
    Ok(interpreter.take_output())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString as _;
    use alloc::vec;
    use crate::lexer::{lex, Token};

    fn run_src(source: &str) -> Result<Vec<String>, Trouble> {
        run(source, &|_| {})
    }

    #[test]
    fn lexes_number_and_string() {
        let tokens = lex("42 \"ab\"").unwrap();
        assert_eq!(tokens[0].token, Token::Number(42.0));
        assert_eq!(tokens[1].token, Token::Str("ab".into()));
        assert!(matches!(tokens.last().unwrap().token, Token::End));
    }

    #[test]
    fn skips_comments() {
        let tokens = lex("// c\nlet x = 1; /* b */").unwrap();
        let names: Vec<String> = tokens
            .iter()
            .filter_map(|t| match &t.token { Token::Name(n) => Some(n.clone()), _ => None })
            .collect();
        assert_eq!(names, vec!["x".to_string()]);
        assert!(tokens.iter().any(|t| matches!(t.token, Token::Let)));
    }

    #[test]
    fn parses_function_declaration() {
        let tokens = lex("function f() { }").unwrap();
        let program = parser::parse(&tokens).unwrap();
        assert_eq!(program.len(), 1);
        assert!(matches!(&program[0], crate::parser::Statement::Function { name, .. } if name == "f"));
    }

    #[test]
    fn arithmetic() {
        assert_eq!(run_src("console.log(1 + 2 * 3);").unwrap(), vec!["7".to_string()]);
        assert_eq!(run_src("console.log((1 + 2) * 3);").unwrap(), vec!["9".to_string()]);
        assert_eq!(run_src("console.log(10 - 4);").unwrap(), vec!["6".to_string()]);
        assert_eq!(run_src("console.log(6 / 2);").unwrap(), vec!["3".to_string()]);
        assert_eq!(run_src("console.log(7 % 3);").unwrap(), vec!["1".to_string()]);
    }

    #[test]
    fn unary_operators() {
        assert_eq!(run_src("console.log(-5);").unwrap(), vec!["-5".to_string()]);
        assert_eq!(run_src("console.log(!true);").unwrap(), vec!["false".to_string()]);
        assert_eq!(run_src("console.log(!0);").unwrap(), vec!["true".to_string()]);
    }

    #[test]
    fn variables() {
        assert_eq!(run_src("let x = 5; console.log(x);").unwrap(), vec!["5".to_string()]);
        assert_eq!(run_src("var y = 2; y = y * 3; console.log(y);").unwrap(), vec!["6".to_string()]);
    }

    #[test]
    fn const_cannot_reassign() {
        match run_src("const c = 1; c = 2;") {
            Err(t) => assert!(t.what.contains("constant")),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn reading_undefined_errors() {
        match run_src("console.log(nope);") {
            Err(t) => assert!(t.what.contains("nope")),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn errors_carry_line_numbers() {
        match run_src("let x = 1;\nconsole.log(nope);") {
            Err(t) => assert_eq!(t.line, 2),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn division_by_zero_errors() {
        match run_src("console.log(1 / 0);") {
            Err(t) => assert!(t.what.contains("division by zero")),
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn if_else() {
        assert_eq!(run_src("let a; if (1 < 2) { a = 1; } else { a = 2; } console.log(a);").unwrap(), vec!["1".to_string()]);
        assert_eq!(run_src("let a; if (2 < 1) { a = 1; } else { a = 2; } console.log(a);").unwrap(), vec!["2".to_string()]);
    }

    #[test]
    fn while_loop() {
        assert_eq!(run_src("let i = 0; let s = 0; while (i < 3) { s = s + 1; i = i + 1; } console.log(s);").unwrap(), vec!["3".to_string()]);
    }

    #[test]
    fn for_loop() {
        assert_eq!(run_src("let s = 0; for (let i = 0; i < 4; i = i + 1) { s = s + i; } console.log(s);").unwrap(), vec!["6".to_string()]);
    }

    #[test]
    fn for_of_array() {
        assert_eq!(run_src("let s = 0; for (let v of [10, 20, 30]) { s = s + v; } console.log(s);").unwrap(), vec!["60".to_string()]);
    }

    #[test]
    fn for_of_string() {
        assert_eq!(run_src("let s = \"\"; for (let ch of \"ab\") { s = s + ch; } console.log(s);").unwrap(), vec!["ab".to_string()]);
    }

    #[test]
    fn function_call_and_return() {
        assert_eq!(run_src("function add(a, b) { return a + b; } console.log(add(2, 3));").unwrap(), vec!["5".to_string()]);
    }

    #[test]
    fn arrow_function() {
        assert_eq!(run_src("let add = (a, b) => a + b; console.log(add(4, 5));").unwrap(), vec!["9".to_string()]);
    }

    #[test]
    fn console_log_output() {
        assert_eq!(run_src("console.log(1); console.log(2, 3);").unwrap(), vec!["1".to_string(), "2 3".to_string()]);
    }

    #[test]
    fn alert_and_document() {
        assert_eq!(run_src("alert(7); document.title = \"t\"; console.log(document.title);").unwrap(), vec!["Alert: 7".to_string(), "t".to_string()]);
    }

    #[test]
    fn arrays_and_objects() {
        assert_eq!(run_src("let arr = [1, 2]; console.log(arr[0] + arr[1]);").unwrap(), vec!["3".to_string()]);
        assert_eq!(run_src("let obj = { a: 1, b: 2 }; console.log(obj.a + obj.b);").unwrap(), vec!["3".to_string()]);
    }

    #[test]
    fn comparisons_and_equality() {
        assert_eq!(run_src("console.log(2 == 2); console.log(2 == 3);").unwrap(), vec!["true".to_string(), "false".to_string()]);
        assert_eq!(run_src("console.log(1 < 5); console.log(\"a\" < \"b\");").unwrap(), vec!["true".to_string(), "true".to_string()]);
    }

    #[test]
    fn logical_operators() {
        assert_eq!(run_src("console.log(0 || 5); console.log(2 && 3);").unwrap(), vec!["5".to_string(), "3".to_string()]);
    }

    #[test]
    fn truthiness() {
        assert_eq!(run_src("if (0) { console.log(\"zero-true\"); } else { console.log(\"zero-false\"); } if (\"\") { console.log(\"str-true\"); } else { console.log(\"str-false\"); }").unwrap(), vec!["zero-false".to_string(), "str-false".to_string()]);
    }

}
