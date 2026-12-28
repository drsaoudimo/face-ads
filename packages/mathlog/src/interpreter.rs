use crate::ast::{BinaryOp, Expr, Function, Literal, Program, Stmt, UnaryOp};
use crate::error::{MathlogError, Result};
use crate::span::Span;
use crate::value::{coerce_like, coerce_to_type, Value};
use std::cmp::Ordering;
use std::collections::HashMap;

const MAX_STEPS: usize = 10_000_000;

#[derive(Clone, Debug)]
struct Binding {
    value: Value,
    mutable: bool,
}

#[derive(Clone, Debug)]
enum Flow {
    Normal(Value),
    Return(Value),
    Break,
    Continue,
}

/// A small tree-walking bootstrap interpreter.
///
/// It is deliberately not presented as the native Mathlog compiler. The
/// interpreter gives the grammar and semantics a executable reference while
/// MIR/LLVM and self-hosting are designed.
pub struct Interpreter {
    functions: HashMap<String, Function>,
    scopes: Vec<HashMap<String, Binding>>,
    output: String,
    steps: usize,
}

impl Default for Interpreter {
    fn default() -> Self {
        Self::new()
    }
}

impl Interpreter {
    pub fn new() -> Self {
        Self {
            functions: HashMap::new(),
            scopes: vec![HashMap::new()],
            output: String::new(),
            steps: 0,
        }
    }

    pub fn output(&self) -> &str {
        &self.output
    }

    pub fn take_output(&mut self) -> String {
        std::mem::take(&mut self.output)
    }

    /// Execute a complete program and invoke `main` when it is defined.
    pub fn execute_program(&mut self, program: &Program) -> Result<Value> {
        self.execute(program, true)
    }

    /// Execute declarations/statements without implicitly invoking `main`.
    /// This is used by the REPL so definitions remain available between lines.
    pub fn execute_repl(&mut self, program: &Program) -> Result<Value> {
        self.execute(program, false)
    }

    fn execute(&mut self, program: &Program, call_main: bool) -> Result<Value> {
        self.steps = 0;
        self.register_functions(&program.statements)?;
        let mut last = Value::Nil;
        for statement in &program.statements {
            if matches!(statement, Stmt::Function(_)) {
                continue;
            }
            match self.exec_statement(statement)? {
                Flow::Normal(value) => last = value,
                Flow::Return(_) => {
                    return Err(MathlogError::at(
                        "'return' is only valid inside a function",
                        statement.span(),
                    ))
                }
                Flow::Break => {
                    return Err(MathlogError::at(
                        "'break' is only valid inside a loop",
                        statement.span(),
                    ))
                }
                Flow::Continue => {
                    return Err(MathlogError::at(
                        "'continue' is only valid inside a loop",
                        statement.span(),
                    ))
                }
            }
        }
        if call_main && self.functions.contains_key("main") {
            return self.call_function("main", Vec::new());
        }
        Ok(last)
    }

    fn register_functions(&mut self, statements: &[Stmt]) -> Result<()> {
        for statement in statements {
            if let Stmt::Function(function) = statement {
                if self.functions.contains_key(&function.name) {
                    return Err(MathlogError::at(
                        format!("function '{}' is already defined", function.name),
                        function.span,
                    ));
                }
                self.functions.insert(function.name.clone(), function.clone());
            }
        }
        Ok(())
    }

    fn exec_statement(&mut self, statement: &Stmt) -> Result<Flow> {
        self.tick(statement.span())?;
        match statement {
            Stmt::Let {
                name,
                name_span,
                ty,
                mutable,
                value,
                ..
            } => {
                let value = self.eval_expr(value)?;
                let value = match ty {
                    Some(ty) => coerce_to_type(value, ty)
                        .map_err(|error| error.located(*name_span))?,
                    None => value,
                };
                self.define(name, value, *mutable, *name_span)?;
                Ok(Flow::Normal(Value::Nil))
            }
            Stmt::Expr(expression) => Ok(Flow::Normal(self.eval_expr(expression)?)),
            Stmt::Function(function) => Err(MathlogError::at(
                "function declarations are only allowed at module scope",
                function.span,
            )),
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => {
                let condition_span = condition.span();
                let condition = self.eval_expr(condition)?;
                if expect_bool(&condition, condition_span)? {
                    self.exec_block(then_branch)
                } else if let Some(else_branch) = else_branch {
                    self.exec_block(else_branch)
                } else {
                    Ok(Flow::Normal(Value::Nil))
                }
            }
            Stmt::While {
                condition, body, ..
            } => {
                let mut last = Value::Nil;
                loop {
                    self.tick(statement.span())?;
                    let condition_value = self.eval_expr(condition)?;
                    if !expect_bool(&condition_value, condition.span())? {
                        break;
                    }
                    match self.exec_block(body)? {
                        Flow::Normal(value) => last = value,
                        Flow::Continue => continue,
                        Flow::Break => break,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal(last))
            }
            Stmt::For {
                var,
                start,
                end,
                inclusive,
                body,
                ..
            } => {
                let start_value = self.eval_expr(start)?;
                let end_value = self.eval_expr(end)?;
                let to_i64 = |value: Value, span: Span| -> Result<i64> {
                    match value {
                        Value::I64(v) => Ok(v),
                        Value::I32(v) => Ok(v as i64),
                        Value::U8(v) => Ok(v as i64),
                        _ => Err(MathlogError::at("for-loop bounds must be integers", span)),
                    }
                };
                let start_i = to_i64(start_value, start.span())?;
                let end_i = to_i64(end_value, end.span())?;
                let limit = if *inclusive { end_i } else { end_i - 1 };
                let mut counter = start_i;
                let mut last = Value::Nil;
                while counter <= limit {
                    self.tick(statement.span())?;
                    self.scopes.push(HashMap::new());
                    self.define(var, Value::I64(counter), false, statement.span())?;
                    let flow = self.exec_block(body)?;
                    self.scopes.pop();
                    match flow {
                        Flow::Normal(value) => last = value,
                        Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                    counter += 1;
                }
                Ok(Flow::Normal(last))
            }
            Stmt::Foreach {
                var,
                array,
                body,
                ..
            } => {
                let array_value = self.eval_expr(array)?;
                let items = match array_value {
                    Value::Array(values) => values,
                    _ => return Err(MathlogError::at("foreach iterates an array", array.span())),
                };
                let mut last = Value::Nil;
                for index in 0..items.len() {
                    self.tick(statement.span())?;
                    self.scopes.push(HashMap::new());
                    self.define(var, items[index].clone(), false, statement.span())?;
                    let flow = self.exec_block(body)?;
                    self.scopes.pop();
                    match flow {
                        Flow::Normal(value) => last = value,
                        Flow::Continue => {}
                        Flow::Break => break,
                        Flow::Return(value) => return Ok(Flow::Return(value)),
                    }
                }
                Ok(Flow::Normal(last))
            }
            Stmt::Return { value, span } => {
                let value = match value {
                    Some(expression) => self.eval_expr(expression)?,
                    None => Value::Nil,
                };
                let _ = span;
                Ok(Flow::Return(value))
            }
            Stmt::Break { .. } => Ok(Flow::Break),
            Stmt::Continue { .. } => Ok(Flow::Continue),
        }
    }

    fn exec_block(&mut self, statements: &[Stmt]) -> Result<Flow> {
        self.scopes.push(HashMap::new());
        let result = (|| {
            let mut last = Value::Nil;
            for statement in statements {
                match self.exec_statement(statement)? {
                    Flow::Normal(value) => last = value,
                    other => return Ok(other),
                }
            }
            Ok(Flow::Normal(last))
        })();
        self.scopes.pop();
        result
    }

    fn eval_expr(&mut self, expression: &Expr) -> Result<Value> {
        self.tick(expression.span())?;
        match expression {
            Expr::Literal { value, .. } => Ok(match value {
                Literal::Integer(value) => {
                    // Unsuffixed integer literals default to i32 when they
                    // fit, and to i64 otherwise. Annotations can explicitly
                    // widen them at bindings and parameters.
                    match i32::try_from(*value) {
                        Ok(value) => Value::I32(value),
                        Err(_) => Value::I64(*value),
                    }
                }
                Literal::Float(value) => Value::F64(*value),
                Literal::Bool(value) => Value::Bool(*value),
                Literal::String(value) => Value::String(value.clone()),
            }),
            Expr::Variable { name, span } => self.get_variable(name, *span),
            Expr::Array { elements, .. } => {
                let mut values = Vec::with_capacity(elements.len());
                for element in elements {
                    values.push(self.eval_expr(element)?);
                }
                Ok(Value::Array(values))
            }
            Expr::Unary { op, expr, span } => {
                let value = self.eval_expr(expr)?;
                eval_unary(*op, value).map_err(|error| error.located(*span))
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => self.eval_binary(*op, left, right).map_err(|error| error.located(*span)),
            Expr::Call { callee, args, span } => self
                .eval_call(callee, args)
                .map_err(|error| error.located(*span)),
            Expr::Index {
                target,
                index,
                span,
            } => {
                let target = self.eval_expr(target)?;
                let index = self.eval_expr(index)?;
                eval_index(target, index).map_err(|error| error.located(*span))
            }
            Expr::Assign {
                target, value, span, ..
            } => self
                .eval_assignment(target, value)
                .map_err(|error| error.located(*span)),
        }
    }

    fn eval_binary(
        &mut self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<Value> {
        // Logical operators are short-circuiting and require booleans.
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            let left_value = self.eval_expr(left)?;
            let left_bool = expect_bool(&left_value, left.span())?;
            if op == BinaryOp::And && !left_bool {
                return Ok(Value::Bool(false));
            }
            if op == BinaryOp::Or && left_bool {
                return Ok(Value::Bool(true));
            }
            let right_value = self.eval_expr(right)?;
            let right_bool = expect_bool(&right_value, right.span())?;
            return Ok(Value::Bool(if op == BinaryOp::And {
                left_bool && right_bool
            } else {
                left_bool || right_bool
            }));
        }

        // All other operands are evaluated from left to right.
        let left_value = self.eval_expr(left)?;
        let right_value = self.eval_expr(right)?;
        eval_binary_values(op, left_value, right_value)
    }

    fn eval_call(&mut self, callee: &Expr, args: &[Expr]) -> Result<Value> {
        let Expr::Variable { name, span } = callee else {
            return Err(MathlogError::at(
                "only named functions can be called in the bootstrap interpreter",
                callee.span(),
            ));
        };
        let mut values = Vec::with_capacity(args.len());
        for argument in args {
            values.push(self.eval_expr(argument)?);
        }
        match name.as_str() {
            "print" | "print_raw" => {
                if values.len() != 1 {
                    return Err(MathlogError::at(
                        format!("'{name}' expects exactly one argument"),
                        *span,
                    ));
                }
                self.output.push_str(&values[0].display_string());
                if name == "print" {
                    self.output.push('\n');
                }
                Ok(Value::Nil)
            }
            "len" => {
                if values.len() != 1 {
                    return Err(MathlogError::at(
                        "'len' expects exactly one argument",
                        *span,
                    ));
                }
                let length = match &values[0] {
                    Value::Array(values) => values.len(),
                    Value::String(value) => value.chars().count(),
                    other => {
                        return Err(MathlogError::at(
                            format!("'len' does not support {}", other.type_name()),
                            *span,
                        ))
                    }
                };
                Ok(Value::I64(length as i64))
            }
            _ => self.call_function(name, values),
        }
    }

    fn call_function(&mut self, name: &str, args: Vec<Value>) -> Result<Value> {
        let function = self.functions.get(name).cloned().ok_or_else(|| {
            MathlogError::new(format!("undefined function '{name}'"))
        })?;
        if args.len() != function.params.len() {
            return Err(MathlogError::at(
                format!(
                    "function '{}' expects {} arguments, got {}",
                    name,
                    function.params.len(),
                    args.len()
                ),
                function.span,
            ));
        }

        let mut bindings = HashMap::new();
        for (param, value) in function.params.iter().zip(args) {
            let value = coerce_to_type(value, &param.ty)
                .map_err(|error| error.located(param.span))?;
            if bindings.contains_key(&param.name) {
                return Err(MathlogError::at(
                    format!("duplicate parameter '{}'", param.name),
                    param.span,
                ));
            }
            bindings.insert(
                param.name.clone(),
                Binding {
                    value,
                    mutable: false,
                },
            );
        }

        self.scopes.push(bindings);
        let result = self.exec_block(&function.body);
        self.scopes.pop();
        let flow = result?;
        match flow {
            Flow::Return(value) => {
                if let Some(return_type) = function.return_type {
                    coerce_to_type(value, &return_type)
                        .map_err(|error| error.located(function.span))
                } else {
                    Ok(value)
                }
            }
            Flow::Normal(_) => {
                if function.return_type.is_some() {
                    Err(MathlogError::at(
                        format!("function '{}' must return a value", name),
                        function.span,
                    ))
                } else {
                    Ok(Value::Nil)
                }
            }
            Flow::Break | Flow::Continue => Err(MathlogError::at(
                "loop control escaped a function body",
                function.span,
            )),
        }
    }

    fn eval_assignment(&mut self, target: &Expr, value: &Expr) -> Result<Value> {
        let Expr::Variable { name, span } = target else {
            return Err(MathlogError::at(
                "only variable assignment is implemented in this bootstrap; index assignment is pending",
                target.span(),
            ));
        };
        let value = self.eval_expr(value)?;
        self.assign_variable(name, value, *span)
    }

    fn define(
        &mut self,
        name: &str,
        value: Value,
        mutable: bool,
        span: Span,
    ) -> Result<()> {
        let scope = self.scopes.last_mut().expect("a root scope always exists");
        if scope.contains_key(name) {
            return Err(MathlogError::at(
                format!("variable '{name}' is already defined in this scope"),
                span,
            ));
        }
        scope.insert(
            name.to_string(),
            Binding {
                value,
                mutable,
            },
        );
        Ok(())
    }

    fn get_variable(&self, name: &str, span: Span) -> Result<Value> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Ok(binding.value.clone());
            }
        }
        Err(MathlogError::at(
            format!("undefined variable '{name}'"),
            span,
        ))
    }

    fn assign_variable(&mut self, name: &str, value: Value, span: Span) -> Result<Value> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(binding) = scope.get_mut(name) {
                if !binding.mutable {
                    return Err(MathlogError::at(
                        format!("cannot assign to immutable variable '{name}'"),
                        span,
                    ));
                }
                let value = coerce_like(value, &binding.value)
                    .map_err(|error| error.located(span))?;
                binding.value = value.clone();
                return Ok(value);
            }
        }
        Err(MathlogError::at(
            format!("undefined variable '{name}'"),
            span,
        ))
    }

    fn tick(&mut self, span: Span) -> Result<()> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            Err(MathlogError::at(
                format!("execution step limit ({MAX_STEPS}) exceeded"),
                span,
            ))
        } else {
            Ok(())
        }
    }
}

fn expect_bool(value: &Value, span: Span) -> Result<bool> {
    match value {
        Value::Bool(value) => Ok(*value),
        other => Err(MathlogError::at(
            format!("expected bool, got {}", other.type_name()),
            span,
        )),
    }
}

fn eval_unary(op: UnaryOp, value: Value) -> Result<Value> {
    match op {
        UnaryOp::Not => match value {
            Value::Bool(value) => Ok(Value::Bool(!value)),
            other => Err(MathlogError::new(format!(
                "'!' expects bool, got {}",
                other.type_name()
            ))),
        },
        UnaryOp::Plus => match value {
            Value::I32(_) | Value::I64(_) | Value::U8(_) | Value::F64(_) => Ok(value),
            other => Err(MathlogError::new(format!(
                "unary '+' expects a number, got {}",
                other.type_name()
            ))),
        },
        UnaryOp::Negate => match value {
            Value::I32(value) => value
                .checked_neg()
                .map(Value::I32)
                .ok_or_else(|| MathlogError::new("integer overflow in unary '-'")),
            Value::I64(value) => value
                .checked_neg()
                .map(Value::I64)
                .ok_or_else(|| MathlogError::new("integer overflow in unary '-'")),
            Value::U8(_) => Err(MathlogError::new(
                "cannot negate u8; convert to a signed type first",
            )),
            Value::F64(value) => Ok(Value::F64(-value)),
            other => Err(MathlogError::new(format!(
                "unary '-' expects a number, got {}",
                other.type_name()
            ))),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IntKind {
    I32,
    I64,
    U8,
}

fn integer_value(value: &Value) -> Option<(IntKind, i128)> {
    match value {
        Value::I32(value) => Some((IntKind::I32, i128::from(*value))),
        Value::I64(value) => Some((IntKind::I64, i128::from(*value))),
        Value::U8(value) => Some((IntKind::U8, i128::from(*value))),
        _ => None,
    }
}

fn float_value(value: &Value) -> Option<f64> {
    match value {
        Value::I32(value) => Some(f64::from(*value)),
        Value::I64(value) => Some(*value as f64),
        Value::U8(value) => Some(f64::from(*value)),
        Value::F64(value) => Some(*value),
        _ => None,
    }
}

fn common_int_kind(left: IntKind, right: IntKind) -> IntKind {
    if left == right {
        return left;
    }
    if left == IntKind::I64 || right == IntKind::I64 {
        IntKind::I64
    } else if left == IntKind::I32 || right == IntKind::I32 {
        IntKind::I32
    } else {
        IntKind::U8
    }
}

fn int_result(kind: IntKind, value: i128) -> Result<Value> {
    match kind {
        IntKind::I32 => i32::try_from(value)
            .map(Value::I32)
            .map_err(|_| MathlogError::new("integer overflow in i32 arithmetic")),
        IntKind::I64 => i64::try_from(value)
            .map(Value::I64)
            .map_err(|_| MathlogError::new("integer overflow in i64 arithmetic")),
        IntKind::U8 => u8::try_from(value)
            .map(Value::U8)
            .map_err(|_| MathlogError::new("integer overflow in u8 arithmetic")),
    }
}

fn eval_binary_values(op: BinaryOp, left: Value, right: Value) -> Result<Value> {
    match op {
        BinaryOp::Add => {
            if let (Value::String(left), Value::String(right)) = (&left, &right) {
                return Ok(Value::String(format!("{left}{right}")));
            }
        }
        BinaryOp::Equal | BinaryOp::NotEqual => {
            let equal = values_equal(&left, &right)?;
            return Ok(Value::Bool(if op == BinaryOp::Equal {
                equal
            } else {
                !equal
            }));
        }
        BinaryOp::Less
        | BinaryOp::LessEqual
        | BinaryOp::Greater
        | BinaryOp::GreaterEqual => {
            let ordering = compare_values(&left, &right)?;
            let result = match op {
                BinaryOp::Less => ordering == Ordering::Less,
                BinaryOp::LessEqual => ordering != Ordering::Greater,
                BinaryOp::Greater => ordering == Ordering::Greater,
                BinaryOp::GreaterEqual => ordering != Ordering::Less,
                _ => unreachable!(),
            };
            return Ok(Value::Bool(result));
        }
        _ => {}
    }

    let arithmetic = matches!(
        op,
        BinaryOp::Add
            | BinaryOp::Subtract
            | BinaryOp::Multiply
            | BinaryOp::Divide
            | BinaryOp::Remainder
    );
    if !arithmetic {
        return Err(MathlogError::new("unsupported binary operator"));
    }

    if matches!(&left, Value::F64(_)) || matches!(&right, Value::F64(_)) {
        if !matches!(&left, Value::F64(_)) || !matches!(&right, Value::F64(_)) {
            return Err(MathlogError::new(
                "mixed integer/floating arithmetic requires an explicit f64 conversion",
            ));
        }
        let left_number = float_value(&left).ok_or_else(|| {
            MathlogError::new(format!("expected numeric operands, got {}", left.type_name()))
        })?;
        let right_number = float_value(&right).ok_or_else(|| {
            MathlogError::new(format!("expected numeric operands, got {}", right.type_name()))
        })?;
        if matches!(op, BinaryOp::Divide | BinaryOp::Remainder) && right_number == 0.0 {
            return Err(MathlogError::new("division by zero"));
        }
        let result = match op {
            BinaryOp::Add => left_number + right_number,
            BinaryOp::Subtract => left_number - right_number,
            BinaryOp::Multiply => left_number * right_number,
            BinaryOp::Divide => left_number / right_number,
            BinaryOp::Remainder => left_number % right_number,
            _ => unreachable!(),
        };
        if !result.is_finite() {
            return Err(MathlogError::new(
                "floating-point operation produced a non-finite result",
            ));
        }
        return Ok(Value::F64(result));
    }

    let (left_kind, left_integer) = integer_value(&left).ok_or_else(|| {
        MathlogError::new(format!("expected numeric operands, got {}", left.type_name()))
    })?;
    let (right_kind, right_integer) = integer_value(&right).ok_or_else(|| {
        MathlogError::new(format!("expected numeric operands, got {}", right.type_name()))
    })?;
    if matches!(op, BinaryOp::Divide | BinaryOp::Remainder) && right_integer == 0 {
        return Err(MathlogError::new("division by zero"));
    }
    let kind = common_int_kind(left_kind, right_kind);
    let result = match op {
        BinaryOp::Add => left_integer.checked_add(right_integer),
        BinaryOp::Subtract => left_integer.checked_sub(right_integer),
        BinaryOp::Multiply => left_integer.checked_mul(right_integer),
        BinaryOp::Divide => left_integer.checked_div(right_integer),
        BinaryOp::Remainder => left_integer.checked_rem(right_integer),
        _ => unreachable!(),
    }
    .ok_or_else(|| MathlogError::new("integer overflow in arithmetic"))?;
    int_result(kind, result)
}

fn reject_mixed_numeric(left: &Value, right: &Value) -> Result<()> {
    let left_float = matches!(left, Value::F64(_));
    let right_float = matches!(right, Value::F64(_));
    let left_numeric = left_float || integer_value(left).is_some();
    let right_numeric = right_float || integer_value(right).is_some();
    if left_numeric && right_numeric && left_float != right_float {
        Err(MathlogError::new(
            "mixed integer/floating comparison requires an explicit f64 conversion",
        ))
    } else {
        Ok(())
    }
}

fn values_equal(left: &Value, right: &Value) -> Result<bool> {
    reject_mixed_numeric(left, right)?;
    if integer_value(left).is_some() && integer_value(right).is_some() {
        return Ok(integer_value(left).unwrap().1 == integer_value(right).unwrap().1);
    }
    if float_value(left).is_some() && float_value(right).is_some()
        && (matches!(left, Value::F64(_)) || matches!(right, Value::F64(_)))
    {
        let left_number = float_value(left).unwrap();
        let right_number = float_value(right).unwrap();
        if left_number.is_nan() || right_number.is_nan() {
            return Err(MathlogError::new("NaN equality is not defined in bootstrap"));
        }
        return Ok(left_number == right_number);
    }
    if std::mem::discriminant(left) != std::mem::discriminant(right) {
        return Ok(false);
    }
    Ok(left == right)
}

fn compare_values(left: &Value, right: &Value) -> Result<Ordering> {
    reject_mixed_numeric(left, right)?;
    if integer_value(left).is_some() && integer_value(right).is_some() {
        return Ok(integer_value(left).unwrap().1.cmp(&integer_value(right).unwrap().1));
    }
    if float_value(left).is_some() && float_value(right).is_some()
        && (matches!(left, Value::F64(_)) || matches!(right, Value::F64(_)))
    {
        let left_number = float_value(left).unwrap();
        let right_number = float_value(right).unwrap();
        return left_number
            .partial_cmp(&right_number)
            .ok_or_else(|| MathlogError::new("unordered floating-point comparison"));
    }
    Err(MathlogError::new(format!(
        "values of type {} and {} are not ordered",
        left.type_name(),
        right.type_name()
    )))
}

fn eval_index(target: Value, index: Value) -> Result<Value> {
    let index = match index {
        Value::I32(value) if value >= 0 => value as usize,
        Value::I64(value) if value >= 0 => value as usize,
        Value::U8(value) => value as usize,
        Value::I32(_) | Value::I64(_) => {
            return Err(MathlogError::new("array index cannot be negative"))
        }
        other => {
            return Err(MathlogError::new(format!(
                "array index must be an integer, got {}",
                other.type_name()
            )))
        }
    };
    match target {
        Value::Array(values) => values.get(index).cloned().ok_or_else(|| {
            MathlogError::new(format!(
                "array index {index} is out of bounds for length {}",
                values.len()
            ))
        }),
        other => Err(MathlogError::new(format!(
            "indexing requires an array, got {}",
            other.type_name()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;

    fn run(source: &str) -> Result<Value> {
        let program = parse(source)?;
        Interpreter::new().execute_program(&program)
    }

    #[test]
    fn evaluates_arithmetic_and_short_circuiting() {
        assert_eq!(run("1 + 2 * 3;").unwrap(), Value::I32(7));
        assert_eq!(run("false && (1 / 0 == 0);").unwrap(), Value::Bool(false));
        assert_eq!(run("true || (1 / 0 == 0);").unwrap(), Value::Bool(true));
    }

    #[test]
    fn executes_functions_loops_and_arrays() {
        let source = r#"
            fn sum_to(n: i64) -> i64 {
                let mut total: i64 = 0;
                let mut i: i64 = 1;
                while i <= n {
                    total = total + i;
                    i = i + 1;
                }
                return total;
            }
            fn main() -> i32 {
                let values = [1, 2, 3];
                print(sum_to(len(values)));
                return 0;
            }
        "#;
        let program = parse(source).unwrap();
        let mut interpreter = Interpreter::new();
        let value = interpreter.execute_program(&program).unwrap();
        assert_eq!(value, Value::I32(0));
        assert_eq!(interpreter.output(), "6\n");
    }

    #[test]
    fn checks_overflow_division_and_bounds() {
        assert!(run("let x: i64 = 9223372036854775807; x + 1;").is_err());
        assert!(run("let x: i32 = 2147483647; x + 1;").is_err());
        assert!(run("1 / 0;").is_err());
        assert!(run("[1][4];").is_err());
        assert!(run("1 + 2.0;").is_err());
        assert!(run("let x: f64 = 1e308; x * x;").is_err());
    }

    #[test]
    fn enforces_mutability() {
        assert!(run("let x = 1; x = 2;").is_err());
        assert_eq!(run("let mut x = 1; x = 2; x;").unwrap(), Value::I32(2));
        assert!(run("let mut x: f64 = 1.0; x = 2;").is_err());
    }
}
