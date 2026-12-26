//! A tree to actions.
//!
//! Direct evaluation: walk the tree and act, with a stack of scopes and a
//! step bound so a stray loop cannot wedgie the machine.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString as _};
use alloc::vec;
use alloc::vec::Vec;

use crate::lexer::Token;
use crate::parser::{Expression, Program, Statement, Target};
use crate::value::{add, subtract, multiply, divide, remainder, compare, Value};
use crate::Trouble;

use core::cmp::Ordering;

/// How deep calls may nest, and how many expressions a script may evaluate.
///
/// Both are honest limits: a script that passes them is a script that meant to
/// run forever, and this system stops it rather than guessing.
const DEEPEST: usize = 256;
const MOST_STEPS: u64 = 10_000_000;

/// What a block of statements leaves behind.
#[derive(Debug, Clone)]
enum Flow {
    Normal,
    Return(Value),
    Break,
    Continue,
}

/// A function written in this script.
struct Function {
    parameters: Vec<String>,
    body: Program,
    line: usize,
}

/// A variable binding in a scope. `is_const` tracks whether the binding was
/// declared with `const` (which forbids reassignment).
struct Binding {
    value: Value,
    is_const: bool,
}

pub struct Interpreter<'a> {
    /// One scope per block or call, innermost last. Each entry maps a name to
    /// its value and whether it is a `const` binding.
    scopes: Vec<BTreeMap<String, Binding>>,
    /// Function declarations, collected before anything runs so forward
    /// references work.
    functions: BTreeMap<String, Function>,
    /// Every line the script prints, in order.
    output: Vec<String>,
    /// Where every printed line also goes, on this machine or in a test.
    console: &'a dyn Fn(&str),
    depth: usize,
    steps: u64,
}

impl<'a> Interpreter<'a> {
    pub fn new(console: &'a dyn Fn(&str)) -> Self {
        let mut console_obj = BTreeMap::new();
        console_obj.insert(
            "log".to_string(),
            Value::Builtin(crate::value::console_log),
        );
        console_obj.insert(
            "alert".to_string(),
            Value::Builtin(crate::value::console_alert),
        );

        let mut document = BTreeMap::new();
        document.insert("title".to_string(), Value::Str(Rc::new(String::new())));
        document.insert(
            "write".to_string(),
            Value::Builtin(crate::value::document_write),
        );

        let mut globals = BTreeMap::new();
        globals.insert(
            "console".to_string(),
            Binding {
                value: Value::Object(console_obj),
                is_const: false,
            },
        );
        globals.insert(
            "document".to_string(),
            Binding {
                value: Value::Object(document),
                is_const: false,
            },
        );
        // `alert` is also available as a bare global function.
        globals.insert(
            "alert".to_string(),
            Binding {
                value: Value::Builtin(crate::value::console_alert),
                is_const: false,
            },
        );

        Self {
            scopes: vec![globals],
            functions: BTreeMap::new(),
            output: Vec::new(),
            console,
            depth: 0,
            steps: 0,
        }
    }

    /// Run a whole program. Function declarations are hoisted: they are
    /// collected first, so a call may name a function defined later.
    pub fn run(&mut self, program: &Program) -> Result<(), Trouble> {
        for statement in program {
            if let Statement::Function {
                name,
                parameters,
                body,
                line,
            } = statement
            {
                let function_value = Value::Function {
                    parameters: parameters.clone(),
                    body: body.clone(),
                    line: *line,
                };
                self.functions.insert(
                    name.clone(),
                    Function {
                        parameters: parameters.clone(),
                        body: body.clone(),
                        line: *line,
                    },
                );
                self.scopes
                    .last_mut()
                    .expect("there is always a scope")
                    .insert(name.clone(), Binding { value: function_value, is_const: false });
            }
        }
        match self.execute_program(program)? {
            Flow::Normal => Ok(()),
            Flow::Return(_) => Err(Trouble::at(0, "return outside a function")),
            Flow::Break => Err(Trouble::at(0, "break outside a loop")),
            Flow::Continue => Err(Trouble::at(0, "continue outside a loop")),
        }
    }

    fn execute_program(&mut self, program: &Program) -> Result<Flow, Trouble> {
        for statement in program {
            match self.execute(statement)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    fn output_line(&mut self, text: &str) {
        self.output.push(text.to_string());
        (self.console)(text);
    }

    /// Everything printed so far, handed to the caller.
    pub fn take_output(&mut self) -> Vec<String> {
        core::mem::take(&mut self.output)
    }

    fn execute(&mut self, statement: &Statement) -> Result<Flow, Trouble> {
        match statement {
            Statement::VarDecl {
                kind,
                name,
                value,
                line,
            } => {
                let value = match value {
                    Some(expr) => self.evaluate(expr)?,
                    None => Value::Null,
                };
                self.scopes
                    .last_mut()
                    .expect("there is always a scope")
                    .insert(
                        name.clone(),
                        Binding {
                            value,
                            is_const: matches!(kind, Token::Const),
                        },
                    );
                Ok(Flow::Normal)
            }
            Statement::Assign {
                target,
                value,
                line,
            } => {
                let value = self.evaluate(value)?;
                match target {
                    Target::Name(name) => {
                        let scope = self
                            .scopes
                            .iter_mut()
                            .rev()
                            .find(|scope| scope.contains_key(name));
                        match scope {
                            Some(scope) => {
                                let binding = scope.get_mut(name).expect("binding exists");
                                if binding.is_const {
                                    return Err(Trouble::at(
                                        *line,
                                        format!("cannot assign to constant variable {name}"),
                                    ));
                                }
                                binding.value = value;
                            }
                            None => {
                                return Err(Trouble::at(
                                    *line,
                                    format!("{name} is not declared; did you mean `let`?"),
                                ))
                            }
                        }
                    }
                    Target::Member {
                        object,
                        property,
                        line,
                    } => {
                        // オブジェクトが単純な変数名なら、スコープ内のバインディングを
                        // 直接変更する（Value::Object はコピーされるため、コピーへの
                        // 書き込みは元に反映されない）。
                        if let Expression::Name(obj_name, _) = object.as_ref() {
                            let scope = self
                                .scopes
                                .iter_mut()
                                .rev()
                                .find(|s| s.contains_key(obj_name));
                            if let Some(scope) = scope {
                                let binding = scope.get_mut(obj_name).expect("binding exists");
                                if let Value::Object(ref mut map) = binding.value {
                                    map.insert(property.clone(), value);
                                    return Ok(Flow::Normal);
                                }
                            }
                            return Err(Trouble::at(
                                *line,
                                "cannot set a property on that".to_string(),
                            ));
                        }
                        let object = self.evaluate(object)?;
                        match object {
                            Value::Object(mut map) => {
                                map.insert(property.clone(), value);
                            }
                            _ => {
                                return Err(Trouble::at(
                                    *line,
                                    "cannot set a property on that".to_string(),
                                ))
                            }
                        }
                    }
                }
                Ok(Flow::Normal)
            }
            Statement::Expr { expression, .. } => {
                self.evaluate(expression)?;
                Ok(Flow::Normal)
            }
            Statement::If {
                condition,
                then,
                otherwise,
                ..
            } => {
                if self.evaluate(condition)?.is_truthy() {
                    self.execute_program(then)
                } else if let Some(otherwise) = otherwise {
                    self.execute_program(otherwise)
                } else {
                    Ok(Flow::Normal)
                }
            }
            Statement::While {
                condition,
                body,
                ..
            } => {
                loop {
                    if !self.evaluate(condition)?.is_truthy() {
                        break;
                    }
                    match self.execute_program(body)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        Flow::Continue => {}
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal)
            }
            Statement::For {
                init,
                condition,
                update,
                body,
                ..
            } => {
                if let Some(init) = init {
                    self.execute(init)?;
                }
                loop {
                    let keep = match condition {
                        Some(cond) => self.evaluate(cond)?.is_truthy(),
                        None => true,
                    };
                    if !keep {
                        break;
                    }
                    match self.execute_program(body)? {
                        Flow::Normal => {}
                        Flow::Break => break,
                        Flow::Continue => {}
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                    if let Some(update) = update {
                        self.execute(update)?;
                    }
                }
                Ok(Flow::Normal)
            }
            Statement::Function { .. } => Ok(Flow::Normal),
            Statement::Return { value, line } => {
                let value = match value {
                    Some(expr) => self.evaluate(expr)?,
                    None => Value::Null,
                };
                Ok(Flow::Return(value))
            }
            Statement::Break { .. } => Ok(Flow::Break),
            Statement::Continue { .. } => Ok(Flow::Continue),
            Statement::Block { body, .. } => {
                self.scopes.push(BTreeMap::new());
                let result = self.execute_program(body);
                self.scopes.pop();
                result
            }
        }
    }

    fn evaluate(&mut self, expression: &Expression) -> Result<Value, Trouble> {
        self.steps += 1;
        if self.steps > MOST_STEPS {
            return Err(Trouble::at(
                expression.line(),
                "this script ran too long",
            ));
        }
        match expression {
            Expression::Number(value, _) => Ok(Value::Number(*value)),
            Expression::Str(text, _) => Ok(Value::Str(Rc::new(text.clone()))),
            Expression::Bool(value, _) => Ok(Value::Bool(*value)),
            Expression::Null(_) => Ok(Value::Null),
            Expression::Name(name, line) => self.lookup(name, *line),
            Expression::Unary { operator, of, line } => {
                let value = self.evaluate(of)?;
                match operator {
                    crate::parser::Unary::Negate => match value {
                        Value::Number(n) => Ok(Value::Number(-n)),
                        _ => Err(Trouble::at(
                            *line,
                            "cannot negate that".to_string(),
                        )),
                    },
                    crate::parser::Unary::Not => Ok(Value::Bool(!value.is_truthy())),
                }
            }
            Expression::Binary {
                operator,
                left,
                right,
                line,
            } => self.eval_binary(operator, left, right, *line),
            Expression::Call {
                callee,
                arguments,
                line,
            } => self.eval_call(callee, arguments, *line),
            Expression::Member {
                object,
                property,
                line,
            } => {
                let object = self.evaluate(object)?;
                match object {
                    Value::Object(map) => match map.get(property) {
                        Some(value) => Ok(value.clone()),
                        None => Err(Trouble::at(
                            *line,
                            format!("no property named {property}"),
                        )),
                    },
                    _ => Err(Trouble::at(
                        *line,
                        "cannot read a property of that".to_string(),
                    )),
                }
            }
        }
    }

    fn lookup(&self, name: &str, line: usize) -> Result<Value, Trouble> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Ok(binding.value.clone());
            }
        }
        Err(Trouble::at(line, format!("{name} is not defined")))
    }

    fn eval_binary(
        &mut self,
        operator: &crate::parser::Binary,
        left: &Expression,
        right: &Expression,
        line: usize,
    ) -> Result<Value, Trouble> {
        match operator {
            crate::parser::Binary::And => {
                let left = self.evaluate(left)?;
                if left.is_truthy() {
                    self.evaluate(right)
                } else {
                    Ok(left)
                }
            }
            crate::parser::Binary::Or => {
                let left = self.evaluate(left)?;
                if left.is_truthy() {
                    Ok(left)
                } else {
                    self.evaluate(right)
                }
            }
            crate::parser::Binary::Equal => Ok(Value::Bool(
                self.evaluate(left)?.eq(&self.evaluate(right)?),
            )),
            crate::parser::Binary::NotEqual => Ok(Value::Bool(
                !self.evaluate(left)?.eq(&self.evaluate(right)?),
            )),
            crate::parser::Binary::Less => self.compare_values(left, right, line, |a, b| {
                Ok(Value::Bool(compare(a, b)? == Ordering::Less))
            }),
            crate::parser::Binary::LessOrEqual => self.compare_values(left, right, line, |a, b| {
                Ok(Value::Bool(compare(a, b)? != Ordering::Greater))
            }),
            crate::parser::Binary::Greater => self.compare_values(left, right, line, |a, b| {
                Ok(Value::Bool(compare(a, b)? == Ordering::Greater))
            }),
            crate::parser::Binary::GreaterOrEqual => self.compare_values(left, right, line, |a, b| {
                Ok(Value::Bool(compare(a, b)? != Ordering::Less))
            }),
            crate::parser::Binary::Add => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                add(&left, &right).map_err(|what| Trouble::at(line, what))
            }
            crate::parser::Binary::Subtract => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                subtract(&left, &right).map_err(|what| Trouble::at(line, what))
            }
            crate::parser::Binary::Multiply => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                multiply(&left, &right).map_err(|what| Trouble::at(line, what))
            }
            crate::parser::Binary::Divide => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                divide(&left, &right).map_err(|what| Trouble::at(line, what))
            }
            crate::parser::Binary::Remainder => {
                let left = self.evaluate(left)?;
                let right = self.evaluate(right)?;
                remainder(&left, &right).map_err(|what| Trouble::at(line, what))
            }
        }
    }

    fn compare_values(
        &mut self,
        left: &Expression,
        right: &Expression,
        line: usize,
        order: fn(&Value, &Value) -> Result<Value, String>,
    ) -> Result<Value, Trouble> {
        let left = self.evaluate(left)?;
        let right = self.evaluate(right)?;
        order(&left, &right).map_err(|what| Trouble::at(line, what))
    }

    fn eval_call(
        &mut self,
        callee: &Expression,
        arguments: &[Expression],
        line: usize,
    ) -> Result<Value, Trouble> {
        // Special forms: bare alert(...), console.log(...), console.alert(...),
        // document.write(...).
        if let Expression::Name(name, _) = callee {
            if name == "alert" {
                let joined = self.join_arguments(arguments)?;
                self.output_line(&format!("Alert: {joined}"));
                return Ok(Value::Null);
            }
        }
        if let Expression::Member { object, property, .. } = callee {
            if let Expression::Name(name, _) = object.as_ref() {
                let joined = self.join_arguments(arguments)?;
                match (name.as_str(), property.as_str()) {
                    ("console", "log") => {
                        self.output_line(&joined);
                        return Ok(Value::Null);
                    }
                    ("console", "alert") => {
                        self.output_line(&format!("Alert: {joined}"));
                        return Ok(Value::Null);
                    }
                    ("document", "write") => {
                        self.output_line(&joined);
                        return Ok(Value::Null);
                    }
                    _ => {}
                }
            }
        }

        let function = self.evaluate(callee)?;
        let mut args = Vec::new();
        for argument in arguments {
            args.push(self.evaluate(argument)?);
        }
        match function {
            Value::Builtin(call) => call(&args).map_err(|what| Trouble::at(line, what)),
            Value::Function {
                parameters,
                body,
                line: function_line,
            } => {
                if args.len() != parameters.len() {
                    return Err(Trouble::at(
                        line,
                        format!(
                            "that function wants {} arguments, got {}",
                            parameters.len(),
                            args.len()
                        ),
                    ));
                }
                if self.depth >= DEEPEST {
                    return Err(Trouble::at(
                        function_line,
                        "this script is nested too deeply",
                    ));
                }
                let mut scope = BTreeMap::new();
                for (parameter, argument) in parameters.iter().zip(args) {
                    scope.insert(
                        parameter.clone(),
                        Binding {
                            value: argument,
                            is_const: false,
                        },
                    );
                }
                self.scopes.push(scope);
                self.depth += 1;
                let result = self.execute_program(&body);
                self.depth -= 1;
                self.scopes.pop();
                match result? {
                    Flow::Return(value) => Ok(value),
                    Flow::Normal => Ok(Value::Null),
                    Flow::Break | Flow::Continue => Err(Trouble::at(
                        line,
                        "break or continue outside a loop".to_string(),
                    )),
                }
            }
            _ => Err(Trouble::at(line, "that is not a function".to_string())),
        }
    }

    /// Evaluate every argument and join what they show with spaces.
    fn join_arguments(&mut self, arguments: &[Expression]) -> Result<String, Trouble> {
        let mut parts = Vec::new();
        for argument in arguments {
            parts.push(self.evaluate(argument)?.show());
        }
        Ok(parts.join(" "))
    }
}
