//! Walking the tree.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::parser::{Binary, Expression, Program, Statement, Target, Unary};
use crate::value::Value;
use crate::Trouble;

/// How deep calls may go.
///
/// A bound rather than a stack overflow. This runs on a thread with a fixed
/// stack, and a program that recurses without an end would take the whole
/// machine down rather than report a mistake -- which is the difference between
/// a language and a hazard.
const DEEPEST: usize = 64;

/// How many steps a program may take.
///
/// The same argument. `while true: pass` is a program somebody will write, and
/// it should end with a sentence rather than with a machine that has to be
/// turned off. Ten million steps is far more than any sensible program.
const MOST_STEPS: u64 = 10_000_000;

/// Why evaluation of a block stopped.
enum Flow {
    /// It reached the end.
    Normal,
    /// It hit a `return`.
    Return(Value),
    /// It hit a `break`.
    Break,
    /// It hit a `continue`.
    Continue,
}

/// One scope: names to values, in the order they were defined.
struct Frame {
    locals: Vec<(String, Value)>,
}

/// A running program.
pub struct Interpreter {
    /// The scope stack: the last frame is the one being executed. A function
    /// call pushes a fresh frame, so a caller's names cannot leak into a callee
    /// and a callee's names cannot leak out -- shadowing is the rule.
    frames: Vec<Frame>,
    /// Everything the program has printed, one line per `print()` call.
    output: Vec<String>,
    depth: usize,
    steps: u64,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpreter {
    /// One with nothing defined.
    #[must_use]
    pub fn new() -> Self {
        Self {
            frames: alloc::vec![Frame {
                locals: Vec::new(),
            }],
            output: Vec::new(),
            depth: 0,
            steps: 0,
        }
    }

    /// Everything the program has printed, taking it.
    #[must_use]
    pub fn take_output(&mut self) -> Vec<String> {
        core::mem::take(&mut self.output)
    }

    /// Run a whole program.
    ///
    /// # Errors
    ///
    /// The first thing that went wrong, with its line.
    pub fn run(&mut self, program: &Program) -> Result<(), Trouble> {
        match self.block(program)? {
            Flow::Normal => Ok(()),
            Flow::Return(_) => Err(Trouble::at(0, "return outside function")),
            Flow::Break => Err(Trouble::at(0, "break outside loop")),
            Flow::Continue => Err(Trouble::at(0, "continue outside loop")),
        }
    }

    /// One statement at a time, until the block ends or a flow control
    /// statement jumps out of it.
    fn block(&mut self, program: &Program) -> Result<Flow, Trouble> {
        for statement in program {
            self.steps += 1;
            if self.steps > MOST_STEPS {
                return Err(Trouble::at(
                    line_of(statement),
                    "this program has run for too long; is a loop going nowhere?",
                ));
            }
            let flow = self.statement(statement)?;
            match flow {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    /// One statement.
    fn statement(&mut self, statement: &Statement) -> Result<Flow, Trouble> {
        match statement {
            Statement::Expr { expression, .. } => {
                self.eval(expression)?;
                Ok(Flow::Normal)
            }
            Statement::Assign { target, value, line: _ } => {
                let value = self.eval(value)?;
                self.assign(target, value)?;
                Ok(Flow::Normal)
            }
            Statement::If {
                condition,
                then,
                otherwise,
                line: _,
            } => {
                if self.eval(condition)?.is_truthy() {
                    return self.block(then);
                }
                if !otherwise.is_empty() {
                    return self.block(otherwise); // `elif` is one `if`, nested
                }
                Ok(Flow::Normal)
            }
            Statement::While {
                condition,
                body,
                line: _,
            } => {
                while self.eval(condition)?.is_truthy() {
                    match self.block(body)? {
                        Flow::Break => break,
                        Flow::Continue => continue,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                        Flow::Normal => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Statement::For {
                target,
                iterable,
                body,
                line,
            } => {
                let iterable = self.eval(iterable)?;
                let Value::List(items) = iterable else {
                    return Err(Trouble::at(
                        *line,
                        alloc::format!(
                            "cannot iterate over {}",
                            iterable.kind()
                        ),
                    ));
                };
                let items = items.borrow();
                for item in items.iter() {
                    self.assign_name(target.clone(), item.clone())?;
                    match self.block(body)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        Flow::Continue => continue,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal)
            }
            Statement::Function {
                name,
                parameters,
                body,
                line,
            } => {
                let value = Value::Function {
                    name: name.clone(),
                    parameters: parameters.clone(),
                    body: body.clone(),
                    line: *line,
                };
                self.assign_name(name.clone(), value)?;
                Ok(Flow::Normal)
            }
            Statement::Return { value, line: _ } => {
                let value = match value {
                    Some(expression) => self.eval(expression)?,
                    None => Value::None,
                };
                Ok(Flow::Return(value))
            }
            Statement::Pass { .. } => Ok(Flow::Normal),
            Statement::Break { .. } => Ok(Flow::Break),
            Statement::Continue { .. } => Ok(Flow::Continue),
        }
    }

    /// Assign to a name or to `name[index]`.
    fn assign(&mut self, target: &Target, value: Value) -> Result<(), Trouble> {
        match target {
            Target::Name(name) => self.assign_name(name.clone(), value),
            Target::Subscript { name, index, line } => {
                let base = self.lookup(name)?;
                let index = self.eval(index)?;
                match base {
                    Value::List(cells) => {
                        let at = index_as_int(&index, *line)?;
                        let len = cells.borrow().len() as i64;
                        let at = normalize_index(at, len);
                        if at < 0 || at >= len {
                            return Err(Trouble::at(*line, "list assignment index out of range"));
                        }
                        cells.borrow_mut()[at as usize] = value;
                        Ok(())
                    }
                    Value::Dict(entries) => {
                        let Value::Str(key) = index else {
                            return Err(Trouble::at(
                                *line,
                                "dictionary keys must be strings",
                            ));
                        };
                        let mut entries = entries.borrow_mut();
                        match entries.iter_mut().find(|(existing, _)| existing == key.as_ref()) {
                            Some((_, existing)) => *existing = value,
                            None => entries.push((key.as_ref().clone(), value)),
                        }
                        Ok(())
                    }
                    other => Err(Trouble::at(
                        *line,
                        alloc::format!("{} object is not subscriptable", other.kind()),
                    )),
                }
            }
        }
    }

    /// Assign to a name in the current scope: update it there if it already
    /// lives there, otherwise create it there. Shadowing is the rule.
    fn assign_name(&mut self, name: String, value: Value) -> Result<(), Trouble> {
        let frame = self.frames.last_mut().expect("there is always a frame");
        if let Some((_, existing)) = frame.locals.iter_mut().find(|(existing_name, _)| {
            existing_name == &name
        }) {
            *existing = value;
        } else {
            frame.locals.push((name, value));
        }
        Ok(())
    }

    /// Look a name up, innermost scope first.
    fn lookup(&self, name: &str) -> Result<Value, Trouble> {
        for frame in self.frames.iter().rev() {
            if let Some((_, value)) = frame.locals.iter().find(|(existing, _)| existing == name) {
                return Ok(value.clone());
            }
        }
        Err(Trouble::at(
            0,
            alloc::format!("name '{name}' is not defined"),
        ))
    }

    /// Evaluate an expression to a value.
    fn eval(&mut self, expression: &Expression) -> Result<Value, Trouble> {
        match expression {
            Expression::Int(value) => Ok(Value::Int(*value)),
            Expression::Str(text) => Ok(Value::string(text.clone())),
            Expression::Bool(flag) => Ok(Value::Bool(*flag)),
            Expression::None => Ok(Value::None),
            Expression::Name(name, line) => self
                .lookup(name)
                .map_err(|trouble| Trouble::at(*line, trouble.what)),
            Expression::Unary { operator, of, line } => {
                let of = self.eval(of)?;
                match operator {
                    Unary::Negate => match &of {
                        Value::Int(number) => Ok(Value::Int(-number)),
                        _ => Err(Trouble::at(
                            *line,
                            alloc::format!("bad operand type for unary -: {}", of.kind()),
                        )),
                    },
                    Unary::Not => Ok(Value::Bool(!of.is_truthy())),
                }
            }
            Expression::Binary {
                operator,
                left,
                right,
                line,
            } => {
                let left = self.eval(left)?;
                let right = self.eval(right)?;
                match operator {
                    Binary::And => Ok(if left.is_truthy() {
                        right.clone()
                    } else {
                        left.clone()
                    }),
                    Binary::Or => Ok(if left.is_truthy() {
                        left.clone()
                    } else {
                        right.clone()
                    }),
                    Binary::Add => add(&left, &right, *line),
                    Binary::Subtract => {
                        sub_int(&left, &right, *line).map(Value::Int)
                    }
                    Binary::Multiply => multiply(&left, &right, *line),
                    Binary::Divide => divide(&left, &right, *line, false).map(Value::Int),
                    Binary::FloorDiv => divide(&left, &right, *line, true).map(Value::Int),
                    Binary::Remainder => remainder(&left, &right, *line).map(Value::Int),
                    Binary::Power => power(&left, &right, *line).map(Value::Int),
                    Binary::Equal => Ok(Value::Bool(left.eq_values(&right))),
                    Binary::NotEqual => Ok(Value::Bool(!left.eq_values(&right))),
                    Binary::Less => compare(&left, &right, core::cmp::Ordering::Less, *line),
                    Binary::LessOrEqual => match compare(&left, &right, core::cmp::Ordering::Greater, *line)? {
                        Value::Bool(flag) => Ok(Value::Bool(!flag)),
                        other => Ok(other),
                    },
                    Binary::Greater => compare(&left, &right, core::cmp::Ordering::Greater, *line),
                    Binary::GreaterOrEqual => match compare(&left, &right, core::cmp::Ordering::Less, *line)? {
                        Value::Bool(flag) => Ok(Value::Bool(!flag)),
                        other => Ok(other),
                    },
                }
            }
            Expression::Call { name, arguments, line } => {
                let arguments: Result<Vec<Value>, Trouble> =
                    arguments.iter().map(|argument| self.eval(argument)).collect();
                let arguments = arguments?;
                match name.as_str() {
                    "print" => {
                        let line_text = arguments
                            .iter()
                            .map(Value::show)
                            .collect::<Vec<String>>()
                            .join(" ");
                        self.output.push(line_text);
                        Ok(Value::None)
                    }
                    "range" => builtin_range(&arguments, *line),
                    "len" => builtin_len(&arguments, *line),
                    _ => self.call_function(name, &arguments, *line),
                }
            }
            Expression::CallValue {
                base,
                arguments,
                line,
            } => {
                let base = self.eval(base)?;
                let arguments: Result<Vec<Value>, Trouble> =
                    arguments.iter().map(|argument| self.eval(argument)).collect();
                let arguments = arguments?;
                match base {
                    Value::Function {
                        parameters,
                        body,
                        line: function_line,
                        ..
                    } => self.call(&parameters, &body, function_line, &arguments, *line),
                    other => Err(Trouble::at(
                        *line,
                        alloc::format!("{} object is not callable", other.kind()),
                    )),
                }
            }
            Expression::List { elements, line: _ } => {
                let mut cells = Vec::new();
                for element in elements {
                    cells.push(self.eval(element)?);
                }
                Ok(Value::List(Rc::new(RefCell::new(cells))))
            }
            Expression::Dict { entries, line } => {
                let mut map = Vec::new();
                for (key, value) in entries {
                    let key = self.eval(key)?;
                    let Value::Str(key_text) = key else {
                        return Err(Trouble::at(
                            *line,
                            "dictionary keys must be strings",
                        ));
                    };
                    let value = self.eval(value)?;
                    map.push((key_text.as_ref().clone(), value));
                }
                Ok(Value::Dict(Rc::new(RefCell::new(map))))
            }
            Expression::Subscript { base, index, line } => {
                let base = self.eval(base)?;
                let index = self.eval(index)?;
                match base {
                    Value::List(cells) => {
                        let at = index_as_int(&index, *line)?;
                        let len = cells.borrow().len() as i64;
                        let at = normalize_index(at, len);
                        if at < 0 || at >= len {
                            return Err(Trouble::at(*line, "list index out of range"));
                        }
                        Ok(cells.borrow()[at as usize].clone())
                    }
                    Value::Dict(entries) => {
                        let Value::Str(key) = index else {
                            return Err(Trouble::at(
                                *line,
                                "dictionary keys must be strings",
                            ));
                        };
                        let entries = entries.borrow();
                        match entries.iter().find(|(existing, _)| existing == key.as_ref()) {
                            Some((_, value)) => Ok(value.clone()),
                            None => Err(Trouble::at(
                                *line,
                                alloc::format!("key '{}' not found", key),
                            )),
                        }
                    }
                    other => Err(Trouble::at(
                        *line,
                        alloc::format!("{} object is not subscriptable", other.kind()),
                    )),
                }
            }
        }
    }

    /// Call a user-defined function with the arguments it was given.
    fn call_function(
        &mut self,
        name: &str,
        arguments: &[Value],
        line: usize,
    ) -> Result<Value, Trouble> {
        let value = self.lookup(name)?;
        let Value::Function {
            parameters,
            body,
            line: function_line,
            ..
        } = value
        else {
            return Err(Trouble::at(
                line,
                alloc::format!("'{name}' is not a function"),
            ));
        };
        self.call(&parameters, &body, function_line, &arguments, line)
    }

    fn call(
        &mut self,
        parameters: &[String],
        body: &Program,
        function_line: usize,
        arguments: &[Value],
        line: usize,
    ) -> Result<Value, Trouble> {
        if arguments.len() != parameters.len() {
            return Err(Trouble::at(
                line,
                alloc::format!(
                    "function takes {} arguments but {} were given",
                    parameters.len(),
                    arguments.len()
                ),
            ));
        }
        if self.depth >= DEEPEST {
            return Err(Trouble::at(function_line, "maximum recursion depth exceeded"));
        }
        self.depth += 1;
        let mut frame = Frame { locals: Vec::new() };
        for (parameter, argument) in parameters.iter().zip(arguments) {
            frame
                .locals
                .push((parameter.clone(), argument.clone()));
        }
        self.frames.push(frame);

        let result = match self.block(body)? {
            Flow::Return(value) => value,
            Flow::Normal => Value::None,
            Flow::Break | Flow::Continue => {
                self.frames.pop();
                self.depth -= 1;
                return Err(Trouble::at(
                    line,
                    "break or continue outside loop",
                ));
            }
        };

        self.frames.pop();
        self.depth -= 1;
        Ok(result)
    }
}

/// The line a statement is on, for the step counter's error message.
fn line_of(statement: &Statement) -> usize {
    match statement {
        Statement::Expr { line, .. }
        | Statement::Assign { line, .. }
        | Statement::If { line, .. }
        | Statement::While { line, .. }
        | Statement::For { line, .. }
        | Statement::Function { line, .. }
        | Statement::Return { line, .. }
        | Statement::Pass { line, .. }
        | Statement::Break { line, .. }
        | Statement::Continue { line, .. } => *line,
    }
}

/// Add two values, Python-style: numbers, strings and lists of the same kind.
fn add(left: &Value, right: &Value, line: usize) -> Result<Value, Trouble> {
    match (left, right) {
        (Value::Int(left), Value::Int(right)) => left
            .checked_add(*right)
            .map(Value::Int)
            .ok_or_else(|| Trouble::at(line, "integer overflow")),
        (Value::Str(left), Value::Str(right)) => Ok(Value::string(
            alloc::format!("{left}{right}"),
        )),
        (Value::List(left), Value::List(right)) => {
            let mut cells = left.borrow().clone();
            cells.extend_from_slice(&right.borrow());
            Ok(Value::List(Rc::new(RefCell::new(cells))))
        }
        (left, right) => Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for +: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        )),
    }
}

/// Subtract two numbers.
fn sub_int(left: &Value, right: &Value, line: usize) -> Result<i64, Trouble> {
    match (left, right) {
        (Value::Int(left), Value::Int(right)) => left
            .checked_sub(*right)
            .ok_or_else(|| Trouble::at(line, "integer overflow")),
        _ => Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for -: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        )),
    }
}

/// Multiply two values, including `3 * "ha"` and `2 * [1]`.
fn multiply(left: &Value, right: &Value, line: usize) -> Result<Value, Trouble> {
    match (left, right) {
        (Value::Int(left), Value::Int(right)) => left
            .checked_mul(*right)
            .map(Value::Int)
            .ok_or_else(|| Trouble::at(line, "integer overflow")),
        (Value::Int(times), Value::Str(text)) => repeat_string(*times, text, line),
        (Value::Str(text), Value::Int(times)) => repeat_string(*times, text, line),
        (Value::Int(times), Value::List(cells)) => repeat_list(*times, &cells, line),
        (Value::List(cells), Value::Int(times)) => repeat_list(*times, &cells, line),
        (left, right) => Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for *: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        )),
    }
}

fn repeat_string(times: i64, text: &Rc<String>, line: usize) -> Result<Value, Trouble> {
    if times < 0 {
        return Ok(Value::string(""));
    }
    let times: usize = match times.try_into() {
        Ok(times) => times,
        Err(_) => return Err(Trouble::at(line, "integer overflow")),
    };
    let repeated: String = text.as_ref().repeat(times);
    Ok(Value::string(repeated))
}

fn repeat_list(times: i64, cells: &Rc<RefCell<Vec<Value>>>, line: usize) -> Result<Value, Trouble> {
    if times < 0 {
        return Ok(Value::List(Rc::new(RefCell::new(Vec::new()))));
    }
    let times: usize = match times.try_into() {
        Ok(times) => times,
        Err(_) => return Err(Trouble::at(line, "integer overflow")),
    };
    let cells = cells.borrow();
    let mut repeated = Vec::new();
    for _ in 0..times {
        repeated.extend_from_slice(&*cells);
    }
    Ok(Value::List(Rc::new(RefCell::new(repeated))))
}

/// Divide two numbers. `floor` decides: `//` rounds toward minus infinity,
/// `/` truncates toward zero.
fn divide(left: &Value, right: &Value, line: usize, floor: bool) -> Result<i64, Trouble> {
    let (Value::Int(left), Value::Int(right)) = (left, right) else {
        return Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for /: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        ));
    };
    if *right == 0 {
        return Err(Trouble::at(line, "division by zero"));
    }
    let quotient = left / right; // truncates toward zero
    if floor {
        let remainder = left % right;
        if remainder != 0 && (remainder < 0) != (*right < 0) {
            return Ok(quotient - 1);
        }
    }
    Ok(quotient)
}

/// The remainder of two numbers, with the sign of the divisor, like Python.
fn remainder(left: &Value, right: &Value, line: usize) -> Result<i64, Trouble> {
    let (Value::Int(left), Value::Int(right)) = (left, right) else {
        return Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for %: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        ));
    };
    if *right == 0 {
        return Err(Trouble::at(line, "division by zero"));
    }
    let mut result = left % right;
    if result != 0 && (result < 0) != (*right < 0) {
        result += right;
    }
    Ok(result)
}

/// `left` raised to the power of `right`. A negative exponent would need
/// floating point, which this system does not have.
fn power(left: &Value, right: &Value, line: usize) -> Result<i64, Trouble> {
    let (Value::Int(base), Value::Int(exponent)) = (left, right) else {
        return Err(Trouble::at(
            line,
            alloc::format!(
                "unsupported operand type(s) for **: '{}' and '{}'",
                left.kind(),
                right.kind()
            ),
        ));
    };
    if *exponent < 0 {
        return Err(Trouble::at(line, "negative exponent"));
    }
    let mut result = 1i64;
    let mut base = *base;
    let mut exponent = *exponent;
    while exponent > 0 {
        if exponent % 2 == 1 {
            result = result.checked_mul(base).ok_or_else(|| {
                Trouble::at(line, "integer overflow")
            })?;
        }
        exponent /= 2;
        if exponent > 0 {
            base = base.checked_mul(base).ok_or_else(|| Trouble::at(line, "integer overflow"))?;
        }
    }
    Ok(result)
}

/// An ordering comparison. Numbers compare with numbers, strings with
/// strings, and a boolean compares equal to the number it stands for.
fn compare(
    left: &Value,
    right: &Value,
    wanted: core::cmp::Ordering,
    line: usize,
) -> Result<Value, Trouble> {
    let order = match (left, right) {
        (Value::Int(left), Value::Int(right)) => left.cmp(right),
        (Value::Str(left), Value::Str(right)) => left.as_ref().cmp(right.as_ref()),
        (Value::Bool(left), Value::Int(right)) => (*left as i64).cmp(right),
        (Value::Int(left), Value::Bool(right)) => left.cmp(&(*right as i64)),
        (Value::Bool(left), Value::Bool(right)) => left.cmp(right),
        _ => {
            return Err(Trouble::at(
                line,
                alloc::format!(
                    "unsupported operand type(s) for comparison: '{}' and '{}'",
                    left.kind(),
                    right.kind()
                ),
            ))
        }
    };
    Ok(Value::Bool(order == wanted))
}

/// `range()` built into the language: one to three integers, and a list of
/// integers is what comes back.
fn builtin_range(arguments: &[Value], line: usize) -> Result<Value, Trouble> {
    let mut ints = Vec::new();
    for argument in arguments {
        let Value::Int(number) = argument else {
            return Err(Trouble::at(
                line,
                "range() arguments must be integers",
            ));
        };
        ints.push(*number);
    }
    let (start, stop, step) = match ints.as_slice() {
        [stop] => (0, *stop, 1),
        [start, stop] => (*start, *stop, 1),
        [start, stop, step] => (*start, *stop, *step),
        _ => {
            return Err(Trouble::at(
                line,
                "range() takes 1 to 3 arguments",
            ))
        }
    };
    if step == 0 {
        return Err(Trouble::at(line, "range() step must not be zero"));
    }
    let mut cells = Vec::new();
    let mut at = start;
    if step > 0 {
        while at < stop {
            cells.push(Value::Int(at));
            at = at.checked_add(step).ok_or_else(|| Trouble::at(line, "integer overflow"))?;
        }
    } else {
        while at > stop {
            cells.push(Value::Int(at));
            at = at.checked_sub(-step).ok_or_else(|| Trouble::at(line, "integer overflow"))?;
        }
    }
    Ok(Value::List(Rc::new(RefCell::new(cells))))
}

/// `len()`: how long a string, a list or a dictionary is.
fn builtin_len(arguments: &[Value], line: usize) -> Result<Value, Trouble> {
    let [argument] = arguments else {
        return Err(Trouble::at(
            line,
            "len() takes exactly one argument",
        ));
    };
    let size = match argument {
        Value::Str(text) => text.as_ref().chars().count() as i64,
        Value::List(cells) => cells.borrow().len() as i64,
        Value::Dict(entries) => entries.borrow().len() as i64,
        other => {
            return Err(Trouble::at(
                line,
                alloc::format!("object of type '{}' has no len()", other.kind()),
            ))
        }
    };
    Ok(Value::Int(size))
}

/// Turn an index into a usable one: a negative index counts from the end.
fn index_as_int(index: &Value, line: usize) -> Result<i64, Trouble> {
    let Value::Int(at) = index else {
        return Err(Trouble::at(
            line,
            "list indices must be integers",
        ));
    };
    Ok(*at)
}

/// Normalize a possibly negative index against a length.
fn normalize_index(at: i64, len: i64) -> i64 {
    if at < 0 {
        at + len
    } else {
        at
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString as _;

    fn run(source: &str) -> Result<Vec<String>, Trouble> {
        crate::run(source)
    }

    fn check(source: &str, expected: &[&str]) {
        let got = run(source).unwrap_or_else(|trouble| {
            panic!("program failed: {trouble}");
        });
        let wanted: Vec<String> = expected.iter().map(|line| (*line).to_string()).collect();
        assert_eq!(got, wanted);
    }

    #[test]
    fn print_shows_what_it_is_given() {
        check(r#"print("hello")"#, &["hello"]);
        check("print(1 + 2)", &["3"]);
        check("print()", &[""]);
    }

    #[test]
    fn variables_and_assignment() {
        check("x = 1\nx = x + 1\nprint(x)", &["2"]);
        check("x = 1\ny = x\nprint(y)", &["1"]);
        check("name = \"ada\"\nprint(name)", &["ada"]);
    }

    #[test]
    fn an_undefined_name_is_refused() {
        let trouble = run("print(x)").expect_err("x is not defined");
        assert_eq!(trouble.line, 1);
        assert!(trouble.what.contains("is not defined"));
    }

    #[test]
    fn arithmetic_precedence() {
        check("print(1 + 2 * 3)", &["7"]);
        check("print((1 + 2) * 3)", &["9"]);
        check("print(-2 ** 2)", &["-4"]);
        check("print(2 ** 3 ** 2)", &["512"]);
        check("print(7 // 3)", &["2"]);
        check("print(-7 // 3)", &["-3"]);
        check("print(-7 % 3)", &["2"]);
    }

    #[test]
    fn comparisons_and_conditionals() {
        check("print(1 < 2)", &["true"]);
        check("print(2 < 1)", &["false"]);
        check(
            "x = 1\nif x == 1:\n    print(\"yes\")\nelse:\n    print(\"no\")",
            &["yes"],
        );
        check(
            "x = 0\nif x == 1:\n    print(\"one\")\nelif x == 0:\n    print(\"zero\")\nelse:\n    print(\"other\")",
            &["zero"],
        );
    }

    #[test]
    fn while_and_for_loops() {
        check(
            "total = 0\ni = 0\nwhile i < 5:\n    total = total + i\n    i = i + 1\nprint(total)",
            &["10"],
        );
        check(
            "total = 0\nfor i in range(5):\n    total = total + i\nprint(total)",
            &["10"],
        );
        check(
            "total = 0\nfor i in [1, 2, 3]:\n    total = total + i\nprint(total)",
            &["6"],
        );
    }

    #[test]
    fn functions_and_return() {
        check("def f(x):\n    return x + 1\nprint(f(5))", &["6"]);
        check("def f():\n    return\nprint(f())", &["None"]);
        check("def f(x, y):\n    return x * y\nprint(f(3, 7))", &["21"]);
    }

    #[test]
    fn lists_and_dicts_with_indexing() {
        check("a = [1, 2, 3]\nprint(a[0])\na[1] = 9\nprint(a[1])", &["1", "9"]);
        check(
            "d = {\"one\": 1}\nprint(d[\"one\"])\nd[\"two\"] = 2\nprint(d[\"two\"])",
            &["1", "2"],
        );
        check("print([])\nprint({})", &["[]", "{}"]);
        check("a = [1, 2]\nprint(a[-1])", &["2"]);
    }

    #[test]
    fn strings_concatenate_and_compare() {
        check("print(\"a\" + \"b\")", &["ab"]);
        check("print(3 * \"ha\")", &["hahaha"]);
        check("print(\"z\" < \"a\")", &["false"]);
    }

    #[test]
    fn truthiness_is_python_like() {
        check("print(0)\nprint([])\nprint({})\nprint(None)", &["0", "[]", "{}", "None"]);
        check("if []:\n    print(\"true\")\nelse:\n    print(\"false\")", &["false"]);
    }

    #[test]
    fn errors_carry_line_numbers() {
        let trouble = run("x = 1\ny = undefined").expect_err("undefined name");
        assert_eq!(trouble.line, 2);
        let trouble = run("print(1 / 0)").expect_err("division by zero");
        assert_eq!(trouble.line, 1);
        let trouble = run("print(1 + \"x\")").expect_err("unsupported operand");
        assert_eq!(trouble.line, 1);
    }

    #[test]
    fn loops_must_end() {
        let trouble = run("while True:\n    pass").expect_err("too long");
        assert!(trouble.what.contains("too long"));
    }

    #[test]
    fn break_and_continue() {
        check(
            "total = 0\nfor i in range(10):\n    if i == 5:\n        break\n    total = total + i\nprint(total)",
            &["10"],
        );
        check(
            "total = 0\nfor i in range(5):\n    if i == 2:\n        continue\n    total = total + i\nprint(total)",
            &["8"],
        );
    }
}
