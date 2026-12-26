//! Machine code generation: an AST to a NexusOS ELF binary.
//!
//! No assembler, no linker, no library: every byte of the produced image is
//! emitted here. The image is one `PT_LOAD` segment at `0x400000` holding the
//! ELF header, one program header, the generated code and the string data. It
//! enters at `_start`, which calls `main` and exits with its status.
//!
//! Values are 64-bit integers; a `char` is the same width. A string literal
//! evaluates to the address of its bytes in the data section. Functions take
//! arguments on the stack and return in `rax`. Output uses the NexusOS
//! `ChannelWrite` system call (number 6) on handle two (standard output), and
//! programs stop with the `Exit` system call (number 0).

#![deny(unsafe_op_in_unsafe_fn)]

extern crate alloc;

use crate::parser::{self, BinaryOp, Expression, Function, Program, Statement, UnaryOp};
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

/// Load address of the image, as the kernel maps it.
const BASE: u64 = 0x40_0000;
/// ELF header size, then one program header.
const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;
/// Offset in the image where code starts.
const CODE_OFFSET: usize = EHDR_SIZE + PHDR_SIZE;

/// NexusOS system calls used by generated code.
const SYS_EXIT: u64 = 0;
const SYS_WRITE: u64 = 6;
/// Standard output handle, as the spawn service lends it.
const STDOUT: u64 = 2;

type Label = u32;
type StringRef = u32;

/// A pending relocation to patch once addresses are known.
enum Fixup {
    /// A `call rel32` to a function.
    Call { func: usize, pos: usize },
    /// A `mov rax, imm64` of a string address.
    String { index: StringRef, pos: usize },
}

/// Stack-frame layout for one function.
///
/// Slots are negative displacements from `rbp`, shared by parameters,
/// declared locals, two temporaries and a 24-byte conversion buffer:
///
///   - parameters and locals `0..n_slots` at `-[rbp - 8*(i+1)]`
///   - eight printf argument slots below them
///   - two temporaries, then a 24-byte buffer for integer conversion
#[derive(Clone, Copy)]
struct Frame {
    n_slots: usize,
    size: usize,
}

impl Frame {
    fn new(n_slots: usize) -> Self {
        // slots + 8 arg slots + 2 temps + 3 buffer slots, 8 bytes each.
        let raw = (n_slots + 13) * 8;
        let size = (raw + 15) & !15;
        Self { n_slots, size }
    }

    /// Displacement from `rbp` of slot `i` (parameter or local).
    fn slot(&self, i: usize) -> i32 {
        -(8 * (i + 1) as i32)
    }

    /// Displacement of temporary slot `t` (0 or 1).
    fn temp(&self, t: usize) -> i32 {
        -(8 * (self.n_slots + 9 + t) as i32)
    }

    /// Base displacement of the 24-byte conversion buffer.
    fn buffer(&self) -> i32 {
        -(8 * (self.n_slots + 11) as i32)
    }

    /// Displacement of one past the end of the conversion buffer.
    fn buffer_end(&self) -> i32 {
        self.buffer() + 24
    }
}

pub struct Codegen {
    program: Program,
    /// One entry per referenced string: original program strings first, then
    /// literal parts synthesized for `printf`.
    ref_bytes: Vec<Vec<u8>>,
    /// Ref id -> offset in the final `string_data`.
    ref_offsets: BTreeMap<StringRef, usize>,
    /// Ref id -> byte length.
    ref_lengths: BTreeMap<StringRef, usize>,
    code: Vec<u8>,
    /// Virtual address of each function, by index.
    func_addresses: Vec<u64>,
    /// Pending relocations.
    fixups: Vec<Fixup>,
    /// Bound label -> virtual address.
    labels: BTreeMap<Label, u64>,
    /// Label -> positions of `rel32` fields awaiting that label.
    label_uses: BTreeMap<Label, Vec<usize>>,
    next_label: Label,
    /// Local/parameter name -> displacement from `rbp`.
    locals: BTreeMap<u32, i32>,
    next_local: usize,
    /// Frame of the function currently being emitted.
    current_frame: Option<Frame>,
    /// Label that `return` jumps to in the function currently being emitted.
    return_target: Option<Label>,
}

impl Codegen {
    pub fn new(program: Program) -> Self {
        let ref_bytes: Vec<Vec<u8>> = program
            .strings
            .iter()
            .map(|s| s.as_bytes().to_vec())
            .collect();
        Self {
            program,
            ref_bytes,
            ref_offsets: BTreeMap::new(),
            ref_lengths: BTreeMap::new(),
            code: Vec::new(),
            func_addresses: Vec::new(),
            fixups: Vec::new(),
            labels: BTreeMap::new(),
            label_uses: BTreeMap::new(),
            next_label: 0,
            locals: BTreeMap::new(),
            next_local: 0,
            current_frame: None,
            return_target: None,
        }
    }

    /// Emit a complete ELF image.
    pub fn emit(mut self) -> Result<Vec<u8>, String> {
        // Compute every function's frame (needed for its address layout) while
        // borrowing immutably, then emit each function with a mutable borrow.
        let frames: Vec<Frame> = self
            .program
            .functions
            .iter()
            .map(|fun| Frame::new(self.count_slots(fun)))
            .collect();
        let functions: Vec<Function> = self.program.functions.iter().cloned().collect();
        // _start: call main, then exit with its status.
        let main = self
            .program
            .functions
            .iter()
            .position(|fun| self.program.strings[fun.name as usize] == "main")
            .ok_or_else(|| alloc::format!("no main function"))?;
        self.emit_bytes(&[0xe8]);                              // call rel32 main
        let call_pos = self.code.len();
        self.emit_bytes(&[0; 4]);
        self.fixups.push(Fixup::Call { func: main, pos: call_pos });
        self.emit_bytes(&[0x48, 0x31, 0xff]);                  // xor rdi, rdi (status 0)
        self.emit_bytes(&[0xb8]);                              // mov eax, SYS_EXIT
        self.emit_u32(SYS_EXIT as u32);
        self.emit_bytes(&[0x0f, 0x05]);                        // syscall
        for (index, fun) in functions.iter().enumerate() {
            let frame = frames[index];
            self.func_addresses.push(BASE + self.code.len() as u64);
            self.emit_function(fun, frame)?;
        }

        self.patch_call_fixups()?;

        // Place string data after code, then patch string-address movabs.
        let code_len = self.code.len();
        let mut offset = code_len;
        for (index, bytes) in self.ref_bytes.iter().enumerate() {
            self.ref_offsets.insert(index as u32, offset);
            self.ref_lengths.insert(index as u32, bytes.len());
            offset += bytes.len();
        }
        let mut string_data = Vec::with_capacity(offset - code_len);
        for bytes in &self.ref_bytes {
            string_data.extend_from_slice(bytes);
        }
        let string_fixups: Vec<(u32, usize)> = self
            .fixups
            .iter()
            .filter_map(|f| match f {
                Fixup::String { index, pos } => Some((*index, *pos)),
                _ => None,
            })
            .collect();
        for (index, pos) in string_fixups {
            let addr = BASE + (code_len + self.ref_offsets[&index]) as u64;
            self.code[pos..pos + 8].copy_from_slice(&addr.to_le_bytes());
        }

        let total = CODE_OFFSET + self.code.len() + string_data.len();
        let mut image = Vec::with_capacity(total);
        image.extend_from_slice(&elf_header(BASE + CODE_OFFSET as u64, total as u64));
        image.extend_from_slice(&program_header(total as u64));
        image.extend_from_slice(&self.code);
        image.extend_from_slice(&string_data);
        Ok(image)
    }

    /// Total frame slots: parameters plus declared locals.
    fn count_slots(&self, fun: &Function) -> usize {
        let mut n = fun.parameters.len();
        self.count_decls(&fun.body, &mut n);
        n
    }

    fn count_decls(&self, stmt: &Statement, n: &mut usize) {
        match stmt {
            Statement::Decl { .. } => *n += 1,
            Statement::Block { statements } => {
                for s in statements {
                    self.count_decls(s, n);
                }
            }
            Statement::If { then, else_branch, .. } => {
                self.count_decls(then, n);
                if let Some(other) = else_branch {
                    self.count_decls(other, n);
                }
            }
            Statement::While { body, .. } => {
                self.count_decls(body, n);
            }
            Statement::For {
                init,
                condition,
                next,
                body,
            } => {
                if let Some(init) = init {
                    self.count_decls(init, n);
                }
                if let Some(c) = condition {
                    self.count_decls_expr(c, n);
                }
                if let Some(c) = next {
                    self.count_decls_expr(c, n);
                }
                self.count_decls(body, n);
            }
            Statement::Return { expression, .. } => {
                if let Some(e) = expression {
                    self.count_decls_expr(e, n);
                }
            }
            Statement::Expr { expression, .. } => {
                self.count_decls_expr(expression, n);
            }
        }
    }

    fn count_decls_expr(&self, expr: &Expression, _n: &mut usize) {
        match expr {
            Expression::Binary { left, right, .. } => {
                self.count_decls_expr(left, _n);
                self.count_decls_expr(right, _n);
            }
            Expression::Unary { expression, .. } => self.count_decls_expr(expression, _n),
            Expression::Assign { expression, .. } => self.count_decls_expr(expression, _n),
            Expression::Call { arguments, .. } => {
                for arg in arguments {
                    self.count_decls_expr(arg, _n);
                }
            }
            _ => {}
        }
    }

    /// Emit one function definition.
    fn emit_function(&mut self, fun: &Function, frame: Frame) -> Result<(), String> {
        self.locals.clear();
        self.next_local = 0;
        self.current_frame = Some(frame);

        // Assign slots to parameters first.
        for (i, (_, name)) in fun.parameters.iter().enumerate() {
            self.locals.insert(*name, frame.slot(i));
        }
        self.next_local = fun.parameters.len();

        let end_label = self.new_label();
        self.return_target = Some(end_label);

        // Prologue.
        self.emit_bytes(&[0x55]);                                    // push rbp
        self.emit_bytes(&[0x48, 0x89, 0xe5]);                        // mov rbp, rsp
        self.emit_bytes(&[0x48, 0x81, 0xec]);                        // sub rsp, imm32
        self.emit_u32(frame.size as u32);

        // Copy passed arguments from the stack into parameter slots. At entry
        // (after push rbp / mov rbp, rsp) argument i is at [rbp + 16 + 8*i].
        for i in 0..fun.parameters.len() {
            let arg_disp = 16 + 8 * i;
            let slot = frame.slot(i);
            self.emit_bytes(&[0x48, 0x8b, 0x85]);                    // mov rax, [rbp + disp32]
            self.emit_i32(arg_disp as i32);
            self.store_slot(slot)?;
        }

        // Body.
        match &fun.body {
            Statement::Block { statements } => {
                for stmt in statements {
                    self.emit_stmt(stmt)?;
                }
            }
            _ => return Err("function body is not a block".into()),
        }

        // Epilogue target (returns jump here).
        self.bind_label(end_label)?;

        // Epilogue: leave; ret
        self.emit_bytes(&[0xc9]);                                    // leave
        self.emit_bytes(&[0xc3]);                                    // ret

        self.current_frame = None;
        self.return_target = None;
        Ok(())
    }

    fn frame(&self) -> Frame {
        *self.current_frame.as_ref().expect("codegen outside a function")
    }

    // -- statements -------------------------------------------------------

    fn emit_stmt(&mut self, stmt: &Statement) -> Result<(), String> {
        let _frame = self.frame();
        match stmt {
            Statement::Decl { type_: _, name, init } => {
                let slot = self.local_slot(*name);
                if let Some(init) = init {
                    self.emit_expr(init)?;
                    self.store_slot(slot)?;
                }
                Ok(())
            }
            Statement::If {
                condition,
                then,
                else_branch,
            } => {
                let else_label = self.new_label();
                let end_label = self.new_label();
                self.emit_expr(condition)?;
                self.emit_bytes(&[0x48, 0x85, 0xc0]);                // test rax, rax
                self.emit_jcc(0x84, else_label)?;              // jz else
                self.emit_stmt(then)?;
                self.emit_jmp(end_label)?;
                self.bind_label(else_label)?;
                if let Some(other) = else_branch {
                    self.emit_stmt(other)?;
                }
                self.bind_label(end_label)?;
                Ok(())
            }
            Statement::While { condition, body } => {
                let loop_label = self.new_label();
                let end_label = self.new_label();
                self.bind_label(loop_label)?;
                self.emit_expr(condition)?;
                self.emit_bytes(&[0x48, 0x85, 0xc0]);                // test rax, rax
                self.emit_jcc(0x84, end_label)?;               // jz end
                self.emit_stmt(body)?;
                self.emit_jmp(loop_label)?;
                self.bind_label(end_label)?;
                Ok(())
            }
            Statement::For {
                init,
                condition,
                next,
                body,
            } => {
                let loop_label = self.new_label();
                let end_label = self.new_label();
                if let Some(init) = init {
                    self.emit_stmt(init)?;
                }
                self.bind_label(loop_label)?;
                if let Some(condition) = condition {
                    self.emit_expr(condition)?;
                    self.emit_bytes(&[0x48, 0x85, 0xc0]);
                    self.emit_jcc(0x84, end_label)?;           // jz end
                }
                self.emit_stmt(body)?;
                if let Some(next) = next {
                    self.emit_expr(next)?;
                }
                self.emit_jmp(loop_label)?;
                self.bind_label(end_label)?;
                Ok(())
            }
            Statement::Return { expression } => {
                if let Some(expr) = expression {
                    self.emit_expr(expr)?;
                } else {
                    self.emit_bytes(&[0x48, 0x31, 0xc0]);            // xor rax, rax
                }
                let Some(end_label) = self.return_target else {
                    return Err("return outside a function".into());
                };
                self.emit_jmp(end_label)?;
                Ok(())
            }
            Statement::Expr { expression } => {
                self.emit_expr(expression)?;
                Ok(())
            }
            Statement::Block { statements } => {
                for stmt in statements {
                    self.emit_stmt(stmt)?;
                }
                Ok(())
            }
        }
    }

    // -- expressions ------------------------------------------------------

    /// Emit an expression, leaving its value in `rax`.
    fn emit_expr(&mut self, expr: &Expression) -> Result<(), String> {
        let _frame = self.frame();
        match expr {
            Expression::Lit(value) => {
                if *value <= i32::MAX as u64 {
                    self.emit_bytes(&[0xb8]);
                    self.emit_u32(*value as u32);
                } else {
                    self.emit_bytes(&[0x48, 0xb8]);
                    self.emit_u64(*value);
                }
                Ok(())
            }
            Expression::Str(index) => {
                self.emit_bytes(&[0x48, 0xb8]);                      // mov rax, imm64
                let pos = self.code.len();
                self.emit_bytes(&[0; 8]);
                self.fixups.push(Fixup::String {
                    index: *index,
                    pos,
                });
                Ok(())
            }
            Expression::Var(name) => {
                let slot = self.local_slot(*name);
                self.emit_bytes(&[0x48, 0x8b, 0x85]);                // mov rax, [rbp + disp32]
                self.emit_i32(slot);
                Ok(())
            }
            Expression::Assign { name, expression } => {
                let slot = self.local_slot(*name);
                self.emit_expr(expression)?;
                self.store_slot(slot)?;
                Ok(())
            }
            Expression::Binary { op, left, right } => {
                self.emit_binary(op, left, right)
            }
            Expression::Unary { op, expression } => {
                self.emit_expr(expression)?;
                match op {
                    UnaryOp::Neg => self.emit_bytes(&[0x48, 0xf7, 0xd8]), // neg rax
                    UnaryOp::Not => {
                        self.emit_bytes(&[0x48, 0x85, 0xc0]);        // test rax, rax
                        self.emit_bytes(&[0x0f, 0x94, 0xc0]);        // sete al
                        self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);  // movzx rax, al
                    }
                    UnaryOp::BitNot => self.emit_bytes(&[0x48, 0xf7, 0xd0]), // not rax
                }
                Ok(())
            }
            Expression::Call { name, arguments } => {
                if *name == parser::PRINTF_NAME {
                    self.emit_printf(arguments)
                } else {
                    self.emit_call(*name, arguments)
                }
            }
        }
    }

    /// Allocate (or reuse) the stack slot for a variable.
    fn local_slot(&mut self, name: u32) -> i32 {
        if let Some(&slot) = self.locals.get(&name) {
            return slot;
        }
        let slot = self.frame().slot(self.next_local);
        self.locals.insert(name, slot);
        self.next_local += 1;
        slot
    }

    fn store_slot(&mut self, slot: i32) -> Result<(), String> {
        self.emit_bytes(&[0x48, 0x89, 0x85]);                        // mov [rbp + disp32], rax
        self.emit_i32(slot);
        Ok(())
    }

    fn emit_i32(&mut self, value: i32) {
        self.emit_bytes(&value.to_le_bytes());
    }

    fn emit_u32(&mut self, value: u32) {
        self.emit_bytes(&value.to_le_bytes());
    }

    fn emit_u64(&mut self, value: u64) {
        self.emit_bytes(&value.to_le_bytes());
    }

    /// Emit `left op right` using two temporaries.
    fn emit_binary(
        &mut self,
        op: &BinaryOp,
        left: &Expression,
        right: &Expression,
    ) -> Result<(), String> {
        let frame = self.frame();
        let t1 = frame.temp(0);
        let t2 = frame.temp(1);

        self.emit_expr(left)?;
        self.store_slot(t1)?;
        self.emit_expr(right)?;
        self.store_slot(t2)?;
        self.load_slot(t1)?;                                   // rax = left

        macro_rules! rm { ($($op:tt)*) => {{
            self.emit_bytes(&[$($op)*, 0x85]);
            self.emit_i32(t2);
        }};}

        match op {
            BinaryOp::Add => rm!(0x48, 0x03),                  // add rax, [rbp + t2]
            BinaryOp::Sub => rm!(0x48, 0x2b),                  // sub rax, [rbp + t2]
            BinaryOp::Mul => {
                self.emit_bytes(&[0x48, 0x0f, 0xaf, 0x85]);          // imul rax, [rbp + t2]
                self.emit_i32(t2);
            }
            BinaryOp::Div => {
                self.emit_bytes(&[0x48, 0x99]);                      // cqo
                self.emit_bytes(&[0x48, 0xf7, 0xed]);                // idiv [rbp + t2]
                self.emit_i32(t2);
            }
            BinaryOp::Mod => {
                self.emit_bytes(&[0x48, 0x99]);                      // cqo
                self.emit_bytes(&[0x48, 0xf7, 0xed]);                // idiv [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x48, 0x89, 0xd0]);                // mov rax, rdx (remainder)
            }
            BinaryOp::Eq => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);                // cmp rax, [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x94, 0xc0]);                // sete al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Ne => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x95, 0xc0]);                // setne al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Lt => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x9c, 0xc0]);                // setl al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Le => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x9e, 0xc0]);                // setle al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Gt => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x9f, 0xc0]);                // setg al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Ge => {
                self.emit_bytes(&[0x48, 0x3b, 0x85]);
                self.emit_i32(t2);
                self.emit_bytes(&[0x0f, 0x9d, 0xc0]);                // setge al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::And => {
                self.emit_bytes(&[0x48, 0x23, 0x85]);                // and rax, [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x48, 0x85, 0xc0]);                // test rax, rax
                self.emit_bytes(&[0x0f, 0x94, 0xc0]);                // sete al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::Or => {
                self.emit_bytes(&[0x48, 0x0b, 0x85]);                // or rax, [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x48, 0x85, 0xc0]);                // test rax, rax
                self.emit_bytes(&[0x0f, 0x94, 0xc0]);                // sete al
                self.emit_bytes(&[0x48, 0x0f, 0xb6, 0xc0]);          // movzx rax, al
            }
            BinaryOp::BitAnd => rm!(0x48, 0x23),
            BinaryOp::BitOr => rm!(0x48, 0x0b),
            BinaryOp::BitXor => rm!(0x48, 0x33),
            BinaryOp::Shl => {
                self.emit_bytes(&[0x48, 0x8b, 0x8d]);                // mov rcx, [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x48, 0xd3, 0xe0]);                // shl rax, cl
            }
            BinaryOp::Shr => {
                self.emit_bytes(&[0x48, 0x8b, 0x8d]);                // mov rcx, [rbp + t2]
                self.emit_i32(t2);
                self.emit_bytes(&[0x48, 0xd3, 0xe8]);                // shr rax, cl
            }
        }
        Ok(())
    }

    fn load_slot(&mut self, slot: i32) -> Result<(), String> {
        self.emit_bytes(&[0x48, 0x8b, 0x85]);                        // mov rax, [rbp + disp32]
        self.emit_i32(slot);
        Ok(())
    }

    // -- printf -----------------------------------------------------------

    /// Parse a format string into literal segments and specifiers.
    fn parse_format(bytes: &[u8]) -> Vec<Part> {
        let mut parts = Vec::new();
        let mut literal_start = 0usize;
        let mut pos = 0usize;
        while pos < bytes.len() {
            if bytes[pos] == b'%' {
                if pos + 1 < bytes.len() && bytes[pos + 1] == b'%' {
                    pos += 2;
                    continue;
                }
                if pos > literal_start {
                    parts.push(Part::Literal(bytes[literal_start..pos].to_vec()));
                }
                let spec = bytes.get(pos + 1).copied();
                parts.push(Part::Spec(spec));
                pos += if spec.is_some() { 2 } else { 1 };
                literal_start = pos;
            } else {
                pos += 1;
            }
        }
        if literal_start < bytes.len() {
            parts.push(Part::Literal(bytes[literal_start..].to_vec()));
        }
        parts
    }

    fn emit_printf(&mut self, arguments: &[Expression]) -> Result<(), String> {
        if arguments.is_empty() {
            return Err("printf: missing format string".into());
        }
        let Expression::Str(format_index) = &arguments[0] else {
            return Err("printf: format must be a string literal".into());
        };
        let format = &self.program.strings[*format_index as usize];
        let bytes = format.as_bytes();
        let parts = Self::parse_format(bytes);

        let mut arg_i = 1usize;
        for part in parts {
            match part {
                Part::Literal(chunk) => {
                    let index = self.add_ref(chunk.as_slice());
                    self.emit_address_ref(index)?;
                    self.emit_write_rax(chunk.len())?;
                }
                Part::Spec(spec) => {
                    if arg_i >= arguments.len() {
                        return Err("printf: missing argument for format specifier".into());
                    }
                    let arg = &arguments[arg_i];
                    arg_i += 1;
                    match spec {
                        Some(b'd') => {
                            self.emit_expr(arg)?;
                            self.emit_write_integer()?;
                        }
                        Some(b's') => {
                            let Expression::Str(str_index) = arg else {
                                return Err("printf: %s requires a string literal".into());
                            };
                            self.emit_address_ref(*str_index)?;
                            self.emit_write_rax(self.ref_length(*str_index))?;
                        }
                        Some(b'%') => {
                            let index = self.add_ref(b"%");
                            self.emit_address_ref(index)?;
                            self.emit_write_rax(1)?;
                        }
                        None => {
                            return Err("printf: format string ends with a bare '%'".into());
                        }
                        _ => {
                            return Err(alloc::format!(
                                "printf: unsupported format specifier {:?}",
                                spec
                            ));
                        }
                    }
                }
            }
        }

        if arg_i < arguments.len() {
            return Err("printf: too many arguments".into());
        }
        Ok(())
    }

    /// Emit `mov rax, <address of string ref>` with a pending fixup.
    fn emit_address_ref(&mut self, index: StringRef) -> Result<(), String> {
        self.emit_bytes(&[0x48, 0xb8]);                              // mov rax, imm64
        let pos = self.code.len();
        self.emit_bytes(&[0; 8]);
        self.fixups.push(Fixup::String { index, pos });
        Ok(())
    }

    /// Emit a `write(stdout, rax, len)` syscall.
    fn emit_write_rax(&mut self, len: usize) -> Result<(), String> {
        self.emit_bytes(&[0xbf]);                                    // mov edi, STDOUT
        self.emit_u32(STDOUT as u32);
        self.emit_bytes(&[0x48, 0x89, 0xc6]);                        // mov rsi, rax
        self.emit_bytes(&[0xba]);                                    // mov edx, len
        self.emit_u32(len as u32);
        self.emit_bytes(&[0xb8]);                                    // mov eax, SYS_WRITE
        self.emit_u32(SYS_WRITE as u32);
        self.emit_bytes(&[0x0f, 0x05]);                              // syscall
        Ok(())
    }

    /// Convert the integer in `rax` to decimal and write it to stdout.
    fn emit_write_integer(&mut self) -> Result<(), String> {
        let frame = self.frame();
        let val_slot = frame.temp(0);
        let neg_flag_slot = frame.temp(1);
        let _buf = frame.buffer();
        let buf_end = frame.buffer_end();

        self.emit_bytes(&[0x48, 0x89, 0x85]);                        // mov [rbp + val_slot], rax
        self.emit_i32(val_slot);

        self.emit_bytes(&[0x48, 0x85, 0xc0]);                        // test rax, rax
        let jns_label = self.new_label();
        self.emit_jcc(0x88, jns_label)?;                       // jns .positive
        // negative: negate, set flag
        self.emit_bytes(&[0x48, 0xf7, 0xd8]);                        // neg rax
        self.emit_bytes(&[0xc6, 0x05]);                              // mov byte [rbp + neg_flag], 1
        self.emit_i32(neg_flag_slot);
        self.emit_bytes(&[0x01]);
        self.bind_label(jns_label)?;
        // .positive:
        self.emit_bytes(&[0x48, 0x8b, 0xbd]);                        // lea rdi, [rbp + buf_end]
        self.emit_i32(buf_end);
        self.emit_bytes(&[0xc6, 0x07, 0x00]);                        // mov byte [rdi], 0

        let loop_label = self.new_label();
        self.bind_label(loop_label)?;                          // .dec:
        self.emit_bytes(&[0x48, 0x8b, 0x85]);                        // mov rax, [rbp + val_slot]
        self.emit_i32(val_slot);
        self.emit_bytes(&[0x48, 0x31, 0xd2]);                        // xor rdx, rdx
        self.emit_bytes(&[0x48, 0xb9, 0x0a, 0x00, 0x00, 0x00]);      // mov rcx, 10
        self.emit_bytes(&[0x48, 0xf7, 0xf9]);                        // idiv rcx
        self.emit_bytes(&[0x80, 0xc2, 0x30]);                        // add dl, '0'
        self.emit_bytes(&[0x48, 0xff, 0xcf]);                        // dec rdi
        self.emit_bytes(&[0x88, 0x17]);                              // mov [rdi], dl
        self.emit_bytes(&[0x48, 0x85, 0xc0]);                        // test rax, rax
        self.emit_jmp(loop_label)?;                            // jmp .dec (backward, bound)

        // sign
        self.emit_bytes(&[0x80, 0x3d]);                              // cmp byte [rbp + neg_flag], 0
        self.emit_i32(neg_flag_slot);
        self.emit_bytes(&[0x01]);
        let no_sign_label = self.new_label();
        self.emit_jcc(0x84, no_sign_label)?;                   // je .no_sign
        self.emit_bytes(&[0x48, 0xff, 0xcf]);                        // dec rdi
        self.emit_bytes(&[0xc6, 0x07, 0x2d]);                        // mov byte [rdi], '-'
        self.bind_label(no_sign_label)?;
        // .no_sign:
        // write: rsi = rdi (first char), rdx = buf_end - rdi
        self.emit_bytes(&[0x48, 0x89, 0xfe]);                        // mov rsi, rdi
        self.emit_bytes(&[0x48, 0x8d, 0x85]);                        // lea rax, [rbp + buf_end]
        self.emit_i32(buf_end);
        self.emit_bytes(&[0x48, 0x29, 0xf8]);                        // sub rax, rdi   (length)
        self.emit_bytes(&[0x48, 0x89, 0xc2]);                        // mov rdx, rax
        self.emit_bytes(&[0xbf]);                                    // mov edi, STDOUT
        self.emit_u32(STDOUT as u32);
        self.emit_bytes(&[0xb8]);                                    // mov eax, SYS_WRITE
        self.emit_u32(SYS_WRITE as u32);
        self.emit_bytes(&[0x0f, 0x05]);                              // syscall
        Ok(())
    }

    // -- calls ------------------------------------------------------------

    fn emit_call(
        &mut self,
        name: u32,
        arguments: &[Expression],
    ) -> Result<(), String> {
        let func_index = self
            .program
            .functions
            .iter()
            .position(|f| f.name == name)
            .ok_or_else(|| alloc::format!("undeclared function"))?;
        let n_params = self.program.functions[func_index].parameters.len();
        if arguments.len() != n_params {
            return Err("wrong number of arguments to function".into());
        }
        // Arguments are passed on the stack: evaluate in reverse order so the
        // first argument ends up at the lowest address, then `call`.
        for arg in arguments.iter().rev() {
            self.emit_expr(arg)?;
            self.emit_bytes(&[0x50]);                                // push rax
        }
        self.emit_bytes(&[0xe8, 0, 0, 0, 0]);                        // call rel32
        self.fixups.push(Fixup::Call {
            func: func_index,
            pos: self.code.len() - 4,
        });
        if !arguments.is_empty() {
            self.emit_bytes(&[0x48, 0x81, 0xc4]);                    // add rsp, imm32
            self.emit_u32((arguments.len() * 8) as u32);
        }
        Ok(())
    }

    // -- label / relocation machinery -------------------------------------

    fn new_label(&mut self) -> Label {
        let id = self.next_label;
        self.next_label += 1;
        id
    }

    fn bind_label(&mut self, label: Label) -> Result<(), String> {
        let addr = BASE + self.code.len() as u64;
        self.labels.insert(label, addr);
        if let Some(positions) = self.label_uses.remove(&label) {
            for pos in positions {
                self.patch_rel32(pos, addr)?;
            }
        }
        Ok(())
    }

    fn emit_jmp(&mut self, label: Label) -> Result<(), String> {
        self.emit_rel32(&[0xe9], 0, label)
    }

    fn emit_jcc(&mut self, cond: u8, label: Label) -> Result<(), String> {
        self.emit_rel32(&[0x0f, cond], cond, label)
    }

    fn emit_rel32(
        &mut self,
        prefix: &[u8],
        _cond: u8,
        label: Label,
    ) -> Result<(), String> {
        self.emit_bytes(prefix);
        self.emit_bytes(&[0, 0, 0, 0]);
        let pos = self.code.len() - 4;
        if let Some(&addr) = self.labels.get(&label) {
            self.patch_rel32(pos, addr)?;
        } else {
            self.label_uses.entry(label).or_default().push(pos);
        }
        Ok(())
    }

    fn patch_rel32(&mut self, pos: usize, target: u64) -> Result<(), String> {
        let next = (pos + 4) as u64;
        let rel = target.wrapping_sub(BASE).wrapping_sub(next) as i32;
        self.code[pos..pos + 4].copy_from_slice(&(rel as u32).to_le_bytes());
        Ok(())
    }

    fn patch_call_fixups(&mut self) -> Result<(), String> {
        let call_fixups: Vec<(usize, usize)> = self
            .fixups
            .iter()
            .filter_map(|f| match f {
                Fixup::Call { func, pos } => Some((*func, *pos)),
                _ => None,
            })
            .collect();
        for (func, pos) in call_fixups {
            let target = self.func_addresses[func];
            self.patch_rel32(pos, target)?;
        }
        Ok(())
    }

    // -- strings ----------------------------------------------------------

    /// Add a string data chunk and return its ref id.
    fn add_ref(&mut self, bytes: &[u8]) -> StringRef {
        // Reuse an identical existing chunk.
        for (index, existing) in self.ref_bytes.iter().enumerate() {
            if existing.as_slice() == bytes {
                return index as u32;
            }
        }
        let index = self.ref_bytes.len() as u32;
        self.ref_bytes.push(bytes.to_vec());
        self.ref_lengths.insert(index, bytes.len());
        index
    }

    fn ref_length(&self, index: u32) -> usize {
        self.ref_lengths[&index]
    }

    // -- helpers ----------------------------------------------------------

    fn emit_bytes(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }
}

/// A part of a format string.
enum Part {
    Literal(Vec<u8>),
    Spec(Option<u8>),
}

/// ELF64 header.
fn elf_header(entry: u64, _total: u64) -> [u8; 64] {
    let mut h = [0u8; 64];
    h[0..4].copy_from_slice(b"\x7fELF");
    h[4] = 2; // ELFCLASS64
    h[5] = 1; // little endian
    h[6] = 1; // EV_CURRENT
    h[16..18].copy_from_slice(&2u16.to_le_bytes()); // e_type = ET_EXEC
    h[18..20].copy_from_slice(&62u16.to_le_bytes()); // e_machine = EM_X86_64
    h[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
    h[24..32].copy_from_slice(&entry.to_le_bytes()); // e_entry
    h[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    h[40..48].copy_from_slice(&0u64.to_le_bytes()); // e_shoff
    h[48..52].copy_from_slice(&0u32.to_le_bytes()); // e_flags
    h[52..54].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    h[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    h[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
    h
}

/// One program header: `PT_LOAD` covering the whole image.
fn program_header(total: u64) -> [u8; 56] {
    let mut p = [0u8; 56];
    p[0..4].copy_from_slice(&1u32.to_le_bytes());   // p_type = PT_LOAD
    p[4..8].copy_from_slice(&5u32.to_le_bytes());   // p_flags = PF_R | PF_X
    p[8..16].copy_from_slice(&0u64.to_le_bytes());  // p_offset
    p[16..24].copy_from_slice(&BASE.to_le_bytes()); // p_vaddr
    p[24..32].copy_from_slice(&BASE.to_le_bytes()); // p_paddr
    p[32..40].copy_from_slice(&total.to_le_bytes()); // p_filesz
    p[40..48].copy_from_slice(&total.to_le_bytes()); // p_memsz
    p[48..56].copy_from_slice(&0x1000u64.to_le_bytes()); // p_align
    p
}
