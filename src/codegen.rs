use alloc::borrow::ToOwned as _;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use inkwell::FloatPredicate;
use inkwell::basic_block::BasicBlock;
use inkwell::builder::Builder;
pub use inkwell::context::Context;
use inkwell::module::Module;
use inkwell::types::BasicMetadataTypeEnum;
use inkwell::values::{AnyValue as _, BasicMetadataValueEnum, FloatValue, FunctionValue};

use crate::ast::{ANON_EXPR, Expr, Function, Prototype};
use crate::error::CodegenError;

/// Lowers Kaleidoscope AST nodes into an LLVM [`Module`].
pub struct Codegen<'ctx> {
    context: &'ctx Context,
    /// top-level structure the LLVM IR uses to contain code
    module:  Module<'ctx>,
}

impl<'ctx> Codegen<'ctx> {
    #[must_use]
    pub fn new(context: &'ctx Context) -> Self {
        Self { context, module: context.create_module("klang") }
    }

    /// The whole module as textual IR.
    #[must_use]
    pub fn print_module(&self) -> String { self.module.print_to_string().to_string() }

    /// Declares a function signature `double name(double, ...)` in the module,
    /// or returns an existing matching declaration.
    ///
    /// # Errors
    ///
    /// Returns [`CodegenError`] if:
    /// - Two or more parameters share the same name
    ///   ([`CodegenError::DuplicateParameter`]).
    /// - A function with the same name already exists in the module with a
    ///   different parameter count ([`CodegenError::SignatureMismatch`]).
    fn codegen_prototype(
        &self,
        proto: &Prototype<'_>,
    ) -> Result<FunctionValue<'ctx>, CodegenError> {
        let func_name: &str = &proto.name;
        for (idx, arg) in proto.args.iter().enumerate() {
            if proto.args[..idx].contains(arg) {
                return Err(CodegenError::DuplicateParameter {
                    function:  func_name.to_owned(),
                    parameter: (*arg).to_owned(),
                });
            }
        }

        if let Some(func) = self.module.get_function(func_name) {
            if func.count_params() as usize != proto.args.len() {
                return Err(CodegenError::SignatureMismatch(func_name.to_owned()));
            }
            return Ok(func);
        }

        let f64_type = self.context.f64_type();
        let params = alloc::vec![BasicMetadataTypeEnum::from(f64_type); proto.args.len()];
        let fn_type = f64_type.fn_type(&params, false);
        let func = self.module.add_function(func_name, fn_type, None);

        set_param_names(func, &proto.args);

        Ok(func)
    }

    /// Generates LLVM IR for a function definition or `extern` prototype.
    ///
    /// Validates that the function is not already defined, binds parameter
    /// names, and lowers the body into an entry basic block. If body generation
    /// fails, any partially constructed function state is rolled back before
    /// returning.
    ///
    /// Anonymous top-level expressions (`ANON_EXPR`) are deleted from the
    /// module after their IR is rendered so they do not pollute subsequent
    /// codegen.
    ///
    /// # Errors
    ///
    /// Returns [`CodegenError`] if:
    /// - The function signature conflicts with an existing declaration, or a
    ///   body already exists ([`CodegenError::Redefinition`]).
    /// - Lowering the body fails due to unknown identifiers, argument count
    ///   mismatches, or unimplemented language features
    ///   ([`CodegenError::InFunction`]).
    /// - Cleanup of a failed function body encounters an internal LLVM state
    ///   error.
    pub fn codegen_function(&mut self, function: &Function<'_>) -> Result<String, CodegenError> {
        let Function { proto, body } = function;
        let Some(body) = body else {
            let prototype = self.codegen_prototype(proto)?;
            return Ok(print_func(prototype));
        };

        let func_name: &str = &proto.name;
        let has_prior_declaration = self.module.get_function(func_name).is_some();
        let llvm_func = self.codegen_prototype(proto)?;

        if llvm_func.count_basic_blocks() != 0 {
            return Err(CodegenError::Redefinition(func_name.to_owned()));
        }

        // Re-apply parameter names in case an earlier `extern` declaration used
        // different ones.
        set_param_names(llvm_func, &proto.args);

        let entry = self.context.append_basic_block(llvm_func, "entry");
        if let Err(error) = self.codegen_body(llvm_func, entry, &proto.args, body) {
            discard_partial_func(llvm_func, entry, has_prior_declaration)?;

            // The anonymous name is internal, so don't show it to users.
            return Err(if func_name == ANON_EXPR {
                error
            } else {
                CodegenError::InFunction {
                    function: func_name.to_owned(),
                    error:    Box::new(error),
                }
            });
        }

        let ir = print_func(llvm_func);
        if func_name == ANON_EXPR {
            // SAFETY: Anonymous top-level expressions have no external callers,
            // and `llvm_function` is not accessed after deletion.
            unsafe { llvm_func.delete() };
        }

        Ok(ir)
    }

    fn codegen_body(
        &self,
        func: FunctionValue<'ctx>,
        entry: BasicBlock<'ctx>,
        args: &[&str],
        body: &Expr<'_>,
    ) -> Result<(), CodegenError> {
        let scope = FunctionScope::new(self, func, entry, args);
        let value = scope.codegen_expr(body)?;

        let _ = scope.builder.build_return(Some(&value))?;
        if !func.verify(false) {
            return Err(CodegenError::Internal("LLVM rejected the generated IR"));
        }
        Ok(())
    }
}

struct FunctionScope<'m, 'ctx, 'a> {
    codegen:   &'m Codegen<'ctx>,
    builder:   Builder<'ctx>,
    variables: BTreeMap<&'a str, FloatValue<'ctx>>,
}

impl<'m, 'ctx, 'a> FunctionScope<'m, 'ctx, 'a> {
    fn new(
        codegen: &'m Codegen<'ctx>,
        function: FunctionValue<'ctx>,
        entry: BasicBlock<'ctx>,
        args: &[&'a str],
    ) -> Self {
        let builder = codegen.context.create_builder();
        builder.position_at_end(entry);
        let variables = args
            .iter()
            .copied()
            .zip(function.get_param_iter().map(|param| param.into_float_value()))
            .collect();
        Self { codegen, builder, variables }
    }

    /// `ExprAST::codegen`
    fn codegen_expr(&self, expr: &Expr<'_>) -> Result<FloatValue<'ctx>, CodegenError> {
        match expr {
            Expr::Number(value) => Ok(self.codegen_number_expr(*value)),
            Expr::Variable(name) => self.codegen_variable_expr(name),
            Expr::Binary { op, lhs, rhs } => self.codegen_binary_expr(*op, lhs, rhs),
            Expr::Call { callee, args } => self.codegen_call_expr(callee, args),
            _ => Err(CodegenError::Unsupported("codegen on this expr is not supported yet")),
        }
    }

    fn codegen_number_expr(&self, value: f64) -> FloatValue<'ctx> {
        self.codegen.context.f64_type().const_float(value)
    }

    fn codegen_variable_expr(&self, name: &str) -> Result<FloatValue<'ctx>, CodegenError> {
        self.variables
            .get(name)
            .copied()
            .ok_or_else(|| CodegenError::UnknownVariable(name.to_owned()))
    }

    fn codegen_binary_expr(
        &self,
        op: char,
        lhs: &Expr<'_>,
        rhs: &Expr<'_>,
    ) -> Result<FloatValue<'ctx>, CodegenError> {
        let lhs = self.codegen_expr(lhs)?;
        let rhs = self.codegen_expr(rhs)?;
        let builder = &self.builder;

        Ok(match op {
            '+' => builder.build_float_add(lhs, rhs, "addtmp")?,
            '-' => builder.build_float_sub(lhs, rhs, "subtmp")?,
            '*' => builder.build_float_mul(lhs, rhs, "multmp")?,
            '<' => {
                let bit = builder.build_float_compare(FloatPredicate::ULT, lhs, rhs, "cmptmp")?;
                // Convert bool 0/1 to double 0.0 or 1.0
                let double = self.codegen.context.f64_type();
                builder.build_unsigned_int_to_float(bit, double, "booltmp")?
            }
            _ => return Err(CodegenError::InvalidOperator(op)),
        })
    }

    fn codegen_call_expr(
        &self,
        callee: &str,
        args: &[Expr<'_>],
    ) -> Result<FloatValue<'ctx>, CodegenError> {
        let func = self
            .codegen
            .module
            .get_function(callee)
            .ok_or_else(|| CodegenError::UnknownFunction(callee.to_owned()))?;

        let (actual, expected) = (args.len(), func.count_params() as usize);
        if expected != actual {
            return Err(CodegenError::ArgumentCount {
                callee: callee.to_owned(),
                expected,
                actual,
            });
        }

        let values = args
            .iter()
            .map(|arg| self.codegen_expr(arg).map(BasicMetadataValueEnum::from))
            .collect::<Result<Vec<_>, _>>()?;

        let call = self.builder.build_call(func, &values, "calltmp")?;
        let value = call
            .try_as_basic_value()
            .basic()
            .ok_or(CodegenError::Internal("call returned no value"))?;

        Ok(value.into_float_value())
    }
}

fn set_param_names(function: FunctionValue<'_>, names: &[&str]) {
    // Clear first, so reordered names don't collide and get suffixes.
    for param in function.get_param_iter() {
        param.set_name("");
    }
    for (param, name) in function.get_param_iter().zip(names) {
        param.set_name(name);
    }
}

/// Cleans up a partially constructed function body during failed codegen.
///
/// If `has_prior_declaration` is `true` (e.g., from an `extern` declaration),
/// only `entry_block` is removed so existing call sites keep a valid function
/// symbol. Otherwise, the entire `function` is deleted from the module.
///
/// # Errors
///
/// Returns [`CodegenError::Internal`] if `entry_block` has no parent function
/// when attempting to delete it.
fn discard_partial_func(
    func: FunctionValue<'_>,
    entry: BasicBlock<'_>,
    has_prior_declaration: bool,
) -> Result<(), CodegenError> {
    if has_prior_declaration {
        // SAFETY: Existing callers may reference `function`, so we preserve the
        // declaration and only remove its body. `entry_block` is not used
        // again.
        unsafe {
            entry.delete().map_err(|()| CodegenError::Internal("entry block has no parent"))?;
        }
    } else {
        // SAFETY: `function` was freshly created and has no external
        // references. Neither `function` nor `entry_block` is accessed after
        // deletion.
        unsafe {
            func.delete();
        }
    }
    Ok(())
}

fn print_func(func: FunctionValue<'_>) -> String { func.print_to_string().to_string() }

#[cfg(test)]
mod tests {
    use alloc::format;

    use super::*;
    use crate::lexer::Lexer;
    use crate::parser::Parser;

    /// Compile every item, keeping each result.
    fn compile(codegen: &mut Codegen<'_>, source: &str) -> Vec<Result<String, String>> {
        let program = Parser::new(Lexer::new(source)).parse_program().expect("parse error");
        program
            .0
            .iter()
            .map(|f| codegen.codegen_function(f).map_err(|e| format!("{e:#}")))
            .collect()
    }

    fn last(source: &str) -> Result<String, String> {
        let context = Context::create();
        compile(&mut Codegen::new(&context), source).pop().expect("no items")
    }

    fn ok(source: &str, wanted: &[&str]) {
        let ir = last(source).expect("codegen error");
        for part in wanted {
            assert!(ir.contains(part), "missing {part:?} in:\n{ir}");
        }
    }

    fn fails(source: &str, wanted: &str) {
        let error = last(source).expect_err("expected an error");
        assert!(error.contains(wanted), "{error}");
    }

    #[test]
    fn arithmetic_and_comparison() {
        ok("def f(a b) a*a + 2*a*b - b", &["fmul double %a, %a", "%addtmp", "%subtmp"]);
        ok("def f(a b) a < b", &["fcmp ult double %a, %b", "uitofp i1 %cmptmp to double"]);
    }

    #[test]
    fn constants_are_folded_by_the_builder() { ok("4 + 5", &["ret double 9.0"]); }

    #[test]
    fn calls_externs_and_recursion() {
        ok("extern cos(x); cos(1.234)", &["call double @cos("]);
        ok("def f(x) f(x - 1)", &["call double @f(double %subtmp)"]);
        ok("extern f(a b); def f(b a) b - a", &["(double %b, double %a)", "fsub double %b, %a"]);
    }

    #[test]
    fn semantic_errors() {
        assert_eq!(last("y"), Err("unknown variable name `y`".into()));
        fails("g(1)", "unknown function `g`");
        fails("def f(x) x; f(1, 2)", "takes 1 argument, got 2");
        fails("def f(x) x; def f(x) x", "cannot be redefined");
        fails("extern f(x); def f(x y) x", "different number of parameters");
        fails("def f(x x) x", "duplicate parameter");
        fails("def f(x) x = 1", "invalid binary operator `=`");
        fails("def f(x) if x then 1 else 2", "not supported yet");
    }

    #[test]
    fn a_failed_body_leaves_no_trace_or_only_the_declaration() {
        let context = Context::create();
        let mut codegen = Codegen::new(&context);
        drop(compile(&mut codegen, "def bad(x) x + nope"));
        assert!(!codegen.print_module().contains("@bad"));

        drop(compile(&mut codegen, "extern f(x); def g(x) f(x); def f(x) nope"));
        assert!(codegen.print_module().contains("declare double @f(double"));
        assert!(compile(&mut codegen, "def f(x) x").pop().is_some_and(|r| r.is_ok()));
    }

    #[test]
    fn anonymous_expressions_do_not_accumulate() {
        let context = Context::create();
        let mut codegen = Codegen::new(&context);
        assert!(compile(&mut codegen, "1; 2").iter().all(Result::is_ok));
        assert!(!codegen.print_module().contains(ANON_EXPR));
    }
}
