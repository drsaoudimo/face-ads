use crate::ast::{
    BinaryOp, Expr, Function, Literal, Program, Stmt, UnaryOp,
};
use crate::error::{MathlogError, Result};
use crate::type_checker::{TypeInfo, ValueType};

#[derive(Clone, Debug, PartialEq)]
pub struct MirModule {
    /// Top-level statements, represented as an implicit module function.
    pub module: MirFunction,
    pub functions: Vec<MirFunction>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MirFunction {
    pub name: String,
    pub params: Vec<MirParam>,
    pub return_type: Option<ValueType>,
    pub temp_types: Vec<ValueType>,
    pub blocks: Vec<MirBlock>,
    pub entry: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MirParam {
    pub name: String,
    pub ty: ValueType,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MirBlock {
    pub id: usize,
    pub instructions: Vec<MirInstruction>,
    pub terminator: Option<MirTerminator>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MirInstruction {
    Let {
        name: String,
        ty: ValueType,
        mutable: bool,
        value: MirOperand,
    },
    Assign {
        name: String,
        value: MirOperand,
    },
    Convert {
        result: usize,
        target: ValueType,
        operand: MirOperand,
    },
    Phi {
        result: usize,
        ty: ValueType,
        incoming: Vec<(MirOperand, usize)>,
    },
    Unary {
        result: usize,
        op: MirUnaryOp,
        operand: MirOperand,
        ty: ValueType,
    },
    Binary {
        result: usize,
        op: MirBinaryOp,
        left: MirOperand,
        right: MirOperand,
        ty: ValueType,
    },
    Call {
        result: usize,
        function: String,
        args: Vec<MirOperand>,
        ty: ValueType,
    },
    Array {
        result: usize,
        element_type: ValueType,
        elements: Vec<MirOperand>,
        ty: ValueType,
    },
    Index {
        result: usize,
        target: MirOperand,
        index: MirOperand,
        ty: ValueType,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum MirOperand {
    Constant(MirConstant),
    Local(String),
    Temp(usize),
    Nil,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MirConstant {
    I32(i32),
    I64(i64),
    U8(u8),
    F64(f64),
    Bool(bool),
    String(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirUnaryOp {
    Negate,
    Not,
    Plus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirBinaryOp {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Equal,
    NotEqual,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
    And,
    Or,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MirTerminator {
    Return(Option<MirOperand>),
    Jump(usize),
    Branch {
        condition: MirOperand,
        then_block: usize,
        else_block: usize,
    },
}

/// Lower a type-checked AST into Mathlog IR. This is deliberately a small
/// bootstrap MIR; optimization and LLVM lowering are later stages.
pub fn lower(program: &Program, types: &TypeInfo) -> Result<MirModule> {
    let mut functions = Vec::new();
    for statement in &program.statements {
        if let Stmt::Function(function) = statement {
            functions.push(lower_function(function, types)?);
        }
    }

    let mut module_builder = MirBuilder::new("__module", types, None);
    for statement in &program.statements {
        if !matches!(statement, Stmt::Function(_)) {
            module_builder.lower_statement(statement)?;
        }
    }
    let module = module_builder.finish(Vec::new());
    Ok(MirModule { module, functions })
}

fn lower_function(function: &Function, types: &TypeInfo) -> Result<MirFunction> {
    let params = function
        .params
        .iter()
        .map(|parameter| MirParam {
            name: parameter.name.clone(),
            ty: ValueType::from(parameter.ty.clone()),
        })
        .collect();
    let return_type = function.return_type.clone().map(ValueType::from);
    let mut builder = MirBuilder::new(&function.name, types, return_type);
    builder.lower_statements(&function.body)?;
    Ok(builder.finish(params))
}

#[derive(Clone, Copy)]
struct LoopBlocks {
    continue_block: usize,
    break_block: usize,
}

struct MirBuilder<'a> {
    name: String,
    types: &'a TypeInfo,
    return_type: Option<ValueType>,
    blocks: Vec<MirBlock>,
    current: usize,
    temp_types: Vec<ValueType>,
    loop_stack: Vec<LoopBlocks>,
}

impl<'a> MirBuilder<'a> {
    fn new(name: &str, types: &'a TypeInfo, return_type: Option<ValueType>) -> Self {
        Self {
            name: name.to_string(),
            types,
            return_type,
            blocks: vec![MirBlock {
                id: 0,
                instructions: Vec::new(),
                terminator: None,
            }],
            current: 0,
            temp_types: Vec::new(),
            loop_stack: Vec::new(),
        }
    }

    fn finish(mut self, params: Vec<MirParam>) -> MirFunction {
        // Unreachable blocks are retained for inspection, but every block gets
        // a valid terminator so the IR is well-formed.
        for block in &mut self.blocks {
            if block.terminator.is_none() {
                block.terminator = Some(MirTerminator::Return(None));
            }
        }
        MirFunction {
            name: self.name,
            params,
            return_type: self.return_type,
            temp_types: self.temp_types,
            blocks: self.blocks,
            entry: 0,
        }
    }

    fn lower_statements(&mut self, statements: &[Stmt]) -> Result<()> {
        for statement in statements {
            if self.blocks[self.current].terminator.is_some() {
                break;
            }
            self.lower_statement(statement)?;
        }
        Ok(())
    }

    fn lower_statement(&mut self, statement: &Stmt) -> Result<()> {
        match statement {
            Stmt::Let {
                name,
                ty,
                mutable,
                value,
                ..
            } => {
                let (value, value_type) = self.lower_expr(value)?;
                let target_type = match ty {
                    Some(annotation) => ValueType::from((*annotation).clone()),
                    None => value_type.clone(),
                };
                let value = self.convert(value, value_type, &target_type)?;
                self.emit(MirInstruction::Let {
                    name: name.clone(),
                    ty: target_type,
                    mutable: *mutable,
                    value,
                });
                Ok(())
            }
            Stmt::Expr(expression) => {
                self.lower_expr(expression)?;
                Ok(())
            }
            Stmt::Function(function) => Err(MathlogError::at(
                "nested functions cannot be lowered",
                function.span,
            )),
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                ..
            } => self.lower_if(condition, then_branch, else_branch.as_deref()),
            Stmt::While {
                condition, body, ..
            } => self.lower_while(condition, body),
            Stmt::For {
                var,
                start,
                end,
                inclusive,
                body,
                ..
            } => self.lower_for(var, start, end, *inclusive, body),
            Stmt::Foreach {
                var,
                array,
                body,
                ..
            } => self.lower_foreach(var, array, body),
            Stmt::Return { value, span } => {
                let return_value = match value {
                    Some(expression) => {
                        let (operand, value_type) = self.lower_expr(expression)?;
                        let return_type = self.return_type.clone();
                        let operand = if let Some(return_type) = return_type {
                            self.convert(operand, value_type, &return_type)?
                        } else {
                            operand
                        };
                        Some(operand)
                    }
                    None => None,
                };
                let _ = span;
                self.set_terminator(MirTerminator::Return(return_value))
            }
            Stmt::Break { span } => {
                let loop_blocks = self.loop_stack.last().copied().ok_or_else(|| {
                    MathlogError::at("break outside a loop during MIR lowering", *span)
                })?;
                self.set_terminator(MirTerminator::Jump(loop_blocks.break_block))
            }
            Stmt::Continue { span } => {
                let loop_blocks = self.loop_stack.last().copied().ok_or_else(|| {
                    MathlogError::at("continue outside a loop during MIR lowering", *span)
                })?;
                self.set_terminator(MirTerminator::Jump(loop_blocks.continue_block))
            }
        }
    }

    fn lower_if(
        &mut self,
        condition: &Expr,
        then_branch: &[Stmt],
        else_branch: Option<&[Stmt]>,
    ) -> Result<()> {
        let (condition, _) = self.lower_expr(condition)?;
        let then_block = self.fresh_block();
        let else_block = self.fresh_block();
        let end_block = self.fresh_block();
        self.set_terminator(MirTerminator::Branch {
            condition,
            then_block,
            else_block,
        })?;

        self.current = then_block;
        self.lower_statements(then_branch)?;
        self.ensure_jump(end_block)?;

        self.current = else_block;
        if let Some(else_branch) = else_branch {
            self.lower_statements(else_branch)?;
        }
        self.ensure_jump(end_block)?;
        self.current = end_block;
        Ok(())
    }

    fn lower_while(&mut self, condition: &Expr, body: &[Stmt]) -> Result<()> {
        let condition_block = self.fresh_block();
        let body_block = self.fresh_block();
        let end_block = self.fresh_block();
        self.set_terminator(MirTerminator::Jump(condition_block))?;

        self.current = condition_block;
        let (condition, _) = self.lower_expr(condition)?;
        self.set_terminator(MirTerminator::Branch {
            condition,
            then_block: body_block,
            else_block: end_block,
        })?;

        self.loop_stack.push(LoopBlocks {
            continue_block: condition_block,
            break_block: end_block,
        });
        self.current = body_block;
        let result = self.lower_statements(body);
        self.loop_stack.pop();
        result?;
        self.ensure_jump(condition_block)?;
        self.current = end_block;
        Ok(())
    }

    fn lower_for(
        &mut self,
        var: &str,
        start: &Expr,
        end: &Expr,
        inclusive: bool,
        body: &[Stmt],
    ) -> Result<()> {
        let (start_operand, _) = self.lower_expr(start)?;
        self.emit(MirInstruction::Let {
            name: var.to_string(),
            ty: ValueType::I64,
            mutable: true,
            value: start_operand,
        });

        let condition_block = self.fresh_block();
        let body_block = self.fresh_block();
        let increment_block = self.fresh_block();
        let end_block = self.fresh_block();
        self.set_terminator(MirTerminator::Jump(condition_block))?;

        self.current = condition_block;
        let (end_operand, _) = self.lower_expr(end)?;
        let cond_temp = self.fresh_temp(ValueType::Bool);
        self.emit(MirInstruction::Binary {
            result: cond_temp,
            op: if inclusive { MirBinaryOp::LessEqual } else { MirBinaryOp::Less },
            left: MirOperand::Local(var.to_string()),
            right: end_operand,
            ty: ValueType::Bool,
        });
        self.set_terminator(MirTerminator::Branch {
            condition: MirOperand::Temp(cond_temp),
            then_block: body_block,
            else_block: end_block,
        })?;

        self.loop_stack.push(LoopBlocks {
            continue_block: increment_block,
            break_block: end_block,
        });
        self.current = body_block;
        let result = self.lower_statements(body);
        self.loop_stack.pop();
        result?;
        self.ensure_jump(increment_block)?;

        self.current = increment_block;
        let inc_temp = self.fresh_temp(ValueType::I64);
        self.emit(MirInstruction::Binary {
            result: inc_temp,
            op: MirBinaryOp::Add,
            left: MirOperand::Local(var.to_string()),
            right: MirOperand::Constant(MirConstant::I64(1)),
            ty: ValueType::I64,
        });
        self.emit(MirInstruction::Assign {
            name: var.to_string(),
            value: MirOperand::Temp(inc_temp),
        });
        self.set_terminator(MirTerminator::Jump(condition_block))?;
        self.current = end_block;
        Ok(())
    }

    fn lower_foreach(&mut self, var: &str, array: &Expr, body: &[Stmt]) -> Result<()> {
        let (array_operand, array_ty) = self.lower_expr(array)?;
        let elem_ty = match &array_ty {
            ValueType::Array(elem) => elem.as_ref().clone(),
            _ => ValueType::I64,
        };
        // element local (mutable in MIR; the source treats it as immutable per iteration)
        let default = match elem_ty {
            ValueType::I32 => MirOperand::Constant(MirConstant::I32(0)),
            ValueType::U8 => MirOperand::Constant(MirConstant::U8(0)),
            ValueType::F64 => MirOperand::Constant(MirConstant::F64(0.0)),
            ValueType::Bool => MirOperand::Constant(MirConstant::Bool(false)),
            ValueType::String => MirOperand::Constant(MirConstant::String(String::new())),
            _ => MirOperand::Nil,
        };
        self.emit(MirInstruction::Let {
            name: var.to_string(),
            ty: elem_ty.clone(),
            mutable: true,
            value: default,
        });
        let index_name = format!("__ml_idx_{}", self.blocks.len());
        self.emit(MirInstruction::Let {
            name: index_name.clone(),
            ty: ValueType::I64,
            mutable: true,
            value: MirOperand::Constant(MirConstant::I64(0)),
        });

        let cond_block = self.fresh_block();
        let body_block = self.fresh_block();
        let inc_block = self.fresh_block();
        let end_block = self.fresh_block();
        self.set_terminator(MirTerminator::Jump(cond_block))?;

        self.current = cond_block;
        let len_result = self.fresh_temp(ValueType::I64);
        self.emit(MirInstruction::Call {
            result: len_result,
            function: "len".to_string(),
            args: vec![array_operand.clone()],
            ty: ValueType::I64,
        });
        let cond_temp = self.fresh_temp(ValueType::Bool);
        self.emit(MirInstruction::Binary {
            result: cond_temp,
            op: MirBinaryOp::Less,
            left: MirOperand::Local(index_name.clone()),
            right: MirOperand::Temp(len_result),
            ty: ValueType::Bool,
        });
        self.set_terminator(MirTerminator::Branch {
            condition: MirOperand::Temp(cond_temp),
            then_block: body_block,
            else_block: end_block,
        })?;

        self.loop_stack.push(LoopBlocks {
            continue_block: inc_block,
            break_block: end_block,
        });
        self.current = body_block;
        let elem_result = self.fresh_temp(elem_ty.clone());
        self.emit(MirInstruction::Index {
            result: elem_result,
            target: array_operand.clone(),
            index: MirOperand::Local(index_name.clone()),
            ty: elem_ty.clone(),
        });
        self.emit(MirInstruction::Assign {
            name: var.to_string(),
            value: MirOperand::Temp(elem_result),
        });
        let result = self.lower_statements(body);
        self.loop_stack.pop();
        result?;
        self.ensure_jump(inc_block)?;

        self.current = inc_block;
        let inc_temp = self.fresh_temp(ValueType::I64);
        self.emit(MirInstruction::Binary {
            result: inc_temp,
            op: MirBinaryOp::Add,
            left: MirOperand::Local(index_name.clone()),
            right: MirOperand::Constant(MirConstant::I64(1)),
            ty: ValueType::I64,
        });
        self.emit(MirInstruction::Assign {
            name: index_name.clone(),
            value: MirOperand::Temp(inc_temp),
        });
        self.set_terminator(MirTerminator::Jump(cond_block))?;
        self.current = end_block;
        Ok(())
    }

    fn lower_expr(&mut self, expression: &Expr) -> Result<(MirOperand, ValueType)> {
        let ty = self
            .types
            .expr_type(expression)
            .cloned()
            .unwrap_or(ValueType::Unknown);
        match expression {
            Expr::Literal { value, .. } => {
                Ok((MirOperand::Constant(constant(value, &ty)?), ty))
            }
            Expr::Variable { name, .. } => Ok((MirOperand::Local(name.clone()), ty)),
            Expr::Array { elements, .. } => {
                let mut lowered = Vec::with_capacity(elements.len());
                for element in elements {
                    lowered.push(self.lower_expr(element)?.0);
                }
                let result = self.fresh_temp(ty.clone());
                let element_type = match &ty {
                    ValueType::Array(element) => element.as_ref().clone(),
                    _ => ValueType::Unknown,
                };
                self.emit(MirInstruction::Array {
                    result,
                    element_type,
                    elements: lowered,
                    ty: ty.clone(),
                });
                Ok((MirOperand::Temp(result), ty))
            }
            Expr::Unary { op, expr, .. } => {
                let (operand, _) = self.lower_expr(expr)?;
                let result = self.fresh_temp(ty.clone());
                self.emit(MirInstruction::Unary {
                    result,
                    op: match op {
                        UnaryOp::Negate => MirUnaryOp::Negate,
                        UnaryOp::Not => MirUnaryOp::Not,
                        UnaryOp::Plus => MirUnaryOp::Plus,
                    },
                    operand,
                    ty: ty.clone(),
                });
                Ok((MirOperand::Temp(result), ty))
            }
            Expr::Binary {
                op, left, right, ..
            } => {
                if matches!(op, BinaryOp::And | BinaryOp::Or) {
                    return self.lower_logical(*op, left, right);
                }
                let (left, _) = self.lower_expr(left)?;
                let (right, _) = self.lower_expr(right)?;
                let result = self.fresh_temp(ty.clone());
                self.emit(MirInstruction::Binary {
                    result,
                    op: match op {
                        BinaryOp::Add => MirBinaryOp::Add,
                        BinaryOp::Subtract => MirBinaryOp::Subtract,
                        BinaryOp::Multiply => MirBinaryOp::Multiply,
                        BinaryOp::Divide => MirBinaryOp::Divide,
                        BinaryOp::Remainder => MirBinaryOp::Remainder,
                        BinaryOp::Equal => MirBinaryOp::Equal,
                        BinaryOp::NotEqual => MirBinaryOp::NotEqual,
                        BinaryOp::Less => MirBinaryOp::Less,
                        BinaryOp::LessEqual => MirBinaryOp::LessEqual,
                        BinaryOp::Greater => MirBinaryOp::Greater,
                        BinaryOp::GreaterEqual => MirBinaryOp::GreaterEqual,
                        BinaryOp::And => MirBinaryOp::And,
                        BinaryOp::Or => MirBinaryOp::Or,
                    },
                    left,
                    right,
                    ty: ty.clone(),
                });
                Ok((MirOperand::Temp(result), ty))
            }
            Expr::Call { callee, args, .. } => {
                let Expr::Variable { name, .. } = callee.as_ref() else {
                    return Err(MathlogError::at(
                        "only named calls can be lowered",
                        callee.span(),
                    ));
                };
                let parameter_types = self
                    .types
                    .function_signature(name)
                    .map(|signature| {
                        signature
                            .params
                            .iter()
                            .map(|parameter| ValueType::from(parameter.clone()))
                            .collect::<Vec<_>>()
                    });
                let mut lowered_args = Vec::with_capacity(args.len());
                for (index, argument) in args.iter().enumerate() {
                    let (operand, argument_type) = self.lower_expr(argument)?;
                    let operand = if let Some(parameters) = &parameter_types {
                        if let Some(parameter_type) = parameters.get(index) {
                            self.convert(operand, argument_type, parameter_type)?
                        } else {
                            operand
                        }
                    } else {
                        operand
                    };
                    lowered_args.push(operand);
                }
                let result = self.fresh_temp(ty.clone());
                self.emit(MirInstruction::Call {
                    result,
                    function: name.clone(),
                    args: lowered_args,
                    ty: ty.clone(),
                });
                Ok((MirOperand::Temp(result), ty))
            }
            Expr::Index { target, index, .. } => {
                let (target, _) = self.lower_expr(target)?;
                let (index, _) = self.lower_expr(index)?;
                let result = self.fresh_temp(ty.clone());
                self.emit(MirInstruction::Index {
                    result,
                    target,
                    index,
                    ty: ty.clone(),
                });
                Ok((MirOperand::Temp(result), ty))
            }
            Expr::Assign { target, value, .. } => {
                let Expr::Variable { name, .. } = target.as_ref() else {
                    return Err(MathlogError::at(
                        "only variable assignment can be lowered",
                        target.span(),
                    ));
                };
                let (value, value_type) = self.lower_expr(value)?;
                let target_type = self
                    .types
                    .expr_type(target)
                    .cloned()
                    .unwrap_or(value_type.clone());
                let value = self.convert(value, value_type, &target_type)?;
                self.emit(MirInstruction::Assign {
                    name: name.clone(),
                    value,
                });
                Ok((MirOperand::Local(name.clone()), target_type))
            }
        }
    }

    fn lower_logical(
        &mut self,
        op: BinaryOp,
        left: &Expr,
        right: &Expr,
    ) -> Result<(MirOperand, ValueType)> {
        let (left_operand, _) = self.lower_expr(left)?;
        let left_block = self.current;
        let result = self.fresh_temp(ValueType::Bool);
        let right_block = self.fresh_block();
        let end_block = self.fresh_block();
        let (then_block, else_block, short_circuit) = match op {
            BinaryOp::And => (
                right_block,
                end_block,
                MirOperand::Constant(MirConstant::Bool(false)),
            ),
            BinaryOp::Or => (
                end_block,
                right_block,
                MirOperand::Constant(MirConstant::Bool(true)),
            ),
            _ => unreachable!("lower_logical called for a non-logical operator"),
        };
        self.set_terminator(MirTerminator::Branch {
            condition: left_operand,
            then_block,
            else_block,
        })?;

        self.current = right_block;
        let (right_operand, _) = self.lower_expr(right)?;
        let right_end = self.current;
        self.ensure_jump(end_block)?;

        self.current = end_block;
        self.emit(MirInstruction::Phi {
            result,
            ty: ValueType::Bool,
            incoming: vec![(short_circuit, left_block), (right_operand, right_end)],
        });
        Ok((MirOperand::Temp(result), ValueType::Bool))
    }

    fn convert(
        &mut self,
        operand: MirOperand,
        from: ValueType,
        to: &ValueType,
    ) -> Result<MirOperand> {
        if from == *to || from == ValueType::Unknown || to == &ValueType::Unknown {
            return Ok(operand);
        }
        let result = self.fresh_temp(to.clone());
        self.emit(MirInstruction::Convert {
            result,
            target: to.clone(),
            operand,
        });
        Ok(MirOperand::Temp(result))
    }

    fn fresh_block(&mut self) -> usize {
        let id = self.blocks.len();
        self.blocks.push(MirBlock {
            id,
            instructions: Vec::new(),
            terminator: None,
        });
        id
    }

    fn fresh_temp(&mut self, ty: ValueType) -> usize {
        let id = self.temp_types.len();
        self.temp_types.push(ty);
        id
    }

    fn emit(&mut self, instruction: MirInstruction) {
        self.blocks[self.current]
            .instructions
            .push(instruction);
    }

    fn set_terminator(&mut self, terminator: MirTerminator) -> Result<()> {
        if self.blocks[self.current].terminator.is_some() {
            return Ok(());
        }
        self.blocks[self.current].terminator = Some(terminator);
        Ok(())
    }

    fn ensure_jump(&mut self, target: usize) -> Result<()> {
        if self.blocks[self.current].terminator.is_none() {
            self.set_terminator(MirTerminator::Jump(target))?;
        }
        Ok(())
    }
}

fn constant(literal: &Literal, ty: &ValueType) -> Result<MirConstant> {
    match literal {
        Literal::Integer(value) => match ty {
            ValueType::I32 => i32::try_from(*value)
                .map(MirConstant::I32)
                .map_err(|_| MathlogError::new("i32 literal overflow during MIR lowering")),
            ValueType::I64 => Ok(MirConstant::I64(*value)),
            ValueType::U8 => u8::try_from(*value)
                .map(MirConstant::U8)
                .map_err(|_| MathlogError::new("u8 literal overflow during MIR lowering")),
            _ => match i32::try_from(*value) {
                Ok(value) => Ok(MirConstant::I32(value)),
                Err(_) => Ok(MirConstant::I64(*value)),
            },
        },
        Literal::Float(value) => Ok(MirConstant::F64(*value)),
        Literal::Bool(value) => Ok(MirConstant::Bool(*value)),
        Literal::String(value) => Ok(MirConstant::String(value.clone())),
    }
}

impl MirModule {
    pub fn render(&self) -> String {
        let mut output = self.module.render();
        for function in &self.functions {
            output.push('\n');
            output.push_str(&function.render());
        }
        output
    }
}

impl MirFunction {
    pub fn render(&self) -> String {
        let params = self
            .params
            .iter()
            .map(|parameter| format!("${}: {}", parameter.name, parameter.ty.name()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut output = format!("fn {}({})", self.name, params);
        if let Some(return_type) = &self.return_type {
            output.push_str(&format!(" -> {}", return_type.name()));
        }
        output.push_str(" {\n");
        for block in &self.blocks {
            output.push_str(&format!("block{}:\n", block.id));
            for instruction in &block.instructions {
                output.push_str("  ");
                output.push_str(&instruction.render());
                output.push('\n');
            }
            if let Some(terminator) = &block.terminator {
                output.push_str("  ");
                output.push_str(&terminator.render());
                output.push('\n');
            }
        }
        output.push_str("}\n");
        output
    }
}

impl MirInstruction {
    fn render(&self) -> String {
        match self {
            Self::Let {
                name,
                ty,
                mutable,
                value,
            } => format!(
                "let {}${}: {} = {};",
                if *mutable { "mut " } else { ""},
                name,
                ty.name(),
                value.render()
            ),
            Self::Assign { name, value } => format!("${name} = {};", value.render()),
            Self::Convert {
                result,
                target,
                operand,
            } => format!(
                "%{result} = convert {} to {};",
                operand.render(),
                target.name()
            ),
            Self::Phi {
                result,
                ty,
                incoming,
            } => format!(
                "%{result}: {} = phi [{}];",
                ty.name(),
                incoming
                    .iter()
                    .map(|(operand, block)| format!("{} @block{}", operand.render(), block))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Unary {
                result,
                op,
                operand,
                ty,
            } => format!(
                "%{result}: {} = {}({});",
                ty.name(),
                format!("{op:?}").to_uppercase(),
                operand.render()
            ),
            Self::Binary {
                result,
                op,
                left,
                right,
                ty,
            } => format!(
                "%{result}: {} = {} {} {};",
                ty.name(),
                left.render(),
                format!("{op:?}").to_uppercase(),
                right.render()
            ),
            Self::Call {
                result,
                function,
                args,
                ty,
            } => format!(
                "%{result}: {} = call {}({});",
                ty.name(),
                function,
                args.iter().map(Self::render_operand).collect::<Vec<_>>().join(", ")
            ),
            Self::Array {
                result,
                element_type,
                elements,
                ty,
            } => format!(
                "%{result}: {} = array<{}> [{}];",
                ty.name(),
                element_type.name(),
                elements.iter().map(Self::render_operand).collect::<Vec<_>>().join(", ")
            ),
            Self::Index {
                result,
                target,
                index,
                ty,
            } => format!(
                "%{result}: {} = index {}, {};",
                ty.name(),
                target.render(),
                index.render()
            ),
        }
    }

    fn render_operand(operand: &MirOperand) -> String {
        operand.render()
    }
}

impl MirOperand {
    fn render(&self) -> String {
        match self {
            Self::Constant(constant) => match constant {
                MirConstant::I32(value) => value.to_string(),
                MirConstant::I64(value) => value.to_string(),
                MirConstant::U8(value) => value.to_string(),
                MirConstant::F64(value) => value.to_string(),
                MirConstant::Bool(value) => value.to_string(),
                MirConstant::String(value) => format!("{value:?}"),
            },
            Self::Local(name) => format!("${name}"),
            Self::Temp(id) => format!("%{id}"),
            Self::Nil => "nil".to_string(),
        }
    }
}

impl MirTerminator {
    fn render(&self) -> String {
        match self {
            Self::Return(Some(value)) => format!("return {};", value.render()),
            Self::Return(None) => "return;".to_string(),
            Self::Jump(block) => format!("jump block{block};"),
            Self::Branch {
                condition,
                then_block,
                else_block,
            } => format!(
                "branch {}, block{}, block{};",
                condition.render(),
                then_block,
                else_block
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse;
    use crate::semantic::analyze;
    use crate::type_checker::check;

    fn lower_source(source: &str) -> Result<MirModule> {
        let program = parse(source)?;
        let semantic = analyze(&program)?;
        let types = check(&program, &semantic)?;
        lower(&program, &types)
    }

    #[test]
    fn lowers_expressions_and_control_flow() {
        let module = lower_source(
            "fn main() -> i32 { let mut x: i64 = 1; while x < 3 { x = x + 1; } if x == 3 { return 0; } return 1; }",
        )
        .unwrap();
        assert_eq!(module.functions.len(), 1);
        let rendered = module.render();
        assert!(rendered.contains("branch"));
        assert!(rendered.contains("jump"));
        assert!(rendered.contains("ADD"));
    }

    #[test]
    fn lowers_arrays_calls_and_conversions() {
        let module = lower_source(
            "fn main() -> i32 { let values = [1, 2]; print(len(values)); return 0; }",
        )
        .unwrap();
        let rendered = module.render();
        assert!(rendered.contains("array<i32>"));
        assert!(rendered.contains("call len"));
    }

    #[test]
    fn preserves_short_circuit_with_phi_nodes() {
        let module = lower_source(
            "fn main() -> i32 { if false && true { return 1; } return 0; }",
        )
        .unwrap();
        assert!(module.render().contains("phi"));
    }
}
