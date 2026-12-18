pub mod ai_agents;
pub mod ai_data;
pub mod arduino;
pub mod ast;
pub mod async_rt;
pub mod bundle;
pub mod bytecode;
pub mod dap;
#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
pub mod diagnostics;
pub mod ffi;
pub mod fmt;
pub mod interop;
pub mod json;
pub mod lexer;
pub mod lsp;
pub mod mcp;
pub mod modules;
pub mod native;
pub mod parser;
pub mod pico;
pub mod pkg;
pub mod raspberry;
pub mod robotics;
pub mod runtime;
pub mod stdlib_ext;
pub mod sys_games;
pub mod tester;
pub mod ui;
pub mod update;
pub mod vm;
pub mod wasm;
pub mod web_framework;
pub mod web_modern;

pub use runtime::{Interpreter, Limits, Value};

pub fn run_file(path: impl AsRef<std::path::Path>) -> Result<Vec<String>, String> {
    Interpreter::default().run_file(path)
}

pub fn check_file(path: impl AsRef<std::path::Path>) -> Result<(), String> {
    modules::load_file(path.as_ref()).map(|_| ())
}

pub fn run(source: &str) -> Result<Vec<String>, String> {
    Interpreter::default().run_source(source)
}
