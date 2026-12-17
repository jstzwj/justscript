//! Interactive and piped input share one global environment per session.

use js_engine::{Engine, ExecutionMode, Value};
use js_runtime::value::ValueData;
use js_syntax::ProgramKind;
use std::io::{self, BufRead, IsTerminal, Write};

pub fn run(engine: &mut Engine) -> io::Result<()> {
    match engine.config().mode {
        ExecutionMode::Aot => {
            return Err(io::Error::other(
                "AOT targets object files and cannot run a REPL. Use --mode interpret.",
            ))
        }
        ExecutionMode::Jit if !cfg!(feature = "jit") => {
            return Err(io::Error::other(
                "JIT backend not enabled. Use --mode interpret for the REPL.",
            ))
        }
        ExecutionMode::Interpret | ExecutionMode::AstWalk | ExecutionMode::Jit => {}
    }

    let mut input = io::stdin().lock();
    let interactive = input.is_terminal() && io::stdout().is_terminal();
    let mut buffer = String::new();
    let mut entry = 1;

    loop {
        if interactive {
            print!("{}", if buffer.is_empty() { "> " } else { "... " });
            io::stdout().flush()?;
        }
        let eof = input.read_line(&mut buffer)? == 0;
        if eof && interactive {
            println!();
        }
        if !buffer.trim().is_empty() {
            if !eof && js_parser::script_needs_more_input(&buffer) {
                continue;
            }
            // At EOF submit a pending fragment once to render its diagnostic.
            match engine.run_named(format!("<repl:{entry}>"), &buffer, ProgramKind::Script) {
                Ok(result) => print_value(&result.value),
                Err(error) => eprintln!("{error}"),
            }
            entry += 1;
        }
        if eof {
            return Ok(());
        }
        buffer.clear();
    }
}

// Avoid running user-defined conversions while displaying a completion value.
fn print_value(value: &Value) {
    match value.data() {
        ValueData::Undefined => println!("undefined"),
        ValueData::Null => println!("null"),
        ValueData::Boolean(b) => println!("{b}"),
        ValueData::Integer(i) => println!("{i}"),
        ValueData::Number(n) if n.is_infinite() => {
            println!("{}Infinity", if n.is_sign_negative() { "-" } else { "" })
        }
        ValueData::Number(n) => println!("{n}"),
        ValueData::String(s) => println!("{:?}", s.as_str()),
        ValueData::BigInt(n) => println!("{}n", n.borrow().0),
        _ => println!("{value:?}"),
    }
}
