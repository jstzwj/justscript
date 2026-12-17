//! Inspect one function without executing any JavaScript.
use js_codegen::{isa, lower_function};
use js_syntax::SourceFile;
use std::sync::Arc;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let src = args
        .next()
        .ok_or("usage: ir '<script>' [function-index] [triple]")?;
    let id = args.next().map(|s| s.parse()).transpose()?.unwrap_or(0);
    let target = match args.next() {
        Some(name) => isa::named_target(&name)?,
        None => isa::host_target()?,
    };
    let program = js_parser::parse_script(&src).map_err(|e| format!("{e:?}"))?;
    let source = Arc::new(SourceFile::new("<input>", src));
    let module =
        js_bytecode::compile_program_with_source(&program, source).map_err(|e| format!("{e:?}"))?;
    let lowered = lower_function(&module, id, target.as_ref()).map_err(|e| e.to_string())?;
    println!(
        "; {}({} parameters) on {}",
        lowered.name,
        lowered.param_count,
        target.triple()
    );
    println!("{}", lowered.ir.display());
    Ok(())
}
