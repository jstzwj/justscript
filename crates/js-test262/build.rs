fn main() {
    // Resolve just the object ABI from the host executable. No Rust
    // internals or other native functions need to be exported.
    if cfg!(feature = "aot") && std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!(
            "cargo:rustc-link-arg-bin=js-test262=-Wl,--export-dynamic-symbol=justscript_runtime_v10"
        );
    }
}
