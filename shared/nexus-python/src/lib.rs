//! **Nexus Python**: a small, real subset of Python for NexusOS.
//!
//! A tree-walking interpreter: characters to tokens, tokens to a tree, and the
//! tree evaluated directly. No bytecode, no optimiser, no garbage collector --
//! values are reference counted and a reference cycle leaks, which is written
//! down here rather than left to be discovered.
//!
//! # What it has
//!
//! `print()`, assignment and variables, integers, strings, booleans and `None`,
//! lists and dictionaries with indexing, `if`/`elif`/`else`, `while`, `for`
//! over `range()` and lists, `def` functions with parameters and `return`, and
//! the arithmetic and comparison operators. Errors carry the line they happen
//! on. Indentation means what it means in Python.
//!
//! # What it deliberately does not have
//!
//! No floating point: this system has none, and a language whose numbers behave
//! differently depending on where it runs is a language nobody can reason about.
//! `/` is integer division; use `//` for floor division. No classes, no
//! modules, no closures, no function attributes, no slices. Each is a real
//! feature and named here rather than half-built.
//!
//! ```text
//! print("enter a number:")
//! total = 0
//! for i in range(1, 101) {
//!     total = total + i
//! }
//! print(total)
//! ```
//! That is pseudocode braces -- real Python uses indentation, and so does this.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod interpreter;
pub mod lexer;
pub mod parser;
pub mod value;

use alloc::string::String;
use alloc::vec::Vec;

pub use interpreter::Interpreter;
pub use value::Value;

/// Anything that went wrong, and where.
///
/// One type for all three stages. A person running a program does not care
/// whether the trouble was found by the lexer or the interpreter; they care
/// what is wrong and which line it is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub line: usize,
    pub what: String,
}

impl Trouble {
    /// One, at a line.
    #[must_use]
    pub fn at(line: usize, what: impl Into<String>) -> Self {
        Self {
            line,
            what: what.into(),
        }
    }
}

impl core::fmt::Display for Trouble {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "line {}: {}", self.line, self.what)
    }
}

/// Run a program, and return everything it printed.
///
/// The output is collected rather than written, so that the same function
/// serves a program on this machine and a test on the host -- and so that
/// nothing in the language itself has to know what a channel is.
///
/// # Errors
///
/// The first thing that went wrong, with its line.
pub fn run(source: &str) -> Result<Vec<String>, Trouble> {
    let tokens = lexer::lex(source)?;
    let program = parser::parse(&tokens)?;
    let mut interpreter = Interpreter::new();
    interpreter.run(&program)?;
    Ok(interpreter.take_output())
}

