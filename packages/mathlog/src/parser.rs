use crate::ast::{
    BinaryOp, Expr, Function, Literal, Param, Program, Stmt, Type, UnaryOp,
};
use crate::error::{MathlogError, Result};
use crate::lexer::{lex, Token, TokenKind};
use crate::span::Span;
use std::mem::discriminant;

pub fn parse(source: &str) -> Result<Program> {
    Parser::new(lex(source)?).parse_program()
}

pub fn parse_expression_source(source: &str) -> Result<Expr> {
    let mut parser = Parser::new(lex(source)?);
    let expression = parser.parse_expression()?;
    parser.expect(TokenKind::Eof, "end of expression")?;
    Ok(expression)
}

pub struct Parser {
    tokens: Vec<Token>,
    current: usize,
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Self { tokens, current: 0 }
    }

    pub fn parse_program(mut self) -> Result<Program> {
        let start = self.peek().span.start;
        let mut module = None;
        if self.consume(&TokenKind::Module) {
            let name = self.expect_identifier("module name")?;
            module = Some(name.0);
            self.expect(TokenKind::Semicolon, "';' after module declaration")?;
        }

        let mut statements = Vec::new();
        while !self.check(&TokenKind::Eof) {
            statements.push(self.parse_statement()?);
        }
        let end = self.peek().span.end;
        Ok(Program {
            module,
            statements,
            span: Span::new(start, end),
        })
    }

    fn parse_statement(&mut self) -> Result<Stmt> {
        if self.check(&TokenKind::Fn) {
            return self.parse_function().map(Stmt::Function);
        }
        if self.check(&TokenKind::Let) {
            return self.parse_let();
        }
        if self.check(&TokenKind::If) {
            return self.parse_if();
        }
        if self.check(&TokenKind::While) {
            return self.parse_while();
        }
        if self.check(&TokenKind::For) {
            return self.parse_for();
        }
        if self.check(&TokenKind::Foreach) {
            return self.parse_foreach();
        }
        if self.check(&TokenKind::Return) {
            return self.parse_return();
        }
        if self.check(&TokenKind::Break) {
            let token = self.advance();
            self.expect(TokenKind::Semicolon, "';' after break")?;
            return Ok(Stmt::Break {
                span: token.span.merge(self.previous().span),
            });
        }
        if self.check(&TokenKind::Continue) {
            let token = self.advance();
            self.expect(TokenKind::Semicolon, "';' after continue")?;
            return Ok(Stmt::Continue {
                span: token.span.merge(self.previous().span),
            });
        }
        if self.check(&TokenKind::Mut) {
            return Err(self.error_here("'mut' is only allowed after 'let'"));
        }

        let expression = self.parse_expression()?;
        self.expect(TokenKind::Semicolon, "';' after expression")?;
        Ok(Stmt::Expr(expression))
    }

    fn parse_function(&mut self) -> Result<Function> {
        let fn_token = self.expect(TokenKind::Fn, "'fn'")?;
        let (name, name_span) = self.expect_identifier("function name")?;
        self.expect(TokenKind::LeftParen, "'(' after function name")?;
        let mut params = Vec::new();
        if !self.check(&TokenKind::RightParen) {
            loop {
                let (param_name, param_name_span) =
                    self.expect_identifier("parameter name")?;
                self.expect(TokenKind::Colon, "':' after parameter name")?;
                let ty = self.parse_type()?;
                let span = param_name_span.merge(self.previous().span);
                params.push(Param {
                    name: param_name,
                    ty,
                    span,
                });
                if !self.consume(&TokenKind::Comma) {
                    break;
                }
                if self.check(&TokenKind::RightParen) {
                    break;
                }
            }
        }
        self.expect(TokenKind::RightParen, "')' after parameters")?;
        let return_type = if self.consume(&TokenKind::Arrow) {
            Some(self.parse_type()?)
        } else {
            None
        };
        let (body, body_span) = self.parse_block()?;
        let span = fn_token.span.merge(body_span);
        // Keep the name span in the function's diagnostic context without
        // adding another field to the public AST.
        let _ = name_span;
        Ok(Function {
            name,
            params,
            return_type,
            body,
            span,
        })
    }

    fn parse_let(&mut self) -> Result<Stmt> {
        let let_token = self.expect(TokenKind::Let, "'let'")?;
        let mutable = self.consume(&TokenKind::Mut);
        let (name, name_span) = self.expect_identifier("variable name")?;
        let ty = if self.consume(&TokenKind::Colon) {
            Some(self.parse_type()?)
        } else {
            None
        };
        self.expect(TokenKind::Equal, "'=' in let declaration")?;
        let value = self.parse_expression()?;
        self.expect(TokenKind::Semicolon, "';' after let declaration")?;
        let span = let_token.span.merge(self.previous().span);
        Ok(Stmt::Let {
            name,
            name_span,
            ty,
            mutable,
            value,
            span,
        })
    }

    fn parse_if(&mut self) -> Result<Stmt> {
        let if_token = self.expect(TokenKind::If, "'if'")?;
        let parenthesized = self.consume(&TokenKind::LeftParen);
        let condition = self.parse_expression()?;
        if parenthesized {
            self.expect(TokenKind::RightParen, "')' after if condition")?;
        }
        let (then_branch, then_span) = self.parse_block()?;
        let mut end_span = then_span;
        let else_branch = if self.consume(&TokenKind::Else) {
            if self.check(&TokenKind::If) {
                let else_if = self.parse_if()?;
                end_span = else_if.span();
                Some(vec![else_if])
            } else {
                let (branch, branch_span) = self.parse_block()?;
                end_span = branch_span;
                Some(branch)
            }
        } else {
            None
        };
        Ok(Stmt::If {
            condition,
            then_branch,
            else_branch,
            span: if_token.span.merge(end_span),
        })
    }

    fn parse_while(&mut self) -> Result<Stmt> {
        let while_token = self.expect(TokenKind::While, "'while'")?;
        let parenthesized = self.consume(&TokenKind::LeftParen);
        let condition = self.parse_expression()?;
        if parenthesized {
            self.expect(TokenKind::RightParen, "')' after while condition")?;
        }
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::While {
            condition,
            body,
            span: while_token.span.merge(body_span),
        })
    }

    fn parse_for(&mut self) -> Result<Stmt> {
        let for_token = self.expect(TokenKind::For, "'for'")?;
        let var = self.expect_identifier("loop variable")?;
        self.expect(TokenKind::In, "'in' after loop variable")?;
        let start = self.parse_expression()?;
        let inclusive = if self.consume(&TokenKind::DotDotEq) {
            true
        } else {
            self.expect(TokenKind::DotDot, "'..' or '..=' after start expression")?;
            false
        };
        let end = self.parse_expression()?;
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::For {
            var: var.0,
            var_span: var.1,
            start: Box::new(start),
            end: Box::new(end),
            inclusive,
            body,
            span: for_token.span.merge(body_span),
        })
    }

    fn parse_foreach(&mut self) -> Result<Stmt> {
        let foreach_token = self.expect(TokenKind::Foreach, "'foreach'")?;
        let var = self.expect_identifier("loop variable")?;
        self.expect(TokenKind::In, "'in' after loop variable")?;
        let array = self.parse_expression()?;
        let (body, body_span) = self.parse_block()?;
        Ok(Stmt::Foreach {
            var: var.0,
            var_span: var.1,
            array: Box::new(array),
            body,
            span: foreach_token.span.merge(body_span),
        })
    }

    fn parse_return(&mut self) -> Result<Stmt> {
        let return_token = self.expect(TokenKind::Return, "'return'")?;
        let value = if self.check(&TokenKind::Semicolon) || self.check(&TokenKind::RightBrace) {
            None
        } else {
            Some(self.parse_expression()?)
        };
        self.expect(TokenKind::Semicolon, "';' after return statement")?;
        Ok(Stmt::Return {
            value,
            span: return_token.span.merge(self.previous().span),
        })
    }

    fn parse_block(&mut self) -> Result<(Vec<Stmt>, Span)> {
        let open = self.expect(TokenKind::LeftBrace, "'{' to start block")?;
        let mut statements = Vec::new();
        while !self.check(&TokenKind::RightBrace) {
            if self.check(&TokenKind::Eof) {
                return Err(self.error_here("unterminated block; expected '}'"));
            }
            statements.push(self.parse_statement()?);
        }
        let close = self.expect(TokenKind::RightBrace, "'}' to end block")?;
        Ok((statements, open.span.merge(close.span)))
    }

    fn parse_type(&mut self) -> Result<Type> {
        let token = self.advance();
        if let TokenKind::Ident(name) = token.kind {
            if let Some(ty) = Type::from_name(&name) {
                return Ok(ty);
            }
            return Err(MathlogError::at(
                format!("unknown type '{name}'; bootstrap supports i32, i64, u8, f64, bool and string"),
                token.span,
            ));
        }
        Err(MathlogError::at("expected a type name", token.span))
    }

    fn parse_expression(&mut self) -> Result<Expr> {
        self.parse_assignment()
    }

    fn parse_assignment(&mut self) -> Result<Expr> {
        let target = self.parse_or()?;
        let compound = match self.peek().kind {
            TokenKind::PlusEq => Some(BinaryOp::Add),
            TokenKind::MinusEq => Some(BinaryOp::Subtract),
            TokenKind::StarEq => Some(BinaryOp::Multiply),
            TokenKind::SlashEq => Some(BinaryOp::Divide),
            TokenKind::PercentEq => Some(BinaryOp::Remainder),
            _ => None,
        };
        if let Some(op) = compound {
            let (name, var_span) = match &target {
                Expr::Variable { name, span } => (name.clone(), *span),
                _ => return Err(self.error_here("compound assignment target must be a variable")),
            };
            self.advance(); // consume the compound operator
            let value = self.parse_assignment()?;
            let span = var_span.merge(value.span());
            let rhs = Expr::Binary { op, left: Box::new(target), right: Box::new(value), span };
            return Ok(Expr::Assign {
                target: Box::new(Expr::Variable { name, span: var_span }),
                value: Box::new(rhs),
                span,
            });
        }
        if self.consume(&TokenKind::Equal) {
            let value = self.parse_assignment()?;
            let span = target.span().merge(value.span());
            Ok(Expr::Assign {
                target: Box::new(target),
                value: Box::new(value),
                span,
            })
        } else {
            Ok(target)
        }
    }

    fn parse_or(&mut self) -> Result<Expr> {
        self.parse_left_associative(Self::parse_and, &[TokenKind::PipePipe], |op| {
            if op == TokenKind::PipePipe {
                BinaryOp::Or
            } else {
                unreachable!()
            }
        })
    }

    fn parse_and(&mut self) -> Result<Expr> {
        self.parse_left_associative(Self::parse_equality, &[TokenKind::AmpAmp], |op| {
            if op == TokenKind::AmpAmp {
                BinaryOp::And
            } else {
                unreachable!()
            }
        })
    }

    fn parse_equality(&mut self) -> Result<Expr> {
        self.parse_left_associative(
            Self::parse_comparison,
            &[TokenKind::EqualEqual, TokenKind::BangEqual],
            |op| match op {
                TokenKind::EqualEqual => BinaryOp::Equal,
                TokenKind::BangEqual => BinaryOp::NotEqual,
                _ => unreachable!(),
            },
        )
    }

    fn parse_comparison(&mut self) -> Result<Expr> {
        self.parse_left_associative(
            Self::parse_term,
            &[
                TokenKind::Less,
                TokenKind::LessEqual,
                TokenKind::Greater,
                TokenKind::GreaterEqual,
            ],
            |op| match op {
                TokenKind::Less => BinaryOp::Less,
                TokenKind::LessEqual => BinaryOp::LessEqual,
                TokenKind::Greater => BinaryOp::Greater,
                TokenKind::GreaterEqual => BinaryOp::GreaterEqual,
                _ => unreachable!(),
            },
        )
    }

    fn parse_term(&mut self) -> Result<Expr> {
        self.parse_left_associative(
            Self::parse_factor,
            &[TokenKind::Plus, TokenKind::Minus],
            |op| match op {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Subtract,
                _ => unreachable!(),
            },
        )
    }

    fn parse_factor(&mut self) -> Result<Expr> {
        self.parse_left_associative(
            Self::parse_unary,
            &[TokenKind::Star, TokenKind::Slash, TokenKind::Percent],
            |op| match op {
                TokenKind::Star => BinaryOp::Multiply,
                TokenKind::Slash => BinaryOp::Divide,
                TokenKind::Percent => BinaryOp::Remainder,
                _ => unreachable!(),
            },
        )
    }

    fn parse_left_associative(
        &mut self,
        next: fn(&mut Self) -> Result<Expr>,
        operators: &[TokenKind],
        map_operator: fn(TokenKind) -> BinaryOp,
    ) -> Result<Expr> {
        let mut expression = next(self)?;
        loop {
            let operator = self.peek().kind.clone();
            if !operators.iter().any(|candidate| discriminant(candidate) == discriminant(&operator)) {
                break;
            }
            self.advance();
            let right = next(self)?;
            let span = expression.span().merge(right.span());
            expression = Expr::Binary {
                op: map_operator(operator),
                left: Box::new(expression),
                right: Box::new(right),
                span,
            };
        }
        Ok(expression)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let operator = self.peek().kind.clone();
        let op = match operator {
            TokenKind::Bang => Some(UnaryOp::Not),
            TokenKind::Minus => Some(UnaryOp::Negate),
            TokenKind::Plus => Some(UnaryOp::Plus),
            _ => None,
        };
        if let Some(op) = op {
            let token = self.advance();
            let expression = self.parse_unary()?;
            let span = token.span.merge(expression.span());
            Ok(Expr::Unary {
                op,
                expr: Box::new(expression),
                span,
            })
        } else {
            self.parse_postfix()
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let mut expression = self.parse_primary()?;
        loop {
            if self.consume(&TokenKind::LeftParen) {
                let mut args = Vec::new();
                if !self.check(&TokenKind::RightParen) {
                    loop {
                        args.push(self.parse_expression()?);
                        if !self.consume(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightParen) {
                            break;
                        }
                    }
                }
                let close = self.expect(TokenKind::RightParen, "')' after arguments")?;
                let span = expression.span().merge(close.span);
                expression = Expr::Call {
                    callee: Box::new(expression),
                    args,
                    span,
                };
            } else if self.consume(&TokenKind::LeftBracket) {
                let index = self.parse_expression()?;
                let close = self.expect(TokenKind::RightBracket, "']' after index")?;
                let span = expression.span().merge(close.span);
                expression = Expr::Index {
                    target: Box::new(expression),
                    index: Box::new(index),
                    span,
                };
            } else {
                break;
            }
        }
        Ok(expression)
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let token = self.advance();
        let span = token.span;
        match token.kind {
            TokenKind::Integer(value) => Ok(Expr::Literal {
                value: Literal::Integer(value),
                span,
            }),
            TokenKind::Float(value) => Ok(Expr::Literal {
                value: Literal::Float(value),
                span,
            }),
            TokenKind::String(value) => Ok(Expr::Literal {
                value: Literal::String(value),
                span,
            }),
            TokenKind::True => Ok(Expr::Literal {
                value: Literal::Bool(true),
                span,
            }),
            TokenKind::False => Ok(Expr::Literal {
                value: Literal::Bool(false),
                span,
            }),
            TokenKind::Ident(name) => Ok(Expr::Variable { name, span }),
            TokenKind::LeftParen => {
                let expression = self.parse_expression()?;
                self.expect(TokenKind::RightParen, "')' after expression")?;
                Ok(expression)
            }
            TokenKind::LeftBracket => {
                let mut elements = Vec::new();
                if !self.check(&TokenKind::RightBracket) {
                    loop {
                        elements.push(self.parse_expression()?);
                        if !self.consume(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RightBracket) {
                            break;
                        }
                    }
                }
                let close = self.expect(TokenKind::RightBracket, "']' after array")?;
                Ok(Expr::Array {
                    elements,
                    span: span.merge(close.span),
                })
            }
            _ => Err(MathlogError::at("expected an expression", token.span)),
        }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.current]
    }

    fn previous(&self) -> &Token {
        &self.tokens[self.current.saturating_sub(1)]
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.current].clone();
        if self.current + 1 < self.tokens.len() {
            self.current += 1;
        }
        token
    }

    fn check(&self, kind: &TokenKind) -> bool {
        discriminant(&self.peek().kind) == discriminant(kind)
    }

    fn consume(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind, message: &str) -> Result<Token> {
        if self.check(&kind) {
            Ok(self.advance())
        } else {
            Err(self.error_here(message))
        }
    }

    fn expect_identifier(&mut self, message: &str) -> Result<(String, Span)> {
        let token = self.advance();
        match token.kind {
            TokenKind::Ident(name) => Ok((name, token.span)),
            _ => Err(MathlogError::at(message, token.span)),
        }
    }

    fn error_here(&self, message: &str) -> MathlogError {
        MathlogError::at(message, self.peek().span)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_function_and_control_flow() {
        let program = parse(
            "fn main() -> i32 { let mut x: i64 = 1; while x < 3 { x = x + 1; } if x == 3 { return 0; } return 1; }",
        )
        .unwrap();
        assert_eq!(program.statements.len(), 1);
        assert!(matches!(program.statements[0], Stmt::Function(_)));
    }

    #[test]
    fn respects_operator_precedence() {
        let expression = parse_expression_source("1 + 2 * 3 == 7").unwrap();
        assert!(matches!(expression, Expr::Binary { op: BinaryOp::Equal, .. }));
    }

    #[test]
    fn reports_missing_semicolon_with_a_span() {
        let error = parse("let x = 1").unwrap_err();
        assert!(error.span.is_some());
    }
}
