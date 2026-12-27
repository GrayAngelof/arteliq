//! Compile the browser with the same Rust toolchain. Generated browser ABI
//! bindings stay in Cargo's output directory. Nothing is fetched at runtime.
use std::{env, path::PathBuf, process::Command};
fn main() {
    for path in [
        "browser/Cargo.toml",
        "browser/Cargo.lock",
        "browser/src",
        "ui",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let target = out.join("browser-target");
    let status = Command::new(env::var_os("CARGO").unwrap())
        .current_dir(root.join("browser"))
        .args([
            "build",
            "--release",
            "--lib",
            "--locked",
            "--target",
            "wasm32-unknown-unknown",
            "--target-dir",
        ])
        .arg(&target)
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .status()
        .expect("start Rust browser build");
    assert!(
        status.success(),
        "Rust browser build failed. Install the target with `rustup target add wasm32-unknown-unknown`."
    );
    let mut bind = wasm_bindgen_cli_support::Bindgen::new();
    bind.input_path(target.join("wasm32-unknown-unknown/release/arteliq_browser.wasm"))
        .out_name("dashboard")
        .web(true)
        .expect("web bindings")
        .typescript(false)
        .omit_default_module_path(false)
        .remove_name_section(true)
        .remove_producers_section(true);
    bind.generate(&out).expect("generate browser ABI");
}
