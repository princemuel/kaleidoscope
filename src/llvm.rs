//! A small, safe wrapper around the parts of `llvm-sys`'s raw C API that
//! `codegen.rs` needs — the same slice of functionality `inkwell` used to
//! provide, hand-rolled.
//!
//! # Design
//!
//! Every LLVM handle (`LLVMContextRef`, `LLVMModuleRef`, ...) is a raw
//! pointer with manual reference counting rules enforced only by
//! convention in the C API. This module's job is to turn those conventions
//! into things the Rust type system checks for you:
//!
//! - **Ownership** is expressed with `Drop` impls (`Context`, `Module`,
//!   `ExecutionEngine`, `TargetMachine`) so resources are always freed exactly
//!   once. Where LLVM itself transfers ownership between two handles (e.g.
//!   `Module` → `ExecutionEngine`, see [`Module::into_execution_engine`]), we
//!   mirror that by *consuming* the Rust wrapper and `mem::forget`-ing it, so
//!   the type system — not a comment — prevents the double free.
//! - **Borrowing** ties every value/handle that lives "inside" a context or
//!   module to that owner's lifetime via `PhantomData<&'ctx Context>`, so it's
//!   a compile error to use a `FunctionValue` after its `Context` has been
//!   dropped.
//! - **Typestate** is used for `Builder`: you cannot call a `build_*`
//!   instruction method until you've called `position_at_end`, because those
//!   methods only exist on `Builder<'ctx, Positioned>`, not `Builder<'ctx,
//!   Unpositioned>`. This turns "forgot to position the builder" from a runtime
//!   footgun (undefined insert point) into a compile error.
//!
//! Every `unsafe` block in this module is small, commented with the
//! specific C-API invariant it's relying on, and is never exposed as
//! `unsafe` to callers unless the *caller* has to uphold an invariant LLVM
//! genuinely cannot check (see [`ExecutionEngine::call_anon_f64`] and
//! [`FunctionValue::delete`]).
//!
//! # Note on buildability
//! This module was written against the `llvm-sys` C API surface from
//! memory/documentation; it has **not** been compiled in this environment
//! (no `rustc`/LLVM toolchain available here). Expect to iterate on exact
//! function names/module paths for your installed `llvm-sys` version —
//! see the comment in `Cargo.toml`.

#![expect(unsafe_code, reason = "this module is the crate's one FFI boundary")]

use core::ffi::{CStr, c_char};
use core::marker::PhantomData;
use core::ptr::NonNull;
use core::{fmt, ptr};
use std::ffi::CString;

use llvm_sys::analysis::{LLVMVerifierFailureAction, LLVMVerifyFunction};
use llvm_sys::core::{
    LLVMAddFunction,
    LLVMAppendBasicBlockInContext,
    LLVMBuildCall2,
    LLVMBuildFAdd,
    LLVMBuildFCmp,
    LLVMBuildFDiv,
    LLVMBuildFMul,
    LLVMBuildFSub,
    LLVMBuildRet,
    LLVMBuildUIToFP,
    LLVMConstReal,
    LLVMConstRealGetDouble,
    LLVMContextCreate,
    LLVMContextDispose,
    LLVMCountBasicBlocks,
    LLVMCountParams,
    LLVMCreateBuilderInContext,
    LLVMDeleteFunction,
    LLVMDisposeBuilder,
    LLVMDisposeMessage,
    LLVMDisposeModule,
    LLVMDoubleTypeInContext,
    LLVMDumpModule,
    LLVMFunctionType,
    LLVMGetNamedFunction,
    LLVMGetParam,
    LLVMGetValueName2,
    LLVMGlobalGetValueType,
    LLVMIsAConstantFP,
    LLVMModuleCreateWithNameInContext,
    LLVMPositionBuilderAtEnd,
    LLVMPrintModuleToString,
    LLVMPrintValueToString,
    LLVMSetDataLayout,
    LLVMSetValueName2,
};
use llvm_sys::execution_engine::{
    LLVMCreateJITCompilerForModule,
    LLVMDisposeExecutionEngine,
    LLVMExecutionEngineRef,
    LLVMGetExecutionEngineTargetData,
    LLVMGetFunctionAddress,
    LLVMLinkInMCJIT,
    LLVMOpaqueExecutionEngine,
};
use llvm_sys::prelude::{
    LLVMBasicBlockRef,
    LLVMBuilderRef,
    LLVMModuleRef,
    LLVMTypeRef,
    LLVMValueRef,
};
use llvm_sys::target::{
    LLVM_InitializeNativeAsmParser,
    LLVM_InitializeNativeAsmPrinter,
    LLVM_InitializeNativeTarget,
    LLVMCopyStringRepOfTargetData,
};
use llvm_sys::target_machine::{
    LLVMCodeGenOptLevel,
    LLVMCodeModel,
    LLVMCreateTargetMachine,
    LLVMDisposeTargetMachine,
    LLVMGetDefaultTargetTriple,
    LLVMGetTargetFromTriple,
    LLVMOpaqueTargetMachine,
    LLVMRelocMode,
    LLVMTargetMachineRef,
    LLVMTargetRef,
};
use llvm_sys::transforms::pass_builder::{
    LLVMCreatePassBuilderOptions,
    LLVMDisposePassBuilderOptions,
    LLVMRunPasses,
};
use llvm_sys::{LLVMContext, LLVMRealPredicate};

// ── error type ──────────────────────────────────────────────────────────

/// An error surfaced from the LLVM C API (a target-machine failure, an
/// optimization-pipeline error, a missing JIT symbol, ...).
#[derive(Debug)]
pub struct LlvmError(String);

impl fmt::Display for LlvmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{}", self.0) }
}

impl core::error::Error for LlvmError {}

impl LlvmError {
    fn new(msg: impl Into<String>) -> Self { Self(msg.into()) }
}

// ── small FFI helpers (private) ─────────────────────────────────────────

/// Takes ownership of an LLVM-owned C string (as returned by e.g.
/// `LLVMPrintValueToString`), copies it into a Rust `String`, and frees
/// the original with `LLVMDisposeMessage`.
///
/// # Safety
/// `ptr` must be either null or a valid, `LLVMDisposeMessage`-freeable
/// pointer that has not already been freed.
unsafe fn take_message(ptr: *mut c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }

    // SAFETY: caller guarantees `ptr` is a valid, unfreed LLVM message.
    let owned = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    // SAFETY: same pointer, freed exactly once, right after we're done reading it.
    unsafe { LLVMDisposeMessage(ptr) };
    owned
}

/// Builds a Rust `String` from a `(pointer, length)` pair as returned by
/// `LLVMGetValueName2`, which is not guaranteed to be NUL-terminated.
///
/// # Safety
/// `ptr` must point to at least `len` valid, readable bytes (or be null,
/// in which case `len` is ignored), and the memory must remain alive for
/// the duration of the call (`LLVMGetValueName2` returns a pointer owned
/// by the `Value`, so this holds as long as the value itself is alive).
unsafe fn ptr_len_to_string(ptr: *const c_char, len: usize) -> String {
    if ptr.is_null() || len == 0 {
        return String::new();
    }
    // SAFETY: caller guarantees `ptr..ptr+len` is valid readable memory.
    let bytes = unsafe { core::slice::from_raw_parts(ptr.cast::<u8>(), len) };
    String::from_utf8_lossy(bytes).into_owned()
}

fn cstring(s: &str) -> CString {
    // Identifiers in this language never contain embedded NULs; fall back
    // to a sentinel rather than panicking on attacker-controlled input.
    CString::new(s).unwrap_or_else(|_| CString::new("<invalid-nul>").expect("no interior nul"))
}

// ── Context ──────────────────────────────────────────────────────────────

/// An owned `LLVMContext`. Everything else in this module (`Module`,
/// `Builder`, `FunctionValue`, ...) borrows from a `Context` for its
/// `'ctx` lifetime, so it's a compile error to use them after the `Context` is
/// dropped.
pub struct Context(NonNull<LLVMContext>);

impl Context {
    #[must_use]
    pub fn create() -> Self {
        // SAFETY: `LLVMContextCreate` always returns either a valid
        // pointer or null on allocation failure, which we check below.
        let raw = unsafe { LLVMContextCreate() };
        Self(NonNull::new(raw).expect("LLVMContextCreate returned null"))
    }

    fn raw(&self) -> *mut LLVMContext { self.0.as_ptr() }

    #[must_use]
    pub fn f64_type(&self) -> Type<'_> {
        // SAFETY: `self.raw()` is a live context (guaranteed by `&self`).
        let raw = unsafe { LLVMDoubleTypeInContext(self.raw()) };
        Type { raw, _marker: PhantomData }
    }

    #[must_use]
    pub fn create_module(&self, name: &str) -> Module<'_> {
        let cname = cstring(name);
        // SAFETY: `cname` is a valid, NUL-terminated C string alive for
        // the duration of the call; `self.raw()` is a live context.
        let raw = unsafe { LLVMModuleCreateWithNameInContext(cname.as_ptr(), self.raw()) };
        Module {
            raw: NonNull::new(raw).expect("LLVMModuleCreateWithNameInContext returned null"),
            _marker: PhantomData,
        }
    }

    #[must_use]
    pub fn create_builder(&self) -> Builder<'_, Unpositioned> {
        // SAFETY: `self.raw()` is a live context.
        let raw = unsafe { LLVMCreateBuilderInContext(self.raw()) };
        Builder {
            raw: NonNull::new(raw).expect("LLVMCreateBuilderInContext returned null"),
            _state: PhantomData,
            _marker: PhantomData,
        }
    }

    #[must_use]
    pub fn append_basic_block(&self, f: FunctionValue<'_>, name: &str) -> BasicBlock<'_> {
        let cname = cstring(name);
        // SAFETY: `f.raw` is a live function value owned by a module in
        // this context; `cname` is a valid C string for the call's
        // duration.
        let raw =
            unsafe { LLVMAppendBasicBlockInContext(self.raw(), f.raw.as_ptr(), cname.as_ptr()) };
        BasicBlock {
            raw: NonNull::new(raw).expect("LLVMAppendBasicBlockInContext returned null"),
            _marker: PhantomData,
        }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live, uniquely-owned context; nothing
        // borrowing from it can still exist (enforced by the `'ctx`
        // lifetime on every handle derived from this `Context`).
        unsafe { LLVMContextDispose(self.raw()) };
    }
}

// ── Type ─────────────────────────────────────────────────────────────────

/// An LLVM type (in this language, always either `double` or a function
/// type built from `double`s).
#[derive(Clone, Copy)]
pub struct Type<'ctx> {
    raw: LLVMTypeRef,
    _marker: PhantomData<&'ctx Context>,
}

impl<'ctx> Type<'ctx> {
    /// Builds the function type `self(params...)`.
    #[must_use]
    pub fn fn_type(self, params: &[Type<'ctx>], is_var_arg: bool) -> Type<'ctx> {
        let mut raw_params: Vec<LLVMTypeRef> = params.iter().map(|t| t.raw).collect();
        let count = u32::try_from(raw_params.len()).unwrap_or(u32::MAX);
        // SAFETY: `raw_params` is a valid, correctly-sized array of live
        // `LLVMTypeRef`s for the duration of the call.
        let raw = unsafe {
            LLVMFunctionType(self.raw, raw_params.as_mut_ptr(), count, i32::from(is_var_arg))
        };
        Type { raw, _marker: PhantomData }
    }

    /// A constant floating-point literal of this type.
    #[must_use]
    pub fn const_float(self, value: f64) -> FloatValue<'ctx> {
        // SAFETY: `self.raw` is a live type; `LLVMConstReal` never
        // returns null for a valid floating-point type.
        let raw = unsafe { LLVMConstReal(self.raw, value) };
        FloatValue {
            raw: NonNull::new(raw).expect("LLVMConstReal returned null"),
            _marker: PhantomData,
        }
    }
}

// ── Values ───────────────────────────────────────────────────────────────

/// A `double`-typed SSA value.
#[derive(Clone, Copy)]
pub struct FloatValue<'ctx> {
    raw: NonNull<llvm_sys::LLVMValue>,
    _marker: PhantomData<&'ctx Context>,
}

/// An `i1`-typed SSA value — specifically, the result of a comparison,
/// kept as a distinct type from `FloatValue` so it's a compile error to
/// (say) pass a comparison result somewhere a `double` is expected without
/// first converting it with [`Positioned::build_unsigned_int_to_float`].
#[derive(Clone, Copy)]
pub struct IntValue<'ctx> {
    raw: NonNull<llvm_sys::LLVMValue>,
    _marker: PhantomData<&'ctx Context>,
}

impl<'ctx> FloatValue<'ctx> {
    fn as_raw(self) -> LLVMValueRef { self.raw.as_ptr() }

    #[must_use]
    pub fn get_name(self) -> String {
        let mut len = 0usize;
        // SAFETY: `self.raw` is a live value.
        let ptr = unsafe { LLVMGetValueName2(self.as_raw(), &raw mut len) };
        // SAFETY: `ptr`/`len` were just returned together by LLVM for
        // this live value.
        unsafe { ptr_len_to_string(ptr, len) }
    }

    pub fn set_name(self, name: &str) {
        let bytes = name.as_bytes();
        // SAFETY: `self.raw` is a live value; `bytes` is valid for
        // `bytes.len()` bytes for the duration of the call (LLVM copies
        // the name internally).
        unsafe { LLVMSetValueName2(self.as_raw(), bytes.as_ptr().cast::<c_char>(), bytes.len()) };
    }

    #[must_use]
    pub fn is_const(self) -> bool {
        // SAFETY: `self.raw` is a live value; `LLVMIsAConstantFP` is a
        // pure type-check, always safe to call.
        !unsafe { LLVMIsAConstantFP(self.as_raw()) }.is_null()
    }

    /// If this value is a constant float, returns `(value, lost_precision)`.
    #[must_use]
    pub fn get_constant(self) -> Option<(f64, bool)> {
        if !self.is_const() {
            return None;
        }
        let mut loses_info = 0;
        // SAFETY: we just checked `self` is a `ConstantFP` via `is_const`.
        let value = unsafe { LLVMConstRealGetDouble(self.as_raw(), &raw mut loses_info) };
        Some((value, loses_info != 0))
    }

    /// The textual LLVM IR for this value (e.g. `%addtmp = fadd double ...`).
    #[must_use]
    pub fn to_ir_string(self) -> String {
        // SAFETY: `self.raw` is a live value.
        let ptr = unsafe { LLVMPrintValueToString(self.as_raw()) };
        // SAFETY: `ptr` is a freshly-returned, unfreed LLVM message.
        unsafe { take_message(ptr) }
    }
}

impl PartialEq for FloatValue<'_> {
    fn eq(&self, other: &Self) -> bool { self.raw == other.raw }
}
impl Eq for FloatValue<'_> {}

// ── BasicBlock ───────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct BasicBlock<'ctx> {
    raw: NonNull<llvm_sys::LLVMBasicBlock>,
    _marker: PhantomData<&'ctx Context>,
}

// ── FunctionValue ────────────────────────────────────────────────────────

#[derive(Clone, Copy)]
pub struct FunctionValue<'ctx> {
    raw: NonNull<llvm_sys::LLVMValue>,
    /// The function's `LLVMTypeRef`, cached at construction time so
    /// `build_call` (which needs it) doesn't have to re-derive it.
    fn_type: LLVMTypeRef,
    _marker: PhantomData<&'ctx Context>,
}

impl<'ctx> FunctionValue<'ctx> {
    fn as_raw(self) -> LLVMValueRef { self.raw.as_ptr() }

    #[must_use]
    pub fn get_name(self) -> String {
        let mut len = 0usize;
        // SAFETY: `self.raw` is a live function value.
        let ptr = unsafe { LLVMGetValueName2(self.as_raw(), &raw mut len) };
        // SAFETY: see `ptr_len_to_string` preconditions; holds as above.
        unsafe { ptr_len_to_string(ptr, len) }
    }

    #[must_use]
    pub fn count_params(self) -> usize {
        // SAFETY: `self.raw` is a live function value.
        usize::try_from(unsafe { LLVMCountParams(self.as_raw()) }).unwrap_or(usize::MAX)
    }

    #[must_use]
    pub fn count_basic_blocks(self) -> usize {
        // SAFETY: `self.raw` is a live function value.
        usize::try_from(unsafe { LLVMCountBasicBlocks(self.as_raw()) }).unwrap_or(usize::MAX)
    }

    #[must_use]
    pub fn get_nth_param(self, n: usize) -> Option<FloatValue<'ctx>> {
        if n >= self.count_params() {
            return None;
        }
        let idx = u32::try_from(n).ok()?;
        // SAFETY: `self.raw` is a live function value and we just bounds
        // checked `n` against `count_params()`.
        let raw = unsafe { LLVMGetParam(self.as_raw(), idx) };
        NonNull::new(raw).map(|raw| FloatValue { raw, _marker: PhantomData })
    }

    pub fn param_iter(self) -> impl Iterator<Item = FloatValue<'ctx>> {
        (0..self.count_params()).filter_map(move |i| self.get_nth_param(i))
    }

    /// Runs LLVM's IR verifier on this function.
    ///
    /// If `print_errors` is true and verification fails, LLVM prints
    /// diagnostics to stderr (mirroring inkwell's `verify(print_errors)`).
    #[must_use]
    pub fn verify(self, print_errors: bool) -> bool {
        let action = if print_errors {
            LLVMVerifierFailureAction::LLVMPrintMessageAction
        } else {
            LLVMVerifierFailureAction::LLVMReturnStatusAction
        };
        // SAFETY: `self.raw` is a live function value.
        // `LLVMVerifyFunction` returns `1` (true) on *failure* — invert it
        // to get a normal "is valid" boolean.
        let failed = unsafe { LLVMVerifyFunction(self.as_raw(), action) };
        failed == 0
    }

    /// Removes this function from its module and frees it.
    ///
    /// # Safety
    /// After this call, every copy of this `FunctionValue` (it's `Copy`,
    /// mirroring the original design where callers hold one across a
    /// fallible codegen step and only delete it on the error path) is a
    /// dangling handle. The caller must not call any other method on it,
    /// and must not have any `BasicBlock`/`FloatValue` derived from it
    /// still in use.
    pub unsafe fn delete(self) {
        // SAFETY: caller upholds the invariants documented above.
        unsafe { LLVMDeleteFunction(self.as_raw()) };
    }

    #[must_use]
    pub fn to_ir_string(self) -> String {
        // SAFETY: `self.raw` is a live function value.
        let ptr = unsafe { LLVMPrintValueToString(self.as_raw()) };
        // SAFETY: `ptr` is a freshly-returned, unfreed LLVM message.
        unsafe { take_message(ptr) }
    }

    pub fn print_to_stderr(self) {
        eprintln!("{}", self.to_ir_string());
    }
}

// ── Builder (typestate) ──────────────────────────────────────────────────

/// Marker type: a `Builder` that has not been positioned at a basic block
/// yet. No instruction-building methods exist for this state.
pub struct Unpositioned;
/// Marker type: a `Builder` positioned at the end of some basic block.
/// Only `Builder<'ctx, Positioned>` exposes `build_*` methods.
pub struct Positioned;

pub struct Builder<'ctx, S = Unpositioned> {
    raw: NonNull<llvm_sys::LLVMBuilder>,
    _state: PhantomData<S>,
    _marker: PhantomData<&'ctx Context>,
}

impl<'ctx, S> Builder<'ctx, S> {
    fn as_raw(&self) -> LLVMBuilderRef { self.raw.as_ptr() }

    /// Positions the builder at the end of `bb`, consuming the current
    /// (possibly-unpositioned) builder and returning one whose type proves
    /// it's ready to build instructions. This is the *only* way to obtain
    /// a `Builder<'ctx, Positioned>`.
    #[must_use]
    pub fn position_at_end(self, bb: BasicBlock<'ctx>) -> Builder<'ctx, Positioned> {
        // SAFETY: `self.raw` is a live builder, `bb.raw` a live basic
        // block in the same context.
        unsafe { LLVMPositionBuilderAtEnd(self.as_raw(), bb.raw.as_ptr()) };
        let raw = self.raw;
        core::mem::forget(self); // ownership of `raw` moves to the new value below
        Builder { raw, _state: PhantomData, _marker: PhantomData }
    }
}

impl<'ctx> Builder<'ctx, Positioned> {
    pub fn build_float_add(
        &self,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        self.build_binop(LLVMBuildFAdd, lhs, rhs, name)
    }

    pub fn build_float_sub(
        &self,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        self.build_binop(LLVMBuildFSub, lhs, rhs, name)
    }

    pub fn build_float_mul(
        &self,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        self.build_binop(LLVMBuildFMul, lhs, rhs, name)
    }

    pub fn build_float_div(
        &self,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        self.build_binop(LLVMBuildFDiv, lhs, rhs, name)
    }

    /// Shared implementation for the four binary float ops above — they
    /// all have the identical `(builder, lhs, rhs, name) -> value` shape.
    fn build_binop(
        &self,
        // SAFETY(caller of this fn): `f` must be one of the four
        // `LLVMBuildF{Add,Sub,Mul,Div}` functions, which all share this
        // exact signature.
        f: unsafe extern "C" fn(
            LLVMBuilderRef,
            LLVMValueRef,
            LLVMValueRef,
            *const c_char,
        ) -> LLVMValueRef,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        let cname = cstring(name);
        // SAFETY: `self.raw` is positioned inside a live basic block;
        // `lhs`/`rhs` are live values of matching (float) type; `cname`
        // is valid for the duration of the call.
        let raw = unsafe { f(self.as_raw(), lhs.as_raw(), rhs.as_raw(), cname.as_ptr()) };
        FloatValue {
            raw: NonNull::new(raw).expect("LLVMBuildF* returned null"),
            _marker: PhantomData,
        }
    }

    /// Builds `lhs < rhs` (as an `i1`) using unordered-less-than semantics,
    /// matching the original `FloatPredicate::ULT`.
    #[must_use]
    pub fn build_float_lt(
        &self,
        lhs: FloatValue<'ctx>,
        rhs: FloatValue<'ctx>,
        name: &str,
    ) -> IntValue<'ctx> {
        let cname = cstring(name);
        // SAFETY: builder is positioned; `lhs`/`rhs` are live float values.
        let raw = unsafe {
            LLVMBuildFCmp(
                self.as_raw(),
                LLVMRealPredicate::LLVMRealULT,
                lhs.as_raw(),
                rhs.as_raw(),
                cname.as_ptr(),
            )
        };
        IntValue {
            raw: NonNull::new(raw).expect("LLVMBuildFCmp returned null"),
            _marker: PhantomData,
        }
    }

    /// Converts an unsigned `i1` to `double` (`0.0` or `1.0`).
    #[must_use]
    pub fn build_unsigned_int_to_float(
        &self,
        val: IntValue<'ctx>,
        ty: Type<'ctx>,
        name: &str,
    ) -> FloatValue<'ctx> {
        let cname = cstring(name);
        // SAFETY: builder is positioned; `val` is a live `i1` value;
        // `ty.raw` a live float type.
        let raw =
            unsafe { LLVMBuildUIToFP(self.as_raw(), val.raw.as_ptr(), ty.raw, cname.as_ptr()) };
        FloatValue {
            raw: NonNull::new(raw).expect("LLVMBuildUIToFP returned null"),
            _marker: PhantomData,
        }
    }

    /// Builds a call to `callee` with `args`. Infallible: every function
    /// in this language returns `double` (never `void`), so
    /// `LLVMBuildCall2` always yields a usable value.
    #[must_use]
    pub fn build_call(
        &self,
        callee: FunctionValue<'ctx>,
        args: &[FloatValue<'ctx>],
        name: &str,
    ) -> FloatValue<'ctx> {
        let cname = cstring(name);
        let mut raw_args: Vec<LLVMValueRef> = args.iter().map(|a| a.as_raw()).collect();
        let argc = u32::try_from(raw_args.len()).unwrap_or(u32::MAX);
        // SAFETY: builder is positioned; `callee.fn_type` matches
        // `callee.raw` (both set together in `Module::add_function`);
        // `raw_args` holds `argc` live values of the callee's param type.
        let raw = unsafe {
            LLVMBuildCall2(
                self.as_raw(),
                callee.fn_type,
                callee.as_raw(),
                raw_args.as_mut_ptr(),
                argc,
                cname.as_ptr(),
            )
        };
        FloatValue {
            raw: NonNull::new(raw).expect("LLVMBuildCall2 returned null"),
            _marker: PhantomData,
        }
    }

    pub fn build_return(&self, value: FloatValue<'ctx>) {
        // SAFETY: builder is positioned; `value` is a live value of the
        // function's return type (`double`, always, in this language).
        unsafe { LLVMBuildRet(self.as_raw(), value.as_raw()) };
    }
}

impl<'ctx, S> Drop for Builder<'ctx, S> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a live, uniquely-owned builder.
        unsafe { LLVMDisposeBuilder(self.as_raw()) };
    }
}

// ── Module / ModuleRef ───────────────────────────────────────────────────

/// Common module-level operations, implemented once and shared by the
/// owning [`Module`] and the non-owning [`ModuleRef`] (which you get back
/// from an [`ExecutionEngine`] after it has taken ownership of the module).
pub trait ModuleOps {
    fn module_raw(&self) -> LLVMModuleRef;

    fn add_function(&self, name: &str, ty: Type<'_>) -> FunctionValue<'_> {
        let cname = cstring(name);
        // SAFETY: `self.module_raw()` is a live module; `ty.raw` a live
        // type from the same context; `cname` valid for the call.
        let raw = unsafe { LLVMAddFunction(self.module_raw(), cname.as_ptr(), ty.raw) };
        FunctionValue {
            raw: NonNull::new(raw).expect("LLVMAddFunction returned null"),
            fn_type: ty.raw,
            _marker: PhantomData,
        }
    }

    fn get_function(&self, name: &str) -> Option<FunctionValue<'_>> {
        let cname = cstring(name);
        // SAFETY: `self.module_raw()` is a live module; `cname` valid.
        let raw = unsafe { LLVMGetNamedFunction(self.module_raw(), cname.as_ptr()) };
        let raw = NonNull::new(raw)?;
        // SAFETY: `raw` is a live global value; `LLVMGlobalGetValueType`
        // is a pure accessor.
        let fn_type = unsafe { LLVMGlobalGetValueType(raw.as_ptr()) };
        Some(FunctionValue { raw, fn_type, _marker: PhantomData })
    }

    fn set_data_layout(&self, layout: &str) {
        let c = cstring(layout);
        // SAFETY: `self.module_raw()` is a live module; `c` valid for the call.
        unsafe { LLVMSetDataLayout(self.module_raw(), c.as_ptr()) };
    }

    fn print_to_stderr(&self) {
        // SAFETY: `self.module_raw()` is a live module.
        unsafe { LLVMDumpModule(self.module_raw()) };
    }

    fn to_ir_string(&self) -> String {
        // SAFETY: `self.module_raw()` is a live module.
        let ptr = unsafe { LLVMPrintModuleToString(self.module_raw()) };
        // SAFETY: freshly-returned, unfreed LLVM message.
        unsafe { take_message(ptr) }
    }

    /// Runs a standard optimization pipeline over the whole module using
    /// `machine`.
    fn run_passes(&self, passes: &str, machine: &TargetMachine) -> Result<(), LlvmError> {
        let c_passes = cstring(passes);
        // SAFETY: `LLVMCreatePassBuilderOptions` takes no arguments and
        // always returns a valid, owned options handle.
        let options = unsafe { LLVMCreatePassBuilderOptions() };
        // SAFETY: `self.module_raw()` and `machine.as_raw()` are both
        // live; `options` was just created above; `c_passes` valid for
        // the call.
        let err = unsafe {
            LLVMRunPasses(self.module_raw(), c_passes.as_ptr(), machine.as_raw(), options)
        };
        // SAFETY: `options` is live and was created by us above; freed
        // exactly once, here.
        unsafe { LLVMDisposePassBuilderOptions(options) };

        if err.is_null() {
            return Ok(());
        }
        // SAFETY: `err` is a non-null `LLVMErrorRef` returned by
        // `LLVMRunPasses`; `LLVMGetErrorMessage` consumes it and returns a
        // message that must be freed with `LLVMDisposeErrorMessage` (NOT
        // `LLVMDisposeMessage` — a different allocator on some
        // platforms/builds).
        let msg_ptr = unsafe { llvm_sys::error::LLVMGetErrorMessage(err) };
        // SAFETY: `msg_ptr` is non-null (LLVM always produces a message
        // string here) and valid until we dispose it below.
        let msg = unsafe { CStr::from_ptr(msg_ptr) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: dispose the message exactly once, with the matching
        // deallocator, right after reading it.
        unsafe { llvm_sys::error::LLVMDisposeErrorMessage(msg_ptr) };
        Err(LlvmError::new(msg))
    }
}

/// An owned `LLVMModule`, created directly from a [`Context`] and not yet
/// handed to an [`ExecutionEngine`].
pub struct Module<'ctx> {
    raw: NonNull<llvm_sys::LLVMModule>,
    _marker: PhantomData<&'ctx Context>,
}

impl ModuleOps for Module<'_> {
    fn module_raw(&self) -> LLVMModuleRef { self.raw.as_ptr() }
}

impl<'ctx> Module<'ctx> {
    /// Consumes this module and hands it to a fresh MCJIT execution
    /// engine at the given optimization level (`0`–`3`).
    ///
    /// This mirrors LLVM's real ownership rule: once an `ExecutionEngine`
    /// is created for a module, disposing the *engine* also frees the
    /// module — calling `LLVMDisposeModule` yourself afterwards would be a
    /// double free. Taking `self` by value makes "you no longer own this
    /// module" a compile-time fact (see [`ExecutionEngine::module`] for
    /// how you keep using module-level operations afterwards).
    pub fn into_execution_engine(self, opt_level: u32) -> Result<ExecutionEngine<'ctx>, LlvmError> {
        let module_raw = self.module_raw();
        let mut engine: LLVMExecutionEngineRef = ptr::null_mut();
        let mut err_msg: *mut c_char = ptr::null_mut();

        // SAFETY: `module_raw` is a live, uniquely-owned module (we hold
        // `self` by value); `opt_level` is a plain 0-3 opt-level integer,
        // not a validated enum, per the C API. On success, LLVM takes
        // ownership of `module_raw`'s memory.
        let status = unsafe {
            LLVMCreateJITCompilerForModule(&raw mut engine, module_raw, opt_level, &raw mut err_msg)
        };

        if status != 0 {
            // Failure: the module was NOT adopted by the engine, so it's
            // still ours. Don't forget `self` — let its `Drop` run
            // normally when this function returns.
            // SAFETY: `err_msg` is a freshly-returned, unfreed message.
            let msg = unsafe { take_message(err_msg) };
            return Err(LlvmError::new(msg));
        }

        // Success: the engine now owns `module_raw`. Forget our wrapper so
        // its `Drop` impl does not also free the module.
        core::mem::forget(self);

        let raw = NonNull::new(engine)
            .expect("LLVMCreateJITCompilerForModule reported success with a null engine");
        Ok(ExecutionEngine { raw, module_raw, _marker: PhantomData })
    }
}

impl Drop for Module<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a live, uniquely-owned module (if it had
        // been adopted by an `ExecutionEngine`, `into_execution_engine`
        // would have `mem::forget`-ten `self` and this `drop` would never
        // run).
        unsafe { LLVMDisposeModule(self.module_raw()) };
    }
}

/// A non-owning handle to the module owned by an [`ExecutionEngine`].
/// Exposes the same module-level operations as [`Module`], but has no
/// `Drop` impl — the engine (`'a`) owns the underlying memory.
pub struct ModuleRef<'a, 'ctx> {
    raw: LLVMModuleRef,
    _marker: PhantomData<(&'a ExecutionEngine<'ctx>, &'ctx Context)>,
}

impl ModuleOps for ModuleRef<'_, '_> {
    fn module_raw(&self) -> LLVMModuleRef { self.raw }
}

// ── ExecutionEngine ──────────────────────────────────────────────────────

pub struct ExecutionEngine<'ctx> {
    raw: NonNull<LLVMOpaqueExecutionEngine>,
    /// The module this engine owns, captured at creation time so we can
    /// keep exposing module-level operations via [`Self::module`] without
    /// LLVM providing a direct "get the module back" accessor.
    module_raw: LLVMModuleRef,
    _marker: PhantomData<&'ctx Context>,
}

impl<'ctx> ExecutionEngine<'ctx> {
    fn as_raw(&self) -> LLVMExecutionEngineRef { self.raw.as_ptr() }

    /// A non-owning handle to this engine's module, letting you keep
    /// declaring/looking-up functions after the module has been handed to
    /// the JIT.
    #[must_use]
    pub fn module(&self) -> ModuleRef<'_, 'ctx> {
        ModuleRef { raw: self.module_raw, _marker: PhantomData }
    }

    /// Looks up `name` in this engine and calls it as a zero-argument
    /// function returning `f64`.
    ///
    /// # Safety
    /// The caller must guarantee that `name` refers to a function whose
    /// *actual* compiled signature is `extern "C" fn() -> f64` — LLVM's
    /// JIT has no way to check this, and calling through a
    /// mismatched-signature function pointer is undefined behaviour. In
    /// this crate, `codegen.rs` upholds this by always compiling
    /// zero-argument anonymous top-level expressions (`ANON_FN`) to
    /// exactly that signature.
    pub unsafe fn call_anon_f64(&self, name: &str) -> Result<f64, LlvmError> {
        let cname = cstring(name);
        // SAFETY: `self.raw` is a live engine; `cname` valid for the call.
        let addr = unsafe { LLVMGetFunctionAddress(self.as_raw(), cname.as_ptr()) };
        if addr == 0 {
            return Err(LlvmError::new(format!("function '{name}' not found in JIT engine")));
        }
        // SAFETY: caller upholds the signature invariant documented
        // above; `addr` is a non-null, JIT-compiled code address.
        let f: unsafe extern "C" fn() -> f64 = unsafe { core::mem::transmute(addr) };
        // SAFETY: same invariant — calling a `double()` function.
        Ok(unsafe { f() })
    }

    /// The engine's target data layout, as an LLVM data-layout string
    /// (suitable for `Module::set_data_layout` / `ModuleOps::set_data_layout`).
    #[must_use]
    pub fn target_data_layout(&self) -> String {
        // SAFETY: `self.raw` is a live engine.
        let target_data = unsafe { LLVMGetExecutionEngineTargetData(self.as_raw()) };
        // SAFETY: `target_data` is a live handle owned by the engine.
        let ptr = unsafe { LLVMCopyStringRepOfTargetData(target_data) };
        // SAFETY: `ptr` is a freshly-returned, unfreed LLVM message.
        unsafe { take_message(ptr) }
    }
}

impl Drop for ExecutionEngine<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.raw` is a live, uniquely-owned engine. Disposing
        // it also frees the module it owns (`self.module_raw`), which is
        // why `Module::into_execution_engine` forgets the `Module`
        // wrapper on success instead of letting it free the module too.
        unsafe { LLVMDisposeExecutionEngine(self.as_raw()) };
    }
}

// ── TargetMachine ────────────────────────────────────────────────────────

pub struct TargetMachine(NonNull<LLVMOpaqueTargetMachine>);

impl TargetMachine {
    fn as_raw(&self) -> LLVMTargetMachineRef { self.0.as_ptr() }

    /// Creates a target machine for the host ("native") target at
    /// aggressive optimization with default reloc/code-model settings,
    /// matching the tutorial's JIT configuration.
    pub fn host() -> Result<Self, LlvmError> {
        // SAFETY: always safe to call; returns an LLVM-owned message string.
        let triple_ptr = unsafe { LLVMGetDefaultTargetTriple() };
        // SAFETY: freshly-returned, unfreed LLVM message.
        let triple = unsafe { take_message(triple_ptr) };
        let c_triple = cstring(&triple);

        let mut target: LLVMTargetRef = ptr::null_mut();
        let mut err_msg: *mut c_char = ptr::null_mut();
        // SAFETY: `c_triple` valid for the call; out-params are valid,
        // writable local variables.
        let status = unsafe {
            LLVMGetTargetFromTriple(c_triple.as_ptr(), &raw mut target, &raw mut err_msg)
        };
        if status != 0 {
            // SAFETY: `err_msg` is a freshly-returned, unfreed message.
            return Err(LlvmError::new(unsafe { take_message(err_msg) }));
        }

        let cpu = cstring("generic");
        let features = cstring("");
        // SAFETY: `target` is a valid target handle just obtained above;
        // `c_triple`/`cpu`/`features` are valid C strings for the call.
        let raw = unsafe {
            LLVMCreateTargetMachine(
                target,
                c_triple.as_ptr(),
                cpu.as_ptr(),
                features.as_ptr(),
                LLVMCodeGenOptLevel::LLVMCodeGenLevelAggressive,
                LLVMRelocMode::LLVMRelocDefault,
                LLVMCodeModel::LLVMCodeModelDefault,
            )
        };
        let raw =
            NonNull::new(raw).ok_or_else(|| LlvmError::new("failed to create target machine"))?;
        Ok(Self(raw))
    }
}

impl Drop for TargetMachine {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a live, uniquely-owned target machine.
        unsafe { LLVMDisposeTargetMachine(self.as_raw()) };
    }
}

// ── one-time native-target initialization ───────────────────────────────

pub mod target {
    use super::{
        LLVM_InitializeNativeAsmParser,
        LLVM_InitializeNativeAsmPrinter,
        LLVM_InitializeNativeTarget,
        LLVMLinkInMCJIT,
        LlvmError,
    };

    /// Initializes the native target, its asm printer/parser, and links in
    /// the MCJIT backend. Must be called exactly once, before creating any
    /// [`super::TargetMachine`] or [`super::ExecutionEngine`]. Calling it
    /// more than once is harmless (LLVM's target-registry init is
    /// idempotent) but pointless — prefer calling it once at program
    /// startup (see `main.rs`) or guarding it with `std::sync::Once` (see
    /// the `codegen` test helpers, which each create their own engine).
    pub fn initialize_native() -> Result<(), LlvmError> {
        // SAFETY: these init functions are documented as safe to call
        // from a single thread at startup, with no live LLVM objects yet;
        // that's how every call site in this crate uses them.
        unsafe {
            if LLVM_InitializeNativeTarget() != 0 {
                return Err(LlvmError::new("failed to initialize native target"));
            }
            if LLVM_InitializeNativeAsmPrinter() != 0 {
                return Err(LlvmError::new("failed to initialize native asm printer"));
            }
            if LLVM_InitializeNativeAsmParser() != 0 {
                return Err(LlvmError::new("failed to initialize native asm parser"));
            }
            LLVMLinkInMCJIT();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// Native-target init is process-global and must only happen once.
    fn ensure_native_target_initialized() {
        static INITIALIZED: AtomicBool = AtomicBool::new(false);
        if INITIALIZED.swap(true, Ordering::AcqRel) {
            return;
        }
        target::initialize_native().expect("native target init failed");
    }

    #[test]
    fn context_create_and_drop() {
        let ctx = Context::create();
        drop(ctx);
    }

    #[test]
    fn module_add_and_get_function_round_trips() {
        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[f64_ty, f64_ty], false);

        let added = module.add_function("add", fn_ty);
        assert_eq!(added.count_params(), 2);

        let found = module
            .get_function("add")
            .expect("function should be found");
        assert_eq!(found.count_params(), 2);
        assert_eq!(found.get_name(), "add");
    }

    #[test]
    fn module_get_missing_function_is_none() {
        let ctx = Context::create();
        let module = ctx.create_module("m");
        assert!(module.get_function("nope").is_none());
    }

    #[test]
    fn const_float_reports_correct_value() {
        let ctx = Context::create();
        let val = ctx.f64_type().const_float(3.5);
        assert!(val.is_const());
        assert_eq!(val.get_constant(), Some((3.5, false)));
    }

    #[test]
    fn builder_cannot_build_before_position_at_end() {
        // This is a compile-time property, not a runtime one — the
        // following would fail to compile if uncommented, because
        // `build_float_add` only exists on `Builder<'ctx, Positioned>`:
        //
        // let ctx = Context::create();
        // let builder = ctx.create_builder();
        // builder.build_float_add(a, b, "x"); // ERROR: no method `build_float_add`
        //
        // We can't assert a compile failure at runtime, so this test just
        // documents the guarantee and exercises the happy path below.
        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        let f = module.add_function("f", fn_ty);
        let bb = ctx.append_basic_block(f, "entry");

        let builder = ctx.create_builder();
        let positioned = builder.position_at_end(bb);

        let a = f64_ty.const_float(1.0);
        let b = f64_ty.const_float(2.0);
        let sum = positioned.build_float_add(a, b, "addtmp");
        assert_eq!(sum.get_constant(), Some((3.0, false)));
    }

    #[test]
    fn function_verify_succeeds_for_well_formed_function() {
        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        let f = module.add_function("f", fn_ty);
        let bb = ctx.append_basic_block(f, "entry");
        let builder = ctx.create_builder().position_at_end(bb);
        builder.build_return(f64_ty.const_float(1.0));

        assert!(f.verify(false));
    }

    #[test]
    fn function_delete_removes_it_from_module() {
        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        let f = module.add_function("gone", fn_ty);
        assert!(module.get_function("gone").is_some());

        // SAFETY: `f` has no derived `BasicBlock`/`FloatValue` in use, and
        // we don't touch `f` again after this.
        unsafe { f.delete() };
        assert!(module.get_function("gone").is_none());
    }

    #[test]
    fn execution_engine_takes_ownership_and_module_ref_still_works() {
        ensure_native_target_initialized();

        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        module.add_function("pre_existing", fn_ty);

        let engine = module
            .into_execution_engine(0)
            .expect("engine creation failed");

        // Module-level ops still work through the engine after the
        // `Module` wrapper has been consumed/forgotten.
        assert!(engine.module().get_function("pre_existing").is_some());
        let added = engine.module().add_function("added_after", fn_ty);
        assert_eq!(added.count_params(), 0);
    }

    #[test]
    fn jit_compiles_and_runs_constant_function() {
        ensure_native_target_initialized();

        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        let f = module.add_function("__anon_expr", fn_ty);
        let bb = ctx.append_basic_block(f, "entry");
        let builder = ctx.create_builder().position_at_end(bb);
        builder.build_return(f64_ty.const_float(42.0));
        assert!(f.verify(false));

        let engine = module
            .into_execution_engine(0)
            .expect("engine creation failed");

        // SAFETY: `__anon_expr` was compiled above as exactly `double()`.
        let result = unsafe { engine.call_anon_f64("__anon_expr") }.expect("call failed");
        assert!((result - 42.0).abs() < f64::EPSILON);
    }

    #[test]
    fn target_machine_host_creates_successfully() {
        ensure_native_target_initialized();
        let _machine = TargetMachine::host().expect("target machine creation failed");
    }

    #[test]
    fn run_passes_optimizes_module_without_error() {
        ensure_native_target_initialized();

        let ctx = Context::create();
        let module = ctx.create_module("m");
        let f64_ty = ctx.f64_type();
        let fn_ty = f64_ty.fn_type(&[], false);
        let f = module.add_function("f", fn_ty);
        let bb = ctx.append_basic_block(f, "entry");
        let builder = ctx.create_builder().position_at_end(bb);
        let a = f64_ty.const_float(2.0);
        let b = f64_ty.const_float(3.0);
        let sum = builder.build_float_add(a, b, "addtmp");
        builder.build_return(sum);

        let machine = TargetMachine::host().expect("target machine creation failed");
        module
            .run_passes("instcombine,reassociate,gvn,simplifycfg", &machine)
            .expect("run_passes failed");
    }
}
