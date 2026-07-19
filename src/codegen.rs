use core::iter;
use std::collections::HashMap;

use crate::ast::{Expr, Function, Prototype};
use crate::error::CodegenError;
use crate::llvm::{
    self,
    Context,
    ExecutionEngine,
    FloatValue,
    FunctionValue,
    ModuleOps,
    Positioned,
    TargetMachine,
};

pub type SymbolTable<'ctx> = HashMap<String, FloatValue<'ctx>>;

/// the synthetic prototype wrapping a top-level expression.
pub const ANON_FN: &str = "__anon_expr";

pub struct CodeGen<'ctx> {
    pub context: &'ctx Context,
    /// The JIT execution engine — it owns the module (see
    /// `llvm::Module::into_execution_engine`); module-level operations
    /// (`add_function`, `get_function`, ...) go through `self.engine.module()`.
    pub engine: ExecutionEngine<'ctx>,
    /// the symbol table for the code aka `NamedValues`
    pub symbols: SymbolTable<'ctx>,
}

impl<'ctx> CodeGen<'ctx> {
    /// Builds a fresh `CodeGen`: a context-scoped module, JIT'd at
    /// `opt_level` (0-3), with its data layout set from the JIT's target
    /// data (matching the tutorial's setup).
    ///
    /// Callers must have already called `llvm::target::initialize_native()`
    /// exactly once for the process.
    pub fn new(
        context: &'ctx Context,
        module_name: &str,
        opt_level: u32,
    ) -> Result<Self, CodegenError> {
        let module = context.create_module(module_name);
        let engine = module.into_execution_engine(opt_level)?;
        let layout = engine.target_data_layout();
        engine.module().set_data_layout(&layout);
        Ok(Self { context, engine, symbols: SymbolTable::default() })
    }

    /// Optimizes the module, JIT-executes the given function (assumed to
    /// be a zero-argument `double()` — i.e. `__anon_expr`), returns its
    /// result, then removes the function from the module.
    pub fn run_anon(&self, fn_val: FunctionValue<'ctx>) -> Result<f64, CodegenError> {
        self.optimize()?;

        let name = fn_val.get_name();

        // SAFETY: `proto()` always emits exactly `double()` for zero-arg
        // anonymous top-level expressions, matching `call_anon_f64`'s
        // documented precondition.
        let result = unsafe { self.engine.call_anon_f64(&name) }?;

        // SAFETY: `fn_val` has no derived `BasicBlock`/`FloatValue` still
        // in use once we're done evaluating it.
        unsafe {
            fn_val.delete();
        }

        Ok(result)
    }

    /// Runs a standard optimization pipeline over the whole module.
    ///
    /// This is the modern `PassBuilder` equivalent of the tutorial's
    /// per-function `FunctionPassManager` (`InstCombine`, Reassociate,
    /// GVN, `SimplifyCFG`); the new-PM C API only exposes pass pipelines
    /// at module granularity.
    pub fn optimize(&self) -> Result<(), CodegenError> {
        let passes = "instcombine,reassociate,gvn,simplifycfg";
        let machine = TargetMachine::host()?;
        self.engine.module().run_passes(passes, &machine)?;
        Ok(())
    }

    pub fn func(&mut self, func: &Function) -> Result<FunctionValue<'ctx>, CodegenError> {
        let proto = &func.proto;

        let fn_val = match self.engine.module().get_function(&proto.name) {
            Some(existing) => {
                let actual = proto.args.len();
                let expected = existing.count_params();

                // Validate arity matches
                if expected != actual {
                    return Err(CodegenError::ArgCountMismatch { expected, got: actual });
                }
                // Reject if already has a body i.e redefinition
                if existing.count_basic_blocks() > 0 {
                    return Err(CodegenError::FunctionRedefinition(proto.name.clone()));
                }

                existing
            }
            None => self.proto(proto)?,
        };

        // no block or no builder setup needed for extern declarations
        let Some(body) = &func.body else { return Ok(fn_val) };

        let entry = self.context.append_basic_block(fn_val, "entry");
        let builder = self.context.create_builder().position_at_end(entry);

        // Record the function arguments in the SymbolsTable map.
        self.symbols.clear();
        for (param, name) in fn_val.param_iter().zip(proto.args.iter()) {
            param.set_name(name);
            self.symbols.insert(name.clone(), param);
        }

        // Clean up and propagate on either codegen failure or verification failure.
        let result = (|| -> Result<_, CodegenError> {
            let ret = self.expr(&builder, body)?;
            builder.build_return(ret);

            if !fn_val.verify(true) {
                return Err(CodegenError::VerificationFailed(proto.name.clone()));
            }

            Ok(fn_val)
        })();

        if result.is_err() {
            // SAFETY: on this error path nothing else still references
            // `fn_val`'s basic block/instructions — the closure above
            // returned before anyone else could observe them, and this is
            // the only place we delete it.
            #[expect(unsafe_code)]
            unsafe {
                fn_val.delete();
            }
        }

        self.symbols.clear();
        result
    }

    /// Compiles the specified `Prototype` into an extern LLVM `FunctionValue`.
    pub fn proto(&self, proto: &Prototype) -> Result<FunctionValue<'ctx>, CodegenError> {
        // Make the function type:  double(double,double) etc.
        let f64_ty = self.context.f64_type();
        let param_types: Vec<_> = iter::repeat_n(f64_ty, proto.args.len()).collect();
        let fn_type = f64_ty.fn_type(&param_types, false);

        Ok(self.engine.module().add_function(&proto.name, fn_type))
    }

    pub fn expr(
        &mut self,
        builder: &llvm::Builder<'ctx, Positioned>,
        expr: &Expr,
    ) -> Result<FloatValue<'ctx>, CodegenError> {
        match expr {
            Expr::Number(n) => Ok(self.context.f64_type().const_float(*n)),

            Expr::Variable(name) => self
                .symbols
                .get(name)
                .copied()
                .ok_or_else(|| CodegenError::UnknownVariable(name.to_owned())),

            Expr::Binary { op, lhs, rhs } => {
                let op = *op;
                let lhs = self.expr(builder, lhs)?;
                let rhs = self.expr(builder, rhs)?;

                match op {
                    '+' => Ok(builder.build_float_add(lhs, rhs, "addtmp")),
                    '-' => Ok(builder.build_float_sub(lhs, rhs, "subtmp")),
                    '*' => Ok(builder.build_float_mul(lhs, rhs, "multmp")),
                    '/' => Ok(builder.build_float_div(lhs, rhs, "divtmp")),
                    '<' | '>' => {
                        let (a, b) = if op == '<' { (lhs, rhs) } else { (rhs, lhs) };
                        let cmp = builder.build_float_lt(a, b, "cmptmp");
                        Ok(builder.build_unsigned_int_to_float(
                            cmp,
                            self.context.f64_type(),
                            "booltmp",
                        ))
                    }
                    _ => Err(CodegenError::InvalidBinaryOp(op)),
                }
            }

            Expr::Call { name, args } => {
                // Extract `callee` from a short-lived `ModuleRef` borrow;
                // `FunctionValue` is `Copy` and tied only to `'ctx`, so it
                // outlives that borrow and we're free to recurse into
                // `self.expr` (which needs `&mut self`) below.
                let callee = self
                    .engine
                    .module()
                    .get_function(name)
                    .ok_or_else(|| CodegenError::UnknownFunction(name.to_owned()))?;

                let actual = args.len();
                let expected = callee.count_params();

                if expected != actual {
                    return Err(CodegenError::ArgCountMismatch { expected, got: actual });
                }

                let compiled_args = args
                    .iter()
                    .map(|arg| self.expr(builder, arg))
                    .collect::<Result<Vec<_>, _>>()?;

                Ok(builder.build_call(callee, &compiled_args, "calltmp"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use core::assert_matches;
    use core::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// Native-target init is process-global and must only happen once per
    /// process, however many tests run.
    fn ensure_native_target_initialized() {
        static INITIALIZED: AtomicBool = AtomicBool::new(false);
        if INITIALIZED.swap(true, Ordering::AcqRel) {
            return;
        }
        llvm::target::initialize_native().expect("native target init failed");
    }

    /// Construct a fresh `Codegen` tied to the provided `Context`.
    /// Every test that needs a `Codegen` calls this so the context lifetime
    /// is owned by the test frame, not by the codegen struct.
    fn make_codegen(ctx: &Context) -> CodeGen<'_> {
        ensure_native_target_initialized();
        CodeGen::new(ctx, "test_module", 0).expect("CodeGen::new failed")
    }

    /// Build a `Prototype` with the given name and argument names.
    fn proto(name: &str, args: &[&str]) -> Prototype {
        Prototype { name: name.to_owned(), args: args.iter().map(ToString::to_string).collect() }
    }

    /// Build a `Function` definition (with body).
    fn func(name: &str, args: &[&str], body: Expr) -> Function {
        Function { proto: proto(name, args), body: Some(body) }
    }

    /// Build an extern `Function` (no body).
    fn extern_func(name: &str, args: &[&str]) -> Function {
        Function { proto: proto(name, args), body: None }
    }

    /// `Expr::Number` shorthand for a float literal.
    fn num(v: f64) -> Expr { Expr::Number(v) }

    /// `Expr::Variable` shorthand.
    fn var(name: &str) -> Expr { Expr::Variable(name.to_owned()) }

    /// `Expr::Binary` shorthand.
    fn binop(op: char, lhs: Expr, rhs: Expr) -> Expr {
        Expr::Binary { op, lhs: Box::new(lhs), rhs: Box::new(rhs) }
    }

    /// `Expr::Call` shorthand.
    fn call(name: &str, args: Vec<Expr>) -> Expr { Expr::Call { name: name.to_owned(), args } }

    /// Compile `e` inside a scratch zero-arg function's positioned builder
    /// and return the resulting `FloatValue`. Most `expr()` unit tests
    /// need exactly this scaffolding.
    fn eval_scratch(cg: &mut CodeGen<'_>, e: &Expr) -> Result<FloatValue<'_>, CodegenError> {
        let f64_ty = cg.context.f64_type();
        let ft = f64_ty.fn_type(&[], false);
        let f = cg.engine.module().add_function("_scratch", ft);
        let bb = cg.context.append_basic_block(f, "entry");
        let builder = cg.context.create_builder().position_at_end(bb);
        cg.expr(&builder, e)
    }

    #[test]
    fn expr_number_float() {
        use core::f64;

        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let val = eval_scratch(&mut cg, &num(f64::consts::PI)).unwrap();
        assert!(val.is_const());
        assert_eq!(val.get_constant(), Some((f64::consts::PI, false)));
    }

    #[test]
    fn expr_number_integer_represented_as_float() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let val = eval_scratch(&mut cg, &Expr::Number(42.0)).unwrap();
        assert!(val.is_const());
        assert_eq!(val.get_constant(), Some((42.0, false)));
    }

    #[test]
    fn expr_variable_found_in_symbol_table() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let sentinel = ctx.f64_type().const_float(7.0);
        cg.symbols.insert("x".to_owned(), sentinel);

        let val = eval_scratch(&mut cg, &var("x")).unwrap();
        assert_eq!(val, sentinel);
    }

    #[test]
    fn expr_variable_unknown_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let err = eval_scratch(&mut cg, &var("undefined")).unwrap_err();
        assert_matches!(err, CodegenError::UnknownVariable(n) if n == "undefined");
    }

    /// Helper: compile a binary expression of two params inside a scratch
    /// 2-arg function and return the IR instruction name emitted.
    fn binary_instruction_name(op: char) -> String {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let double = ctx.f64_type();
        let ft = double.fn_type(&[double, double], false);
        let f = cg.engine.module().add_function("_scratch", ft);
        let bb = ctx.append_basic_block(f, "entry");
        let builder = ctx.create_builder().position_at_end(bb);

        let a = f.get_nth_param(0).unwrap();
        let b = f.get_nth_param(1).unwrap();
        cg.symbols.insert("a".to_owned(), a);
        cg.symbols.insert("b".to_owned(), b);

        let expr = binop(op, var("a"), var("b"));
        let val = cg.expr(&builder, &expr).unwrap();
        val.get_name()
    }

    #[test]
    fn expr_binary_add_emits_fadd() {
        assert_eq!(binary_instruction_name('+'), "addtmp");
    }

    #[test]
    fn expr_binary_sub_emits_fsub() {
        assert_eq!(binary_instruction_name('-'), "subtmp");
    }

    #[test]
    fn expr_binary_mul_emits_fmul() {
        assert_eq!(binary_instruction_name('*'), "multmp");
    }

    #[test]
    fn expr_binary_div_emits_fdiv() {
        assert_eq!(binary_instruction_name('/'), "divtmp");
    }

    #[test]
    fn expr_binary_lt_emits_booltmp() {
        assert_eq!(binary_instruction_name('<'), "booltmp");
    }

    #[test]
    fn expr_binary_gt_emits_booltmp() {
        assert_eq!(binary_instruction_name('>'), "booltmp");
    }

    #[test]
    fn expr_binary_lt_constant_fold_true() {
        // 1.0 < 2.0 → 1.0
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);
        let val = eval_scratch(&mut cg, &binop('<', num(1.0), num(2.0))).unwrap();
        assert_eq!(val.get_constant(), Some((1.0, false)));
    }

    #[test]
    fn expr_binary_lt_constant_fold_false() {
        // 2.0 < 1.0 → 0.0
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);
        let val = eval_scratch(&mut cg, &binop('<', num(2.0), num(1.0))).unwrap();
        assert_eq!(val.get_constant(), Some((0.0, false)));
    }

    #[test]
    fn expr_binary_gt_is_symmetric_to_lt() {
        // `a > b` is `b < a`, so 2.0 > 1.0 → 1.0
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);
        let val = eval_scratch(&mut cg, &binop('>', num(2.0), num(1.0))).unwrap();
        assert_eq!(val.get_constant(), Some((1.0, false)));
    }

    #[test]
    fn expr_binary_unknown_op_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);
        let err = eval_scratch(&mut cg, &binop('%', num(1.0), num(2.0))).unwrap_err();
        assert_matches!(err, CodegenError::InvalidBinaryOp('%'));
    }

    #[test]
    fn expr_call_unknown_function_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);
        let err = eval_scratch(&mut cg, &call("ghost", vec![])).unwrap_err();
        assert_matches!(err, CodegenError::UnknownFunction(n) if n == "ghost");
    }

    #[test]
    fn expr_call_arity_mismatch_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let double = ctx.f64_type();
        let ft = double.fn_type(&[double, double], false);
        cg.engine.module().add_function("two_args", ft);

        let err = eval_scratch(&mut cg, &call("two_args", vec![num(1.0)])).unwrap_err();
        assert_matches!(err, CodegenError::ArgCountMismatch { expected: 2, got: 1 });
    }

    #[test]
    fn expr_call_emits_calltmp() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let double = ctx.f64_type();
        let ft = double.fn_type(&[double], false);
        cg.engine.module().add_function("sin", ft);

        let val = eval_scratch(&mut cg, &call("sin", vec![num(1.0)])).unwrap();
        assert_eq!(val.get_name(), "calltmp");
    }

    #[test]
    fn proto_creates_function_in_module() {
        let ctx = Context::create();
        let cg = make_codegen(&ctx);

        cg.proto(&proto("my_fn", &["a", "b"])).unwrap();
        assert!(cg.engine.module().get_function("my_fn").is_some());
    }

    #[test]
    fn proto_correct_param_count() {
        let ctx = Context::create();
        let cg = make_codegen(&ctx);

        let fn_val = cg.proto(&proto("my_fn", &["x", "y", "z"])).unwrap();
        assert_eq!(fn_val.count_params(), 3);
    }

    #[test]
    fn proto_zero_args() {
        let ctx = Context::create();
        let cg = make_codegen(&ctx);

        let fn_val = cg.proto(&proto("nullary", &[])).unwrap();
        assert_eq!(fn_val.count_params(), 0);
    }

    #[test]
    fn proto_no_body_emitted() {
        // An extern prototype must have no basic blocks — it is a declaration only.
        let ctx = Context::create();
        let cg = make_codegen(&ctx);

        let fn_val = cg.proto(&proto("extern_fn", &["a"])).unwrap();
        assert_eq!(fn_val.count_basic_blocks(), 0);
    }

    #[test]
    fn proto_params_have_no_names() {
        // proto() does not set param names — that is func()'s job.
        let ctx = Context::create();
        let cg = make_codegen(&ctx);

        let fn_val = cg.proto(&proto("unnamed", &["a", "b"])).unwrap();
        for param in fn_val.param_iter() {
            assert_eq!(param.get_name(), "");
        }
    }

    #[test]
    fn function_definition_compiles_and_verifies() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        // def add(a b) a + b
        let body = binop('+', var("a"), var("b"));
        let fn_val = cg.func(&func("add", &["a", "b"], body)).unwrap();

        assert!(fn_val.verify(false));
        assert_eq!(fn_val.count_params(), 2);
        assert_eq!(fn_val.count_basic_blocks(), 1);
    }

    #[test]
    fn function_params_named_correctly() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let body = binop('+', var("x"), var("y"));
        let fn_val = cg.func(&func("named", &["x", "y"], body)).unwrap();

        let names: Vec<_> = fn_val.param_iter().map(FloatValue::get_name).collect();
        assert_eq!(names, vec!["x", "y"]);
    }

    #[test]
    fn function_symbol_table_cleared_between_functions() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&func("first", &["a"], var("a"))).unwrap();
        assert!(
            !cg.symbols.contains_key("a"),
            "symbols must be cleared after function body is compiled"
        );
    }

    #[test]
    fn function_extern_then_def_resolves_correctly() {
        // extern foo(a);  →  def foo(b) b;  should succeed, not fail with
        // UnknownVariable.
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&extern_func("foo", &["a"])).unwrap();

        let result = cg.func(&func("foo", &["b"], var("b")));
        assert!(result.is_ok(), "def foo(b) b should resolve 'b', not 'a': {result:?}");
    }

    #[test]
    fn function_redefinition_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&func("dup", &["x"], var("x"))).unwrap();

        let err = cg.func(&func("dup", &["x"], var("x"))).unwrap_err();
        assert_matches!(err, CodegenError::FunctionRedefinition(n) if n == "dup");
    }

    #[test]
    fn function_arity_mismatch_with_existing_extern_returns_error() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&extern_func("foo", &["a"])).unwrap();

        let err = cg
            .func(&func("foo", &["a", "b"], binop('+', var("a"), var("b"))))
            .unwrap_err();
        assert_matches!(err, CodegenError::ArgCountMismatch { expected: 1, got: 2 });
    }

    #[test]
    fn function_extern_has_no_body() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let fn_val = cg.func(&extern_func("cos", &["x"])).unwrap();
        assert_eq!(
            fn_val.count_basic_blocks(),
            0,
            "extern declaration must not emit a basic block"
        );
    }

    #[test]
    fn function_body_error_erases_from_module() {
        // If codegen of the body fails, the partial function must be
        // removed so the user can redefine it.
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let result = cg.func(&func("bad", &["x"], var("undefined")));
        assert!(result.is_err());

        assert!(
            cg.engine.module().get_function("bad").is_none(),
            "failed function must be erased from the module"
        );
    }

    #[test]
    fn function_recursive_call_compiles() {
        // def fib(x) fib(x)  — structurally valid even if it loops forever.
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let body = call("fib", vec![var("x")]);
        let result = cg.func(&func("fib", &["x"], body));
        assert!(result.is_ok());
    }

    // ── integration: full pipeline ────────────────────────────────────────────

    #[test]
    fn integration_constant_fold_addition() {
        // def anon() 4.0 + 5.0  →  ret double 9.0 (IRBuilder constant-folds)
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let body = binop('+', num(4.0), num(5.0));
        let fn_val = cg.func(&func("", &[], body)).unwrap();
        assert!(fn_val.verify(false));

        let ir = fn_val.to_ir_string();
        assert!(
            ir.contains("9.0") || ir.contains("9.000000e+00"),
            "expected constant-folded 9.0 in IR: {ir}"
        );
    }

    #[test]
    fn integration_call_extern() {
        // extern cos(x)
        // def anon() cos(1.234)
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&extern_func("cos", &["x"])).unwrap();

        let body = call("cos", vec![num(1.234)]);
        let fn_val = cg.func(&func("", &[], body)).unwrap();
        assert!(fn_val.verify(false));

        let ir = fn_val.to_ir_string();
        assert!(ir.contains("@cos"), "expected call to @cos in IR: {ir}");
    }

    #[test]
    fn integration_quadratic_body() {
        // def foo(a b) a*a + 2*a*b + b*b
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let body = binop(
            '+',
            binop(
                '+',
                binop('*', var("a"), var("a")),
                binop('*', binop('*', num(2.0), var("a")), var("b")),
            ),
            binop('*', var("b"), var("b")),
        );

        let fn_val = cg.func(&func("foo", &["a", "b"], body)).unwrap();
        assert!(fn_val.verify(false));

        let ir = fn_val.to_ir_string();
        assert!(ir.contains("fmul"), "expected fmul instructions in IR: {ir}");
        assert!(ir.contains("fadd"), "expected fadd instructions in IR: {ir}");
    }

    #[test]
    fn integration_module_contains_all_functions() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        cg.func(&extern_func("sin", &["x"])).unwrap();
        cg.func(&func(
            "double_sin",
            &["x"],
            binop('+', call("sin", vec![var("x")]), call("sin", vec![var("x")])),
        ))
        .unwrap();

        assert!(cg.engine.module().get_function("sin").is_some());
        assert!(cg.engine.module().get_function("double_sin").is_some());
    }

    #[test]
    fn integration_run_anon_evaluates_and_removes_function() {
        let ctx = Context::create();
        let mut cg = make_codegen(&ctx);

        let body = binop('+', num(2.0), num(3.0));
        let fn_val = cg.func(&func(ANON_FN, &[], body)).unwrap();

        let result = cg.run_anon(fn_val).unwrap();
        assert!((result - 5.0).abs() < f64::EPSILON);

        // `run_anon` deletes the anonymous function afterwards.
        assert!(cg.engine.module().get_function(ANON_FN).is_none());
    }
}
