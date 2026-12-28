use crate::ast::{BinaryOp, Expr, Function, Literal, Program, Stmt, Type, UnaryOp};
use crate::error::{MathlogError, Result};
use crate::semantic::{FunctionSignature, SemanticInfo};
use crate::span::Span;
use std::collections::HashMap;

/// Static value types used by the type checker and MIR. `Unknown` is used for
/// empty arrays and functions without an explicit return annotation; it is not
/// a claim that the final language has dynamic typing.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ValueType {
    I32,
    I64,
    U8,
    F64,
    Bool,
    String,
    Array(Box<ValueType>),
    Nil,
    Unknown,
}

impl ValueType {
    pub fn name(&self) -> String {
        match self {
            Self::I32 => "i32".to_string(),
            Self::I64 => "i64".to_string(),
            Self::U8 => "u8".to_string(),
            Self::F64 => "f64".to_string(),
            Self::Bool => "bool".to_string(),
            Self::String => "string".to_string(),
            Self::Array(element) => format!("array<{}>", element.name()),
            Self::Nil => "nil".to_string(),
            Self::Unknown => "unknown".to_string(),
        }
    }

    pub fn is_integer(&self) -> bool {
        matches!(self, Self::I32 | Self::I64 | Self::U8)
    }

    pub fn is_float(&self) -> bool {
        matches!(self, Self::F64)
    }

    pub fn is_numeric(&self) -> bool {
        self.is_integer() || self.is_float()
    }
}

impl From<Type> for ValueType {
    fn from(ty: Type) -> Self {
        match ty {
            Type::I32 => Self::I32,
            Type::I64 => Self::I64,
            Type::U8 => Self::U8,
            Type::F64 => Self::F64,
            Type::Bool => Self::Bool,
            Type::String => Self::String,
        }
    }
}

#[derive(Clone, Debug)]
pub struct TypeInfo {
    pub functions: HashMap<String, FunctionSignature>,
    expression_types: HashMap<Span, ValueType>,
}

impl TypeInfo {
    pub fn expr_type(&self, expression: &Expr) -> Option<&ValueType> {
        self.expression_types.get(&expression.span())
    }

    pub fn function_signature(&self, name: &str) -> Option<&FunctionSignature> {
        self.functions.get(name)
    }
}

#[derive(Clone, Debug)]
struct BindingType {
    ty: ValueType,
    mutable: bool,
}

/// Run semantic analysis followed by static type checking.
pub fn check(program: &Program, semantic: &SemanticInfo) -> Result<TypeInfo> {
    let mut checker = TypeChecker {
        semantic,
        scopes: vec![HashMap::new()],
        current_function: None,
        loop_depth: 0,
        info: TypeInfo {
            functions: semantic.functions.clone(),
            expression_types: HashMap::new(),
        },
    };

    // Module statements are processed first so function bodies can refer to
    // module bindings, just as they can when main is invoked by the interpreter.
    for statement in &program.statements {
        if !matches!(statement, Stmt::Function(_)) {
            checker.check_statement(statement)?;
        }
    }

    let functions = program
        .statements
        .iter()
        .filter_map(|statement| match statement {
            Stmt::Function(function) => Some(function.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for function in functions {
        checker.check_function(&function)?;
    }

    if let Some(main) = semantic.functions.get("main") {
        if !main.params.is_empty() {
            return Err(MathlogError::at(
                "main must not have parameters",
                main.span,
            ));
        }
    }
    Ok(checker.info)
}

struct TypeChecker<'a> {
    semantic: &'a SemanticInfo,
    scopes: Vec<HashMap<String, BindingType>>,
    current_function: Option<FunctionSignature>,
    loop_depth: usize,
    info: TypeInfo,
}

impl TypeChecker<'_> {
    fn check_function(&mut self, function: &Function) -> Result<()> {
        let signature = self
            .semantic
            .functions
            .get(&function.name)
            .cloned()
            .ok_or_else(|| MathlogError::at("missing function signature", function.span))?;
        self.current_function = Some(signature);
        self.scopes.push(HashMap::new());
        for parameter in &function.params {
            self.define(
                &parameter.name,
                ValueType::from(parameter.ty.clone()),
                false,
                parameter.span,
            )?;
        }
        let saved_loop_depth = self.loop_depth;
        self.loop_depth = 0;
        let result = self.check_statements(&function.body);
        self.loop_depth = saved_loop_depth;
        self.scopes.pop();
        self.current_function = None;
        result?;
        if function.return_type.is_some()
            && !crate::semantic::always_returns(&function.body)
        {
            return Err(MathlogError::at(
                format!("function '{}' does not return on all paths", function.name),
                function.span,
            ));
        }
        Ok(())
    }

    fn check_statements(&mut self, statements: &[Stmt]) -> Result<()> {
        for statement in statements {
            self.check_statement(statement)?;
        }
        Ok(())
    }

    fn check_statement(&mut self, statement: &Stmt) -> Result<()> {
        match statement {
            Stmt::Let {
                name,
                name_span,
                ty,
                mutable,
                value,
                ..
            } => {
                let value_type = self.check_expr(value)?;
                let binding_type = if let Some(annotation) = ty {
                    let target = ValueType::from((*annotation).clone());
                    ensure_convertible(&value_type, &target)
                        .map_err(|error| error.located(*name_span))?;
                    target
                } else {
                    value_type
                };
                self.define(name, binding_type, *mutable, *name_span)
            }
            Stmt::Expr(expression) => {
                self.check_expr(expression)?;
                Ok(())
            }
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
                let condition_type = self.check_expr(condition)?;
                expect_bool(&condition_type, condition.span())?;
                self.scopes.push(HashMap::new());
                let then_result = self.check_statements(then_branch);
                self.scopes.pop();
                then_result?;
                if let Some(else_branch) = else_branch {
                    self.scopes.push(HashMap::new());
                    let else_result = self.check_statements(else_branch);
                    self.scopes.pop();
                    else_result?;
                }
                Ok(())
            }
            Stmt::While {
                condition, body, ..
            } => {
                let condition_type = self.check_expr(condition)?;
                expect_bool(&condition_type, condition.span())?;
                self.loop_depth += 1;
                self.scopes.push(HashMap::new());
                let result = self.check_statements(body);
                self.scopes.pop();
                self.loop_depth -= 1;
                result
            }
            Stmt::For {
                var,
                var_span,
                start,
                end,
                body,
                ..
            } => {
                let start_type = self.check_expr(start)?;
                let end_type = self.check_expr(end)?;
                if !matches!(start_type, ValueType::I32 | ValueType::I64 | ValueType::U8 | ValueType::Unknown) {
                    return Err(MathlogError::at("for-loop start must be an integer", start.span()));
                }
                if !matches!(end_type, ValueType::I32 | ValueType::I64 | ValueType::U8 | ValueType::Unknown) {
                    return Err(MathlogError::at("for-loop end must be an integer", end.span()));
                }
                let loop_ty = if start_type == ValueType::Unknown || end_type == ValueType::Unknown {
                    ValueType::I64
                } else {
                    common_integer_type(&start_type, &end_type)
                };
                self.loop_depth += 1;
                self.scopes.push(HashMap::new());
                self.define(var, loop_ty, false, *var_span)?;
                let result = self.check_statements(body);
                self.scopes.pop();
                self.loop_depth -= 1;
                result
            }
            Stmt::Foreach {
                var,
                var_span,
                array,
                body,
                ..
            } => {
                let array_type = self.check_expr(array)?;
                let elem_ty = match &array_type {
                    ValueType::Array(elem) => elem.as_ref().clone(),
                    ValueType::Unknown => ValueType::I64,
                    _ => return Err(MathlogError::at("foreach iterates an array", array.span())),
                };
                self.loop_depth += 1;
                self.scopes.push(HashMap::new());
                self.define(var, elem_ty, false, *var_span)?;
                let result = self.check_statements(body);
                self.scopes.pop();
                self.loop_depth -= 1;
                result
            }
            Stmt::Return { value, span } => {
                let Some(function) = self.current_function.clone() else {
                    return Err(MathlogError::at(
                        "'return' is only valid inside a function",
                        *span,
                    ));
                };
                let value_type = match value {
                    Some(expression) => Some(self.check_expr(expression)?),
                    None => None,
                };
                if let Some(return_type) = function.return_type.clone() {
                    let target = ValueType::from(return_type);
                    let Some(value_type) = value_type else {
                        return Err(MathlogError::at(
                            format!("function '{}' must return {}", function.name, target.name()),
                            *span,
                        ));
                    };
                    ensure_convertible(&value_type, &target)
                        .map_err(|error| error.located(*span))?;
                }
                Ok(())
            }
            Stmt::Break { span } | Stmt::Continue { span } => {
                if self.loop_depth == 0 {
                    Err(MathlogError::at(
                        "loop control is only valid inside a loop",
                        *span,
                    ))
                } else {
                    Ok(())
                }
            }
        }
    }

    fn check_expr(&mut self, expression: &Expr) -> Result<ValueType> {
        let ty = match expression {
            Expr::Literal { value, .. } => match value {
                Literal::Integer(value) => match i32::try_from(*value) {
                    Ok(_) => ValueType::I32,
                    Err(_) => ValueType::I64,
                },
                Literal::Float(_) => ValueType::F64,
                Literal::Bool(_) => ValueType::Bool,
                Literal::String(_) => ValueType::String,
            },
            Expr::Variable { name, span } => self.lookup(name, *span)?.ty,
            Expr::Array { elements, span } => {
                let mut element_type = ValueType::Unknown;
                for (index, element) in elements.iter().enumerate() {
                    let ty = self.check_expr(element)?;
                    if index == 0 {
                        element_type = ty;
                    } else if element_type == ValueType::Unknown {
                        element_type = ty;
                    } else if ty != ValueType::Unknown && ty != element_type {
                        return Err(MathlogError::at(
                            format!(
                                "array elements must have one type; expected {}, got {}",
                                element_type.name(),
                                ty.name()
                            ),
                            *span,
                        ));
                    }
                }
                ValueType::Array(Box::new(element_type))
            }
            Expr::Unary { op, expr, span } => {
                let inner = self.check_expr(expr)?;
                unary_type(*op, &inner).map_err(|error| error.located(*span))?
            }
            Expr::Binary {
                op,
                left,
                right,
                span,
            } => {
                // Keep evaluation and diagnostics in source order.
                let left_type = self.check_expr(left)?;
                let right_type = self.check_expr(right)?;
                binary_type(*op, &left_type, &right_type)
                    .map_err(|error| error.located(*span))?
            }
            Expr::Call { callee, args, span } => self
                .check_call(callee, args)
                .map_err(|error| error.located(*span))?,
            Expr::Index {
                target,
                index,
                span,
            } => {
                let target_type = self.check_expr(target)?;
                let index_type = self.check_expr(index)?;
                if !index_type.is_integer() && index_type != ValueType::Unknown {
                    return Err(MathlogError::at(
                        "array index must be an integer",
                        *span,
                    ));
                }
                match target_type {
                    ValueType::Array(element) => *element,
                    ValueType::Unknown => ValueType::Unknown,
                    other => {
                        return Err(MathlogError::at(
                            format!("cannot index {}", other.name()),
                            *span,
                        ))
                    }
                }
            }
            Expr::Assign { target, value, span } => {
                let Expr::Variable { name, .. } = target.as_ref() else {
                    return Err(MathlogError::at(
                        "only variable assignment is supported; index assignment is pending",
                        target.span(),
                    ));
                };
                let target_type = self.check_expr(target)?;
                let binding = self.lookup(name, target.span())?;
                if !binding.mutable {
                    return Err(MathlogError::at(
                        format!("cannot assign to immutable variable '{name}'"),
                        target.span(),
                    ));
                }
                let value_type = self.check_expr(value)?;
                ensure_assignment_compatible(&target_type, &value_type)
                    .map_err(|error| error.located(*span))?;
                target_type
            }
        };
        self.info.expression_types.insert(expression.span(), ty.clone());
        Ok(ty)
    }

    fn check_call(&mut self, callee: &Expr, args: &[Expr]) -> Result<ValueType> {
        let Expr::Variable { name, span } = callee else {
            return Err(MathlogError::at(
                "only named functions can be called",
                callee.span(),
            ));
        };
        let mut arg_types = Vec::with_capacity(args.len());
        for argument in args {
            arg_types.push(self.check_expr(argument)?);
        }
        match name.as_str() {
            "print" | "print_raw" => {
                if arg_types.len() != 1 {
                    return Err(MathlogError::at(
                        format!("'{name}' expects exactly one argument"),
                        *span,
                    ));
                }
                Ok(ValueType::Nil)
            }
            "len" => {
                if arg_types.len() != 1 {
                    return Err(MathlogError::at(
                        "'len' expects exactly one argument",
                        *span,
                    ));
                }
                match &arg_types[0] {
                    ValueType::Array(_) | ValueType::String | ValueType::Unknown => {
                        Ok(ValueType::I64)
                    }
                    other => Err(MathlogError::at(
                        format!("'len' does not support {}", other.name()),
                        *span,
                    )),
                }
            }
            _ => {
                let signature = self.semantic.functions.get(name).cloned().ok_or_else(|| {
                    MathlogError::at(format!("undefined function '{name}'"), *span)
                })?;
                if arg_types.len() != signature.params.len() {
                    return Err(MathlogError::at(
                        format!(
                            "function '{}' expects {} arguments, got {}",
                            name,
                            signature.params.len(),
                            arg_types.len()
                        ),
                        *span,
                    ));
                }
                for (argument, parameter) in arg_types.iter().zip(&signature.params) {
                    ensure_convertible(argument, &ValueType::from(parameter.clone()))
                        .map_err(|error| error.located(*span))?;
                }
                Ok(signature
                    .return_type
                    .map(ValueType::from)
                    .unwrap_or(ValueType::Unknown))
            }
        }
    }

    fn define(
        &mut self,
        name: &str,
        ty: ValueType,
        mutable: bool,
        span: Span,
    ) -> Result<()> {
        let scope = self.scopes.last_mut().expect("root scope exists");
        if scope.contains_key(name) {
            return Err(MathlogError::at(
                format!("variable '{name}' is already defined in this scope"),
                span,
            ));
        }
        scope.insert(
            name.to_string(),
            BindingType {
                ty,
                mutable,
            },
        );
        Ok(())
    }

    fn lookup(&self, name: &str, span: Span) -> Result<BindingType> {
        for scope in self.scopes.iter().rev() {
            if let Some(binding) = scope.get(name) {
                return Ok(binding.clone());
            }
        }
        Err(MathlogError::at(
            format!("undefined variable '{name}'"),
            span,
        ))
    }
}

fn expect_bool(ty: &ValueType, span: Span) -> Result<()> {
    if ty == &ValueType::Bool {
        Ok(())
    } else {
        Err(MathlogError::at(
            format!("expected bool condition, got {}", ty.name()),
            span,
        ))
    }
}

fn unary_type(op: UnaryOp, inner: &ValueType) -> Result<ValueType> {
    match op {
        UnaryOp::Not => {
            if inner == &ValueType::Bool {
                Ok(ValueType::Bool)
            } else {
                Err(MathlogError::new("'!' expects bool"))
            }
        }
        UnaryOp::Plus => {
            if inner.is_numeric() || inner == &ValueType::Unknown {
                Ok(inner.clone())
            } else {
                Err(MathlogError::new("unary '+' expects a number"))
            }
        }
        UnaryOp::Negate => {
            if inner == &ValueType::U8 {
                Err(MathlogError::new("cannot negate u8"))
            } else if inner.is_numeric() || inner == &ValueType::Unknown {
                Ok(inner.clone())
            } else {
                Err(MathlogError::new("unary '-' expects a number"))
            }
        }
    }
}

fn binary_type(op: BinaryOp, left: &ValueType, right: &ValueType) -> Result<ValueType> {
    if matches!(op, BinaryOp::And | BinaryOp::Or) {
        if left == &ValueType::Bool && right == &ValueType::Bool {
            return Ok(ValueType::Bool);
        }
        return Err(MathlogError::new("logical operators expect bool operands"));
    }
    if matches!(op, BinaryOp::Add) && left == &ValueType::String && right == &ValueType::String {
        return Ok(ValueType::String);
    }
    if matches!(op, BinaryOp::Equal | BinaryOp::NotEqual) {
        if left.is_numeric() && right.is_numeric() {
            reject_mixed_numeric(left, right)?;
            return Ok(ValueType::Bool);
        }
        if left == right
            && matches!(
                left,
                ValueType::String | ValueType::Bool | ValueType::Array(_) | ValueType::Nil
            )
        {
            return Ok(ValueType::Bool);
        }
        return Err(MathlogError::new("equality requires compatible operand types"));
    }
    if matches!(
        op,
        BinaryOp::Less
            | BinaryOp::LessEqual
            | BinaryOp::Greater
            | BinaryOp::GreaterEqual
    ) {
        if left.is_numeric() && right.is_numeric() {
            reject_mixed_numeric(left, right)?;
            return Ok(ValueType::Bool);
        }
        return Err(MathlogError::new("ordering requires numeric operands"));
    }

    if left == &ValueType::Unknown || right == &ValueType::Unknown {
        return Ok(ValueType::Unknown);
    }
    if left.is_float() || right.is_float() {
        if left.is_float() && right.is_float() {
            return Ok(ValueType::F64);
        }
        return Err(MathlogError::new(
            "mixed integer/floating arithmetic requires an explicit f64 conversion",
        ));
    }
    if left.is_integer() && right.is_integer() {
        return Ok(common_integer_type(left, right));
    }
    Err(MathlogError::new("arithmetic expects numeric operands"))
}

fn common_integer_type(left: &ValueType, right: &ValueType) -> ValueType {
    if left == right {
        return left.clone();
    }
    if left == &ValueType::I64 || right == &ValueType::I64 {
        ValueType::I64
    } else if left == &ValueType::I32 || right == &ValueType::I32 {
        ValueType::I32
    } else {
        ValueType::U8
    }
}

fn reject_mixed_numeric(left: &ValueType, right: &ValueType) -> Result<()> {
    if left.is_float() != right.is_float() {
        Err(MathlogError::new(
            "mixed integer/floating comparison requires an explicit f64 conversion",
        ))
    } else {
        Ok(())
    }
}

/// Conversion at an annotated binding, parameter, or return boundary.
fn ensure_convertible(from: &ValueType, to: &ValueType) -> Result<()> {
    if from == to || from == &ValueType::Unknown || to == &ValueType::Unknown {
        return Ok(());
    }
    let integer_to_integer = from.is_integer() && to.is_integer();
    let integer_to_float = from.is_integer() && to.is_float();
    if integer_to_integer || integer_to_float {
        Ok(())
    } else {
        Err(MathlogError::new(format!(
            "cannot convert {} to {}",
            from.name(),
            to.name()
        )))
    }
}

/// Assignment is narrower than an annotated conversion boundary: in
/// particular, it never silently converts between integer and f64.
fn ensure_assignment_compatible(target: &ValueType, value: &ValueType) -> Result<()> {
    if target == value
        || target == &ValueType::Unknown
        || value == &ValueType::Unknown
        || (target.is_integer() && value.is_integer())
    {
        Ok(())
    } else {
        Err(MathlogError::new(format!(
            "cannot assign {} to {}",
            value.name(),
            target.name()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;
    use crate::semantic::analyze;

    fn check_source(source: &str) -> Result<TypeInfo> {
        let program = parse(source)?;
        let semantic = analyze(&program)?;
        check(&program, &semantic)
    }

    #[test]
    fn accepts_typed_functions_and_records_expression_types() {
        let program = parse("fn main() -> i32 { let x: i64 = 1; print(x + 2); return 0; }").unwrap();
        let semantic = analyze(&program).unwrap();
        let info = check(&program, &semantic).unwrap();
        let Stmt::Function(function) = &program.statements[0] else {
            panic!("expected function")
        };
        let Stmt::Expr(expression) = &function.body[1] else {
            panic!("expected expression")
        };
        assert_eq!(info.expr_type(expression), Some(&ValueType::Nil));
    }

    #[test]
    fn rejects_type_scope_and_call_errors() {
        assert!(check_source("let x: i32 = 1.0;").is_err());
        assert!(check_source("x;").is_err());
        assert!(check_source("let x = 1; x = 2;").is_err());
        assert!(check_source("1 + 2.0;").is_err());
        assert!(check_source("if 1 { }").is_err());
        assert!(check_source("fn f(x: i32) -> i32 { return x; } f();").is_err());
        assert!(check_source("let x = [1, 2.0];").is_err());
        assert!(check_source("fn f(x: i32) -> i32 { if x == 1 { return x; } }").is_err());
    }

    #[test]
    fn accepts_checked_integer_promotion_and_explicit_float_annotation() {
        assert!(check_source("let x: i64 = 1; x + 2;").is_ok());
        assert!(check_source("let x: f64 = 1; x + 2.0;").is_ok());
    }
}
