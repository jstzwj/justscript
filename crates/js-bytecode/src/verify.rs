//! Structural bytecode verification.
//!
//! Bytecode is an internal trust boundary: the interpreter and native
//! backends may assume that table indices and control-flow targets have been
//! checked once before execution. Semantic JavaScript errors never belong in
//! this layer; a verification failure is always an engine/compiler fault.
//!
//! 阶段 10 寄存器机：指令级校验（槽位角色/索引上界/staging 越界 + def-use
//! 活性数据流）委托 [`crate::reg::verify_reg`]；本文件保留跨表结构不变量
//! （source_map 对齐、形参/局部数、upvalue 名表、direct-eval 站点、handler
//! 目标与 catch_reg 上界）。

use crate::reg::{RegHandlerSpec, RegVerifySpec};
use crate::{BytecodeFunction, BytecodeModule, Opcode};
use std::fmt;

/// Version of the in-memory bytecode contract. This is intentionally separate
/// from any future serialized file-format version.
pub const BYTECODE_FORMAT_VERSION: u32 = 22;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifyError {
    pub function: usize,
    pub pc: Option<usize>,
    pub message: String,
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.pc {
            Some(pc) => write!(f, "function {} pc {}: {}", self.function, pc, self.message),
            None => write!(f, "function {}: {}", self.function, self.message),
        }
    }
}

/// Verify all structural invariants required by every execution backend.
pub fn verify_module(module: &BytecodeModule) -> Result<(), Vec<VerifyError>> {
    let mut errors = Vec::new();
    if module.is_module && (module.is_global_body || !module.main.is_strict) {
        errors.push(VerifyError {
            function: 0,
            pc: None,
            message: "invalid module entry flags".into(),
        });
    }
    for &(slot, id) in &module.module_function_initializers {
        if !module.is_module
            || slot >= module.main.locals.slot_count()
            || id == 0
            || id as usize > module.functions.len()
        {
            errors.push(VerifyError {
                function: 0,
                pc: None,
                message: "invalid module function initializer".into(),
            });
        }
    }
    verify_function(module, &module.main, 0, &mut errors);
    for (index, function) in module.functions.iter().enumerate() {
        verify_function(module, function, index + 1, &mut errors);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn verify_function(
    module: &BytecodeModule,
    function: &BytecodeFunction,
    function_id: usize,
    errors: &mut Vec<VerifyError>,
) {
    if function.code.len() != function.source_map.len() {
        errors.push(VerifyError {
            function: function_id,
            pc: None,
            message: format!(
                "instruction/source-map length mismatch: {} != {}",
                function.code.len(),
                function.source_map.len()
            ),
        });
    }
    if function.is_class_constructor
        && (function_id == 0
            || !function.is_strict
            || function.is_arrow
            || function.is_generator
            || function.is_async
            || function.is_method)
    {
        errors.push(VerifyError {
            function: function_id,
            pc: None,
            message: "invalid class constructor flags".into(),
        });
    }
    if function.prologue_end != 0
        && (!function.is_generator || function.prologue_end as usize >= function.code.len())
    {
        errors.push(VerifyError {
            function: function_id,
            pc: None,
            message: "invalid generator body entry".into(),
        });
    }
    for (pc, instruction) in function.code.iter().enumerate() {
        let valid = match instruction.op {
            Opcode::AddDisposableResource if instruction.b != 0 => {
                if instruction.b > 1 {
                    errors.push(VerifyError {
                        function: function_id,
                        pc: Some(pc),
                        message: "invalid disposable resource kind".into(),
                    });
                }
                function.is_async || (function_id == 0 && module.is_module)
            }
            Opcode::Yield | Opcode::YieldStar => function.is_generator,
            Opcode::AsyncGeneratorAwaitReturn => function.is_generator && function.is_async,
            Opcode::Await | Opcode::AsyncIterClose => {
                function.is_async || (function_id == 0 && module.is_module)
            }
            _ => continue,
        };
        if !valid || pc < function.prologue_end as usize {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: "suspension outside a resumable function body".into(),
            });
        }
    }
    if function.param_count > function.locals.slot_count() {
        errors.push(VerifyError {
            function: function_id,
            pc: None,
            message: format!(
                "parameter count {} exceeds local slot count {}",
                function.param_count,
                function.locals.slot_count()
            ),
        });
    }
    if function.upvalues.len() != function.upvalue_names.len() {
        errors.push(VerifyError {
            function: function_id,
            pc: None,
            message: format!(
                "upvalue/name length mismatch: {} != {}",
                function.upvalues.len(),
                function.upvalue_names.len()
            ),
        });
    }
    // Every direct eval must have exactly one lexical snapshot at this PC.
    let mut eval_sites = std::collections::HashSet::new();
    for site in &function.eval_environments {
        if !eval_sites.insert(site.pc) {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(site.pc as usize),
                message: "duplicate direct-eval site".into(),
            });
        }
        let instruction = function.code.get(site.pc as usize);
        if !instruction.is_some_and(|instruction| {
            matches!(
                instruction.op,
                Opcode::CallDirectEval | Opcode::CallDirectEvalWithArgumentList
            )
        }) {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(site.pc as usize),
                message: "direct-eval environment does not point at a direct-eval opcode".into(),
            });
        }
        for binding in &site.bindings {
            let valid = match binding.source {
                crate::module::EvalBindingSource::Local(slot)
                | crate::module::EvalBindingSource::LocalAfterWith(slot, _) => {
                    usize::from(slot) < function.locals.slot_count() as usize
                }
                crate::module::EvalBindingSource::Upvalue(slot)
                | crate::module::EvalBindingSource::UpvalueAfterWith(slot, _) => {
                    usize::from(slot) < function.upvalues.len()
                }
            };
            if !valid {
                errors.push(VerifyError {
                    function: function_id,
                    pc: Some(site.pc as usize),
                    message: format!(
                        "direct-eval binding `{}` refers outside its frame",
                        binding.name
                    ),
                });
            }
        }
    }

    for parts in &function.array_segments {
        let mut depth = 0;
        let valid = !parts.is_empty()
            && parts.len() <= crate::module::ARRAY_SEGMENT_LIMIT
            && parts.iter().all(|part| {
                if let crate::module::ArrayPart::Array(count) = part {
                    if depth < *count as usize {
                        return false;
                    }
                    depth -= *count as usize;
                }
                depth += 1;
                true
            });
        if !valid {
            errors.push(VerifyError {
                function: function_id,
                pc: None,
                message: "invalid array literal segment".into(),
            });
        }
    }
    for site in &function.template_sites {
        if site.raw.is_empty() || site.raw.len() != site.cooked.len() {
            errors.push(VerifyError {
                function: function_id,
                pc: None,
                message: "invalid template site layout".into(),
            });
        }
    }

    // An upvalue index is relative to the creating frame. Checking the
    // child's instructions alone cannot validate that side of the edge.
    let mut check_capture = |id: usize, pc: Option<usize>| {
        let Some(child) = id.checked_sub(1).and_then(|i| module.functions.get(i)) else {
            return; // function indices are validated separately
        };
        for (slot, capture) in child.upvalues.iter().enumerate() {
            let limit = if capture.is_local {
                function.locals.slot_count() as usize
            } else {
                function.upvalues.len()
            };
            if capture.index as usize >= limit {
                errors.push(VerifyError {
                    function: function_id,
                    pc,
                    message: format!(
                        "function {id} capture {slot} refers outside its parent frame"
                    ),
                });
            }
        }
    };
    for (pc, ins) in function.code.iter().enumerate() {
        match ins.op {
            Opcode::LdaFunction => check_capture(ins.b as usize, Some(pc)),
            Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate => check_capture(ins.c as usize, Some(pc)),
            _ => {}
        }
    }
    if function_id == 0 {
        for &(_, id) in &module.module_function_initializers {
            check_capture(id as usize, None);
        }
        for (_, id) in &module.global_declarations.functions {
            check_capture(*id as usize, None);
        }
    }
    for (pc, ins) in function.code.iter().enumerate() {
        if ins.op == Opcode::AppendArrayLiteral
            && ins.array_segment() >= function.array_segments.len()
        {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: "invalid array literal segment index".into(),
            });
        }
        if matches!(
            ins.op,
            Opcode::CallDirectEval | Opcode::CallDirectEvalWithArgumentList
        ) && !eval_sites.contains(&(pc as u32))
        {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: "missing direct-eval environment".into(),
            });
        }
        let phase = match ins.op {
            Opcode::DynamicImport => Some(js_syntax::ImportPhase::Eval),
            Opcode::DynamicImportSource => Some(js_syntax::ImportPhase::Source),
            Opcode::DynamicImportDefer => Some(js_syntax::ImportPhase::Defer),
            _ => None,
        };
        if phase.is_some()
            && ins.d != u16::MAX
            && module
                .dynamic_import_requests
                .get(ins.d as usize)
                .map(|r| r.phase)
                != phase
        {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: "invalid dynamic import request".into(),
            });
        }
        if ins.op == Opcode::NewRegex && module.constants.regexp_parts(ins.b).is_none() {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: "invalid RegExp constant".into(),
            });
        }
        let name = match ins.op {
            Opcode::GetPrivate | Opcode::PrivateIn => ins.c,
            Opcode::SetPrivate
            | Opcode::DefinePrivate
            | Opcode::DefinePrivateMethod
            | Opcode::DefinePrivateGetter
            | Opcode::DefinePrivateSetter
            | Opcode::DefinePrivateMethodTemplate
            | Opcode::DefinePrivateGetterTemplate
            | Opcode::DefinePrivateSetterTemplate => ins.b,
            _ => continue,
        };
        if module.constants.private_name(name).is_none() {
            errors.push(VerifyError {
                function: function_id,
                pc: Some(pc),
                message: format!("invalid private-name constant {name}"),
            });
        }
    }
    for (index, jump) in function.abrupt_jumps.iter().enumerate() {
        if jump.target_pc as usize > function.code.len() || jump.handler_count == 0 {
            errors.push(VerifyError {
                function: function_id,
                pc: None,
                message: format!("invalid abrupt jump {index} to {}", jump.target_pc),
            });
        }
    }
    for (index, handler) in function.handlers.iter().enumerate() {
        if handler.catch_pc.is_none() && handler.finally_pc.is_none() {
            errors.push(VerifyError {
                function: function_id,
                pc: None,
                message: format!("handler {index} has no target"),
            });
        }
        for (kind, target) in [("catch", handler.catch_pc), ("finally", handler.finally_pc)] {
            if target.is_some_and(|pc| pc as usize >= function.code.len()) {
                errors.push(VerifyError {
                    function: function_id,
                    pc: None,
                    message: format!("handler {index} has invalid {kind} target {target:?}"),
                });
            }
        }
        if handler.catch_pc.is_some() && handler.catch_reg >= function.register_count {
            errors.push(VerifyError {
                function: function_id,
                pc: None,
                message: format!(
                    "handler {index} catch_reg {} out of range (register_count={})",
                    handler.catch_reg, function.register_count
                ),
            });
        }
    }

    // 指令级：槽位角色/上界 + def-use 活性数据流（must-defined 位图）。
    let reg_handlers: Vec<RegHandlerSpec> = function
        .handlers
        .iter()
        .map(|h| RegHandlerSpec {
            catch_pc: h.catch_pc,
            finally_pc: h.finally_pc,
            catch_reg: h.catch_reg,
        })
        .collect();
    let abrupt_jump_targets: Vec<u16> = function
        .abrupt_jumps
        .iter()
        .map(|j| j.target_pc)
        .collect();
    let spec = RegVerifySpec {
        code: &function.code,
        register_count: function.register_count,
        handlers: &reg_handlers,
        abrupt_jump_targets: &abrupt_jump_targets,
        constants_len: module.constants.len(),
        functions_len: module.functions.len(),
        locals_len: function.locals.slot_count(),
        upvalues_len: function.upvalues.len(),
        template_sites_len: function.template_sites.len(),
        ref_count: function.ref_count,
    };
    for err in crate::reg::verify_reg(&spec) {
        errors.push(VerifyError {
            function: function_id,
            pc: Some(err.pc),
            message: err.message,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reg::Instruction;
    use crate::{ConstantPool, Opcode};
    use js_syntax::Span;

    #[test]
    fn accepts_compiler_output() {
        let program =
            js_syntax::ast::Program::new(Span::DUMMY, js_syntax::ast::ProgramKind::Script, vec![]);
        let module = crate::compile_program(&program).expect("compile");
        verify_module(&module).expect("valid bytecode");
    }

    #[test]
    fn rejects_out_of_range_constant() {
        let mut function = BytecodeFunction::new(Span::DUMMY, "<main>", 0);
        function.register_count = 1;
        function.code.push(Instruction::ab(Opcode::LdaConst, 0, 7));
        function.source_map.push(Span::DUMMY);
        let module = BytecodeModule::new(ConstantPool::new(), function);
        let errors = verify_module(&module).expect_err("invalid constant index");
        assert!(errors[0].message.contains("constant index"));
    }

    #[test]
    fn rejects_missing_and_malformed_array_literal_segments() {
        use crate::module::ArrayPart;
        let mut function = BytecodeFunction::new(Span::DUMMY, "<main>", 0);
        function.register_count = 1;
        function.code.push(Instruction::abc(Opcode::NewArray, 0, 0, 0));
        function.code.push(Instruction::abc(Opcode::AppendArrayLiteral, 0, 0, 1));
        function.code.push(Instruction::a(Opcode::Return, 0));
        function.source_map.resize(function.code.len(), Span::DUMMY);
        function.array_segments.push(vec![ArrayPart::Array(1)]);
        let module = BytecodeModule::new(ConstantPool::new(), function);
        let errors = verify_module(&module).expect_err("invalid segments");
        assert!(errors.iter().any(|e| e.message == "invalid array literal segment"));
        assert!(errors.iter().any(|e| e.message == "invalid array literal segment index"));
    }

    #[test]
    fn rejects_instruction_source_map_mismatch() {
        let mut function = BytecodeFunction::new(Span::DUMMY, "<main>", 0);
        function.register_count = 1;
        function.code.push(Instruction::a(Opcode::Return, 0));
        let module = BytecodeModule::new(ConstantPool::new(), function);
        let errors = verify_module(&module).expect_err("missing source-map entry");
        assert!(errors[0].message.contains("source-map length mismatch"));
    }

    /// 阶段 10 L1 门：代表性语言面（可选链/解构/生成器/类字段/spread/
    /// with/direct eval/try-finally/嵌套调用/模板/逻辑赋值/更新/for-of/
    /// for-in/switch/标签）全部编译并过 def-use 活性数据流校验。
    #[test]
    fn representative_sources_pass_reg_verification() {
        let sources = [
            // 可选链 + 链中调用 + 短路。
            "let r = a?.b.c?.(x, ...ys)?.d ?? e; r = f && g || h;",
            // 解构：数组/对象/rest/默认值/nested/member 目标。
            "let [a = 1, {b: {c}}, ...rest] = src; ({x: o.k} = v); [p[0]] = q;",
            // 生成器 + await + yield*。
            "async function* g(){ yield 1; await 2; yield* it; return 3; }",
            // 类：字段/computed key/私有/静态块/派生构造器 super。
            "class A extends B { #p = 1; [k()] = 2; static { s(); } m(){ super.n(); } }",
            // spread 数组/对象/调用/new。
            "f(...a, b, ...c); let o2 = {...o, k: 1}; new D(...args); let arr = [,0,,2,];",
            // with + direct eval + 嵌套作用域。
            "with (o) { let z = eval('1 + q'); }",
            // try/catch/finally + catch 模式 + 嵌套。
            "try { t(); } catch ({m, n}) { u(m); } finally { fin(); }",
            // 嵌套调用/模板/tagged template/更新/复合赋值/逻辑赋值。
            "let s = `a${x}b${tag`t${y}`}c`; i++; ++j; o.k += 2; v &&= w; z ??= q;",
            // for-of/for-in/for/标签 continue/switch。
            "outer: for (const [k2, v2] of pairs) { for (k3 in obj) { if (k3) continue outer; } }",
            "for (let i2 = 0; i2 < 10; i2++) { switch (i2) { case 1: break; default: } }",
            // super 属性读写/delete/私有 in/instanceof/in。
            "class C2 extends B2 { set(){ super.f = 1; let t = super.g; delete super.h; } }",
            "class C3 { #x; has(o3){ return #x in o3; } } let io = k4 in o4; let inst = a5 instanceof F5;",
            // using 声明 + for-using。
            "{ using res = open(); for (using r2 of list) consume(r2); }",
        ];
        for source in sources {
            let program = js_parser::parse_script(source)
                .unwrap_or_else(|_| panic!("parse failed: {source}"));
            let module = crate::compile_program(&program)
                .unwrap_or_else(|_| panic!("compile failed: {source}"));
            // verify_module 校验 <main> 与全部嵌套函数。
            if let Err(errs) = verify_module(&module) {
                panic!("verify failed for {source}:\n{errs:?}");
            }
        }
    }
}

#[cfg(test)]
mod disasm_probe {
    #[test]
    #[ignore]
    fn dump() {
        let src = std::env::var("PROBE_SRC").unwrap_or_else(|_| {
            "function add(x){return y=>x+y} let a=[1,2];a[1]=add(a[0])(a[1]);a[1]".into()
        });
        let program = js_parser::parse_script(&src).unwrap();
        let module = crate::compile_program(&program).unwrap();
        let mut out = String::new();
        for (i, ins) in module.main.code.iter().enumerate() {
            out.push_str(&format!("{:3}: {}\n", i, crate::disasm::instruction(ins)));
        }
        eprintln!("== <main> (register_count={})\n{}", module.main.register_count, out);
        for (fi, f) in module.functions.iter().enumerate() {
            let mut fo = String::new();
            for (i, ins) in f.code.iter().enumerate() {
                fo.push_str(&format!("{:3}: {}\n", i, crate::disasm::instruction(ins)));
            }
            eprintln!("== fn{} {} (register_count={})\n{}", fi + 1, f.name, f.register_count, fo);
        }
    }
}
