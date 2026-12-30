//! 模块链接域：link_module 实例化、resolve_export、module namespace 构建/物化、
//! export* 收集与 ModuleGraph GC 根快照。阶段 5 从原 pipeline.rs 机械搬出。

use crate::module::{
    CompiledModule, ExportEntry, ImportedName, ModuleError, ModuleGraph, ModuleIdentity,
    ModuleLoadState, ModuleStatus, ModuleType, RequestEntry, RuntimeModule,
};
use crate::{EngineError, RunResult};
use js_runtime::value::Value;
use js_vm::Interpreter;
use std::collections::{BTreeMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
/// Snapshot every GC value the [`ModuleGraph`] holds OUTSIDE the interpreter:
/// namespace shells and deferred namespaces, per-module identity/source cells,
/// environment cells, evaluation and default-export values, and the
/// dynamic-import waiter promises. The graph is plain Rust state — invisible
/// to the interpreter's precise GC roots — so the engine installs this
/// snapshot as host roots ([`js_vm::Interpreter::install_host_roots`]) before
/// every round of bytecode execution. Without it a minor GC that fires while
/// such a value is reachable only through the graph collects a LIVE object:
/// the payload's inner allocations are freed and later reused, and reads
/// through the stale handle return subtly corrupted data (observed as flaky
/// module-namespace `@@toStringTag` lookups in the test262
/// `dynamic-import/namespace` suite).
pub(crate) fn module_graph_gc_roots(
    graph: &ModuleGraph,
) -> (Vec<Value>, Vec<js_runtime::value::Cell>) {
    let mut values = Vec::new();
    let mut cells = Vec::new();
    for module in &graph.modules {
        if let Some(namespace) = &module.namespace {
            values.push(namespace.clone());
        }
        if let Some(namespace) = &module.deferred_namespace {
            values.push(namespace.clone());
        }
        if let Some(value) = &module.evaluation_value {
            values.push(value.clone());
        }
        if let Some(value) = &module.default_export_value {
            values.push(value.clone());
        }
        cells.push(module.namespace_cell.clone());
        cells.push(module.module_source_cell.clone());
        cells.extend(module.environment.cells().iter().cloned());
        values.extend(
            module
                .dynamic_import_waiters
                .iter()
                .map(|(_, promise)| Value::object(promise.clone())),
        );
    }
    for waiter in &graph.dynamic_deferred_waiters {
        values.push(Value::object(waiter.promise.clone()));
    }
    (values, cells)
}

pub(crate) fn instantiate_module_functions_from(
    interpreter: &mut js_vm::Interpreter,
    graph: &mut ModuleGraph,
    code_ids: &[js_runtime::code::CodeId],
    module_instance_ids: &[js_runtime::code::ModuleInstanceId],
    first: usize,
) -> Result<(), EngineError> {
    for module_index in first..graph.modules.len() {
        if graph.status(module_index) != ModuleStatus::Linked {
            continue;
        }
        let module = &mut graph.modules[module_index];
        for &(slot, function_id) in &module.compiled.bytecode.module_function_initializers {
            let value = interpreter
                .instantiate_module_function_in_realm(
                    &module.compiled.bytecode,
                    module_index,
                    function_id,
                    module.environment.cells_mut(),
                    code_ids[module_index],
                    Some(module_instance_ids[module_index]),
                )
                .map_err(|message| {
                    EngineError::Module(ModuleError::Link {
                        module: module.key.clone(),
                        message,
                    })
                })?;
            // Hoisted module-level NAMED function declarations are `var`-flavored
            // slots (already-initialized mutable cells): assign via SetMutable.
            // A `*default*` export of an anonymous function/class is a
            // `let`-flavored slot (TDZ until this initializer runs):
            // InitializeBinding. Route through the matching cell method so both
            // kinds link cleanly under the block-aware slot model.
            let binding = module.environment.binding(usize::from(slot));
            let kind = module
                .compiled
                .bytecode
                .main
                .locals
                .kinds()
                .get(usize::from(slot))
                .copied()
                .unwrap_or(js_bytecode::local::BindingKind::Var);
            let result = if matches!(
                kind,
                js_bytecode::local::BindingKind::Let | js_bytecode::local::BindingKind::Const
            ) {
                binding.initialize(value)
            } else {
                binding.set(value)
            };
            result.map_err(|_| {
                EngineError::Module(ModuleError::Link {
                    module: module.key.clone(),
                    message: format!("cannot initialize function slot {slot}"),
                })
            })?;
        }
    }
    Ok(())
}

pub(crate) fn link_module(graph: &mut ModuleGraph, index: usize) -> Result<(), ModuleError> {
    match graph.status(index) {
        ModuleStatus::Linked
        | ModuleStatus::Evaluating
        | ModuleStatus::EvaluatingAsync
        | ModuleStatus::Evaluated => return Ok(()),
        ModuleStatus::Linking => return Ok(()),
        ModuleStatus::Errored => {
            return Err(ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: "module is already in an errored state".into(),
            })
        }
        ModuleStatus::Unlinked => {}
    }
    graph.set_status(index, ModuleStatus::Linking);

    let dependency_order: Vec<_> = graph.modules[index]
        .metadata
        .requests
        .iter()
        .filter_map(|request| graph.modules[index].dependencies.get(request).copied())
        .collect();
    for dependency in dependency_order {
        if let Err(error) = link_module(graph, dependency) {
            graph.set_status(index, ModuleStatus::Errored);
            return Err(error);
        }
    }

    let imports = graph.modules[index].metadata.imports.clone();
    let mut bindings = Vec::with_capacity(imports.len());
    for import in imports {
        let dependency = *graph.modules[index]
            .dependencies
            .get(&import.request)
            .ok_or_else(|| ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: format!("request {} was not loaded", import.request.describe()),
            })?;
        let cell = match import.imported {
            ImportedName::Name(name) => {
                resolve_export(graph, dependency, &name, &mut HashSet::new())?.ok_or_else(|| {
                    ModuleError::Link {
                        module: graph.modules[index].key.clone(),
                        message: format!(
                            "module `{}` ({:?}) does not export `{name}`",
                            graph.modules[dependency].key, graph.modules[dependency].module_type
                        ),
                    }
                })?
            }
            // Source-phase import (C4): bind the local immutable import slot
            // directly to the TARGET module's `module_source_cell`. Two source
            // imports resolving to the same Module Record therefore observe
            // cell identity (required for unambiguous star re-export).
            ImportedName::Source => graph.modules[dependency].module_source_cell.clone(),
            ImportedName::Namespace => {
                if import.phase == js_syntax::ImportPhase::Defer {
                    let namespace = module_namespace_deferred(graph, dependency)?;
                    js_runtime::value::Cell::initialized(namespace, false)
                } else {
                    let _ = module_namespace(graph, dependency)?;
                    graph.modules[dependency].namespace_cell.clone()
                }
            }
        };
        bindings.push((import.local_slot, cell));
    }
    for (slot, cell) in bindings {
        graph.modules[index]
            .environment
            .create_import_binding(slot, cell);
    }
    // ModuleDeclarationInstantiation validates every indirect export even when
    // no importer happens to request it.
    let indirect_exports: Vec<String> = graph.modules[index]
        .metadata
        .exports
        .iter()
        .filter_map(|export| match export {
            ExportEntry::Indirect { exported, .. } => Some(exported.clone()),
            _ => None,
        })
        .collect();
    for exported in indirect_exports {
        if resolve_export(graph, index, &exported, &mut HashSet::new())?.is_none() {
            graph.set_status(index, ModuleStatus::Errored);
            return Err(ModuleError::Link {
                module: graph.modules[index].key.clone(),
                message: format!("indirect export `{exported}` cannot be resolved"),
            });
        }
    }
    graph.set_status(index, ModuleStatus::Linked);
    Ok(())
}

/// If `cell` is (or indirectly points at) some runtime module's
/// `module_source_cell`, return that source cell. This is the cell-identity
/// test that lets a source-phase re-export (`import source x; export { x };`)
/// resolve to the underlying ModuleSource. [`Cell::ptr_eq`] already recurses
/// through indirect import cells, so a local binding created via
/// `create_import_binding(slot, target.module_source_cell)` is recognised here.
pub(crate) fn find_module_source_cell(
    graph: &ModuleGraph,
    cell: &js_runtime::value::Cell,
) -> Option<js_runtime::value::Cell> {
    for module in &graph.modules {
        if js_runtime::value::Cell::ptr_eq(cell, &module.module_source_cell) {
            return Some(module.module_source_cell.clone());
        }
    }
    None
}

pub(crate) fn resolve_export(
    graph: &ModuleGraph,
    index: usize,
    name: &str,
    resolve_set: &mut HashSet<(usize, String)>,
) -> Result<Option<js_runtime::value::Cell>, ModuleError> {
    if !resolve_set.insert((index, name.to_string())) {
        return Ok(None);
    }
    let module = &graph.modules[index];
    for export in &module.metadata.exports {
        match export {
            ExportEntry::Local {
                exported,
                local_slot,
            } if exported == name => {
                let local_cell = module.environment.binding(*local_slot);
                // Source-phase re-export (C4): `import source x from "...";
                // export { x };` reclassifies into an indirect ExportEntry
                // whose [[BindingName]] is ~source~. We detect it by cell
                // identity — the local binding was created as an immutable
                // import of the target's `module_source_cell`. Resolving the
                // re-export therefore returns that shared source cell, which is
                // what makes `ns.x` and named re-imports observe the
                // ModuleSource and what lets two star exports of the same
                // source binding agree (unambiguous).
                if let Some(source_cell) = find_module_source_cell(graph, &local_cell) {
                    return Ok(Some(source_cell));
                }
                return Ok(Some(local_cell));
            }
            ExportEntry::Indirect {
                exported,
                request,
                imported,
            } if exported == name => {
                let dependency = module.dependencies[request];
                return resolve_export(graph, dependency, imported, resolve_set);
            }
            ExportEntry::Namespace { exported, request } if exported == name => {
                let dependency = module.dependencies[request];
                return Ok(Some(graph.modules[dependency].namespace_cell.clone()));
            }
            _ => {}
        }
    }
    if name == "default" {
        return Ok(None);
    }
    let mut star_resolution = None;
    for export in &module.metadata.exports {
        let ExportEntry::Star { request } = export else {
            continue;
        };
        let dependency = module.dependencies[request];
        if let Some(cell) = resolve_export(graph, dependency, name, resolve_set)? {
            if let Some(previous) = &star_resolution {
                if !js_runtime::value::Cell::ptr_eq(previous, &cell) {
                    return Err(ModuleError::Link {
                        module: module.key.clone(),
                        message: format!("export `{name}` is ambiguous across star exports"),
                    });
                }
            } else {
                star_resolution = Some(cell);
            }
        }
    }
    Ok(star_resolution)
}

pub(crate) fn module_namespace(graph: &mut ModuleGraph, index: usize) -> Result<Value, ModuleError> {
    if let Some(namespace) = &graph.modules[index].namespace {
        return Ok(namespace.clone());
    }
    let namespace = build_module_namespace(graph, index, None)?;
    graph.modules[index].namespace = Some(namespace.clone());
    Ok(namespace)
}

pub(crate) fn module_namespace_deferred(graph: &mut ModuleGraph, index: usize) -> Result<Value, ModuleError> {
    if let Some(namespace) = &graph.modules[index].deferred_namespace {
        return Ok(namespace.clone());
    }
    // Static defer bindings create their namespace shell before the graph-wide
    // materialization pass. A dynamic `import.defer()` may create it after that
    // pass, so build the live export map immediately instead of returning a
    // permanently-empty late shell.
    let namespace = build_module_namespace(graph, index, Some(index))?;
    graph.modules[index].deferred_namespace = Some(namespace.clone());
    Ok(namespace)
}

pub(crate) fn build_module_namespace(
    graph: &ModuleGraph,
    index: usize,
    deferred_module: Option<usize>,
) -> Result<Value, ModuleError> {
    let mut names = HashSet::new();
    collect_export_names(graph, index, &mut HashSet::new(), &mut names);
    let mut exports = BTreeMap::new();
    for name in names {
        match resolve_export(graph, index, &name, &mut HashSet::new()) {
            Ok(Some(cell)) => {
                exports.insert(name, cell);
            }
            Ok(None) | Err(ModuleError::Link { .. }) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Value::object(
        js_runtime::object::ObjectData::module_namespace_with_deferred(exports, deferred_module),
    ))
}

pub(crate) fn materialize_namespaces_from(graph: &mut ModuleGraph, first: usize) -> Result<(), EngineError> {
    for index in first..graph.modules.len() {
        if graph.status(index) != ModuleStatus::Linked {
            continue;
        }
        let built = build_module_namespace(graph, index, None).map_err(EngineError::Module)?;
        let exports = match built.data() {
            js_runtime::value::ValueData::Object(object) => {
                object.borrow().module_namespace_slot().cloned().unwrap_or_default()
            }
            _ => unreachable!(),
        };
        for namespace in [
            graph.modules[index].namespace.as_ref(),
            graph.modules[index].deferred_namespace.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            if let js_runtime::value::ValueData::Object(object) = namespace.data() {
                object.borrow_mut().set_module_namespace(Some(exports.clone()));
            }
        }
    }
    Ok(())
}

pub(crate) fn collect_export_names(
    graph: &ModuleGraph,
    index: usize,
    visited: &mut HashSet<usize>,
    names: &mut HashSet<String>,
) {
    if !visited.insert(index) {
        return;
    }
    for export in &graph.modules[index].metadata.exports {
        match export {
            ExportEntry::Local { exported, .. }
            | ExportEntry::Indirect { exported, .. }
            | ExportEntry::Namespace { exported, .. } => {
                names.insert(exported.clone());
            }
            ExportEntry::Star { request } => {
                let dependency = graph.modules[index].dependencies[request];
                let mut star_names = HashSet::new();
                collect_export_names(graph, dependency, visited, &mut star_names);
                names.extend(star_names.into_iter().filter(|name| name != "default"));
            }
        }
    }
}
