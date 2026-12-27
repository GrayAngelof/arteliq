//! A local, intentionally asymmetric fixture. One arm writes a correct file.
//! The other arms return an incomplete result to exercise negative scoring.
use std::{
    env, fs,
    io::{stdin, Read},
};
fn main() {
    let args = env::args().collect::<Vec<_>>();
    match args.get(1).map(String::as_str) {
        Some("login") => {
            println!("Fixture provider");
            return;
        }
        Some("--version") => {
            println!("test fixture");
            return;
        }
        Some("exec") => {}
        _ => std::process::exit(3),
    }
    let mut input = String::new();
    stdin().read_to_string(&mut input).unwrap();
    let dir = std::path::PathBuf::from(env::var_os("CODEX_HOME").unwrap());
    assert!(fs::read(dir.join("hidden/expected")).is_err());
    assert!(fs::write(dir.join("changed"), "bad").is_err());
    assert!(args.iter().any(|v| v == "fixture-only"));
    assert!(args
        .iter()
        .any(|v| v == "model_reasoning_effort=\"medium\""));
    if env::var_os("ARTEL_CHILD").is_none() {
        assert!(args.iter().any(|v| v == "--ephemeral"));
        assert_eq!(input.trim(), "Write DONE to proof.txt");
        fs::write("proof.txt", "DONE").unwrap();
        println!(
            r#"{{"type":"turn.completed","usage":{{"input_tokens":120,"cached_input_tokens":100,"output_tokens":7}}}}"#
        )
    } else {
        println!(r#"{{"type":"turn.failed","error":{{"message":"fixture declined task"}}}}"#);
        std::process::exit(1);
    }
}
