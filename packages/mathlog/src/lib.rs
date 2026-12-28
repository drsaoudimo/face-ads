pub mod a1;
pub mod ast;
pub mod error;
pub mod interpreter;
pub mod lexer;
pub mod mir;
pub mod parser;
pub mod semantic;
pub mod span;
pub mod type_checker;
pub mod value;

pub use error::{MathlogError, Result};
pub use interpreter::Interpreter;
pub use parser::{parse, parse_expression_source};
pub use semantic::SemanticInfo;
pub use type_checker::{TypeInfo, ValueType};
pub use value::Value;

use ast::Program;

#[derive(Clone, Debug)]
pub struct Analysis {
    pub semantic: SemanticInfo,
    pub types: TypeInfo,
    pub mir: mir::MirModule,
}

/// Run the complete bootstrap front end through MIR lowering.
pub fn analyze_program(program: &Program) -> Result<Analysis> {
    let semantic = semantic::analyze(program)?;
    let types = type_checker::check(program, &semantic)?;
    let mir = mir::lower(program, &types)?;
    Ok(Analysis {
        semantic,
        types,
        mir,
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct RunResult {
    pub value: Value,
    pub output: String,
}

/// Parse and execute a complete Mathlog source file.
pub fn run_source(source: &str) -> Result<RunResult> {
    let program = parse(source)?;
    run_program(&program)
}

/// Execute an already parsed program with a fresh interpreter.
pub fn run_program(program: &Program) -> Result<RunResult> {
    // Keep execution behind the same semantic and type-checking front end as
    // `mlc check`; the interpreter remains the bootstrap execution backend.
    let _analysis = analyze_program(program)?;
    let mut interpreter = Interpreter::new();
    let value = interpreter.execute_program(program)?;
    Ok(RunResult {
        value,
        output: interpreter.take_output(),
    })
}

/// Evaluate one REPL input while preserving definitions in `interpreter`.
/// A trailing semicolon is added for expression/let shorthand when needed.
pub fn eval_repl_line(interpreter: &mut Interpreter, source: &str) -> Result<Value> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Ok(Value::Nil);
    }
    let mut input = source.to_string();
    if !trimmed.ends_with(';') && !trimmed.ends_with('}') {
        input.push(';');
    }
    let program = parse(&input)?;
    interpreter.execute_repl(&program)
}

/// Render a diagnostic with line and column information for CLI users.
pub fn format_diagnostic(source: &str, error: &MathlogError) -> String {
    let Some(span) = error.span else {
        return error.to_string();
    };
    let start = span.start.min(source.len());
    let line_start = source[..start].rfind('\n').map_or(0, |index| index + 1);
    let line_end = source[start..]
        .find('\n')
        .map_or(source.len(), |index| start + index);
    let line = source[..start].bytes().filter(|byte| *byte == b'\n').count() + 1;
    let column = source[line_start..start].chars().count() + 1;
    let source_line = &source[line_start..line_end];
    let line_label = format!("{:>width$}", line, width = line.to_string().len());
    let blank_gutter = " ".repeat(line_label.len());
    let caret_padding = " ".repeat(column.saturating_sub(1));
    format!(
        "error: {}\n  --> {}:{}\n{} |\n{} | {}\n{} | {}^",
        error.message,
        line,
        column,
        blank_gutter,
        line_label,
        source_line,
        blank_gutter,
        caret_padding
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_a_complete_program() {
        let result = run_source(
            "fn main() -> i32 { let x: f64 = 25.5; let y: f64 = 10.5; print(x * y); return 0; }",
        )
        .unwrap();
        assert_eq!(result.output, "267.75\n");
        assert_eq!(result.value, Value::I32(0));
    }

    #[test]
    fn for_loop_runs_with_break_continue_and_nested() {
        let result = run_source(
            "fn main() -> i32 { let mut s: i32 = 0; for i in 0..5 { s = s + i; } print(s); \
             let mut t: i32 = 0; for j in 1..=5 { t = t + j; } print(t); \
             let mut e: i32 = 0; for k in 0..10 { if k % 2 == 1 { continue; } if k == 8 { break; } e = e + k; } print(e); \
             return 0; }",
        )
        .unwrap();
        assert_eq!(result.output, "10\n15\n12\n");
        assert_eq!(result.value, Value::I32(0));
    }

    #[test]
    fn for_loop_variable_is_immutable() {
        let program = parse(
            "fn main() -> i32 { for i in 0..3 { i = 99; } return 0; }",
        )
        .unwrap();
        assert!(analyze_program(&program).is_err());
        assert!(run_source("fn main() -> i32 { for i in 0..3 { i = 99; } return 0; }").is_err());
    }

    #[test]
    fn compound_assignment_works() {
        let result = run_source(
            "fn main() -> i32 { let mut x: i32 = 1; x += 2; x *= 3; x -= 4; x /= 2; x %= 3; print(x); return 0; }",
        )
        .unwrap();
        assert_eq!(result.output, "2\n");
        assert_eq!(result.value, Value::I32(0));
    }

    #[test]
    fn foreach_over_array_works() {
        let result = run_source(
            "fn main() -> i32 { let fruits = [\"a\", \"b\", \"c\"]; let mut n: i32 = 0; foreach f in fruits { n = n + 1; } print(n); \
             let mut evens: i32 = 0; foreach v in [1, 2, 3, 4, 5, 6] { if v % 2 == 1 { continue; } if v == 6 { break; } evens = evens + v; } print(evens); \
             let mut acc: i32 = 0; foreach x in [1, 2, 3, 4] { acc += x; } print(acc); return 0; }",
        )
        .unwrap();
        assert_eq!(result.output, "3\n6\n10\n");
        assert_eq!(result.value, Value::I32(0));
    }

    #[test]
    fn repl_preserves_bindings() {
        let mut interpreter = Interpreter::new();
        eval_repl_line(&mut interpreter, "let mut x = 2").unwrap();
        let value = eval_repl_line(&mut interpreter, "x = x + 3").unwrap();
        assert_eq!(value, Value::I32(5));
        assert_eq!(eval_repl_line(&mut interpreter, "x").unwrap(), Value::I32(5));
    }

    #[test]
    fn front_end_rejects_errors_before_execution() {
        let program = parse("let x: i32 = 1.0;").unwrap();
        assert!(analyze_program(&program).is_err());
        assert!(run_source("let x: i32 = 1.0;").is_err());
    }

    #[test]
    fn diagnostic_contains_line_and_column() {
        let source = "let x = ;\n";
        let error = parse(source).unwrap_err();
        let rendered = format_diagnostic(source, &error);
        assert!(rendered.contains("--> 1:9"), "{rendered}");
    }
}
