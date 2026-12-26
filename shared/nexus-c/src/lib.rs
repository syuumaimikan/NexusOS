//! **Nexus C**: a small, real subset of C for NexusOS.
//!
//! Characters to tokens, tokens to a tree, and the tree to x86-64 machine code
//! packed into a NexusOS ELF binary. There is no assembler, no linker and no
//! library underneath: every byte of the produced image is emitted here, and
//! the generated program needs nothing but the machine it runs on.
//!
//! # What it has
//!
//! `int` and `char` declarations, `printf()` with `%d` and `%s` format strings,
//! `if` / `else if` / `else`, `while` and `for` loops, `return`, function
//! definitions and calls, the arithmetic, comparison, logical and bitwise
//! operators, assignment, local variables, and string literals. Compile a
//! program and run it:
//!
//! ```text
//! int main() {
//!     int total = 0;
//!     int i = 1;
//!     while (i <= 100) {
//!         total = total + i;
//!         i = i + 1;
//!     }
//!     printf("total = %d\n", total);
//!     return 0;
//! }
//! ```
//!
//! # What it deliberately does not have
//!
//! No floating point, no pointers beyond string literals, no arrays, no
//! structs, no `break` or `continue`, no separate compilation. Each is a real
//! feature and named here rather than half-built.
//!
//! The compiler is `#![no_std]` and is built for `x86_64-nexus-user`; the ELF
//! it emits enters at `_start`, which calls `main` and exits with its status,
//! writing through standard output (channel handle two) with the `ChannelWrite`
//! system call and stopping with the `Exit` system call.

#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

pub mod codegen;
pub mod lexer;
pub mod parser;

use alloc::string::String;
use alloc::vec::Vec;

/// What went wrong, as a message a person can read.
///
/// One type for all three stages: a person compiling a program does not care
/// whether the trouble was found by the lexer, the parser or the code
/// generator, only what is wrong and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trouble {
    pub line: usize,
    pub what: String,
}

impl Trouble {
    /// One, at a line.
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

/// Compile a C subset source file into a NexusOS ELF binary.
///
/// The returned bytes are a complete `ET_EXEC` x86-64 image: an ELF header,
/// one program header, the generated code, and the string data, entry point
/// `_start`, which calls `main` and exits with its status.
///
/// # Errors
///
/// The first thing that went wrong, at the line it happens on.
pub fn compile(source: &str) -> Result<Vec<u8>, String> {
    let (tokens, strings) = lexer::Lexer::new(source).lex()?;
    let program = parser::Parser::new(tokens, strings).parse()?;
    codegen::Codegen::new(program).emit()
}
