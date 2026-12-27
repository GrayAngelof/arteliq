//! Standalone provider double compiled from std only. It never contacts a model.
use std::{
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Command, Stdio},
};
fn main() {
    let args = env::args().collect::<Vec<_>>();
    let sub = args.iter().skip(1).map(String::as_str).collect::<Vec<_>>();
    match sub.as_slice() {
        [url, profile, ..] if url.starts_with("--app=") && profile.starts_with("--user-data-dir=") => {
            // A mock browser records only parameters from this test's private profile.
            let root=PathBuf::from(env::var_os("ARTEL_HOME").unwrap());
            let path=root.join("app-profile");
            assert!(path.is_dir());
            fs::write(root.join("launch-args.tmp"),sub.join("\n")).unwrap();
            fs::rename(root.join("launch-args.tmp"),root.join("launch-args")).unwrap();
            return;
        }
        ["--version"] => {
            println!("fixture 1.0");
            return;
        }
        ["--help"] => {
            println!("--model sonnet");
            return;
        }
        ["login", "status"] => {
            println!("Logged in using ChatGPT");
            return;
        }
        ["auth", "status"] => {
            println!(
                r#"{{"loggedIn":true,"authMethod":"claude.ai","contact":"private@example.invalid"}}"#
            );
            return;
        }
        ["login", "--device-auth"] => {
            println!("https://example.invalid/device\nDEMO-1234\nexpires in 15 minutes");
            std::io::stdout().flush().unwrap();
            std::thread::sleep(std::time::Duration::from_secs(18));
            return;
        }
        ["auth", "login", "--claudeai"] => {
            println!("https://example.invalid/oauth/authorize?test=1\nunused-diagnostic");
            std::io::stdout().flush().unwrap();
            let mut line = String::new();
            std::io::stdin().read_line(&mut line).unwrap();
            if line.trim() != "synthetic" {
                eprintln!("unused-diagnostic");
                std::process::exit(3)
            }
            return;
        }
        ["logout"] | ["auth", "logout"] => {
            println!("fixture complete");
            return;
        }
        _ => {}
    }
    if let Some(home) = env::var_os("CODEX_HOME").map(PathBuf::from).filter(|d| d.join("probe-response").is_file()) {
        let marker = fs::read_to_string(home.join("probe-response")).unwrap();
        if sub.first()==Some(&"sandbox") {
            fs::write(home.join("probe-args"),sub.join("\n")).unwrap();
            println!("{marker}");
            if marker=="fail" {std::process::exit(2);}
        } else {
            let mut text=String::new();
            std::io::stdin().read_to_string(&mut text).unwrap();
            fs::write(home.join("prompt"),text).unwrap();
            println!("{}",r#"{"type":"turn.failed","error":{"message":"fixture halted after prompt"}} "#);
        }
        return;
    }
    let value = |key: &str| args[1 + args.iter().position(|s| s == key).unwrap()].as_str();
    let scenario = value("--fixture");
    if scenario == "masked" {
        let dir = PathBuf::from(value("--hidden"));
        assert!(fs::read(dir.join("hidden.rs")).is_err());
        assert!(fs::write(dir.join("attempt"), "unexpected").is_err());
    }
    let codex = args[1] == "exec";
    let resumed = args.iter().any(|s| s == "resume");
    let mut prompt = String::new();
    std::io::stdin().read_to_string(&mut prompt).unwrap();
    let path = if codex {
        assert_eq!(value("-m"), "gpt-6.3-astra");
        assert!(args
            .iter()
            .any(|s| s == "model_reasoning_effort=\"medium\""));
        assert!(args.iter().any(|s| s == "--json"));
        assert!(!args.iter().any(|s| s == "--add-dir"));
        args.iter().find(|s| s.contains("__mcp")).unwrap().clone()
    } else {
        assert_eq!(value("--model"), "sonnet");
        assert!(value("--settings").contains("__policy"));
        fs::read_to_string(value("--mcp-config")).unwrap()
    };
    assert!(prompt.contains("review_verdict") && prompt.contains("Arteliq"));
    assert!(!args.iter().any(|s| s.contains(">user-secret<")));
    let conn = path
        .split("\"__mcp\"")
        .nth(1)
        .unwrap()
        .split('"')
        .nth(1)
        .unwrap()
        .replace("\\\\", "\\");
    let thread = "12345678-1234-1234-1234-123456789abc";
    if codex {
        println!("{{\"type\":\"thread.started\",\"thread_id\":\"{thread}\"}}");
        if scenario == "checkpoint" {
            let d = PathBuf::from(env::var_os("CODEX_HOME").unwrap()).join("sessions/2026/12/01");
            fs::create_dir_all(&d).unwrap();
            let cwd = env::current_dir().unwrap();
            let head = format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{thread}\",\"cwd\":{:?}}}}}",
                cwd.to_str().unwrap()
            );
            let counters = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":130,"cached_input_tokens":40,"output_tokens":12}}}}"#;
            fs::write(
                d.join(format!("rollout-test-{thread}.jsonl")),
                format!("{head}\n{counters}\n"),
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_secs(15));
            return;
        }
        if scenario == "continuation" && !resumed {
            println!(
                "{}",
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"I am checking."}}"#
            );
            println!(
                "{}",
                r#"{"type":"turn.completed","usage":{"input_tokens":120,"cached_input_tokens":60,"output_tokens":10}}"#
            );
            return;
        }
        if scenario == "loop" {
            for n in 0..7 {
                println!("{{\"type\":\"item.completed\",\"item\":{{\"id\":\"{n}\",\"type\":\"command_execution\",\"command\":\"ls\",\"exit_code\":0,\"aggregated_output\":\"file.txt\"}}}}");
            }
            return;
        }
        if scenario == "limit" {
            println!(
                "{}",
                r#"{"type":"turn.failed","error":{"message":"Usage limit exceeded"}}"#
            );
            return;
        }
    } else {
        println!(
            "{}",
            r#"{"type":"system","subtype":"init","session_id":"session1","model":"sonnet"}"#
        );
    }
    let mut proxy = Command::new(value("--bridge-exe"))
        .args(["__mcp", &conn])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = proxy.stdin.take().unwrap();
    let mut output = BufReader::new(proxy.stdout.take().unwrap());
    let mut rpc = |request: &str| {
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
        let mut s = String::new();
        assert_ne!(0, output.read_line(&mut s).unwrap());
        s
    };
    assert!(
        rpc(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).contains("serverInfo")
    );
    let tools = rpc(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#);
    assert!(tools.contains("review_verdict") && !tools.contains("task_submit"));
    let reply = rpc(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"review_verdict","arguments":{"passed":true,"feedback":"ok"}}}"#,
    );
    assert!(reply.contains("review_verdict accepted"), "{reply}");
    drop(input);
    assert!(proxy.wait().unwrap().success());
    if codex {
        println!(
            "{}",
            r#"{"type":"item.completed","item":{"type":"mcp_tool_call","server":"artel","tool":"review_verdict","id":"t1"}}"#
        );
        if scenario != "missing" {
            for _ in 0..2 {
                println!(
                    "{}",
                    r#"{"type":"turn.completed","usage":{"input_tokens":168,"cached_input_tokens":94,"output_tokens":22}}"#
                );
            }
        }
    } else {
        println!(
            "{}",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c","name":"mcp__artel__review_verdict","input":{}}]}}"#
        );
        if scenario == "partial" {
            for (id, output) in [("a", 6), ("a", 11), ("a", 6), ("b", 4)] {
                println!(r#"{{"type":"assistant","message":{{"id":"{id}","content":[],"usage":{{"input_tokens":30,"cache_creation_input_tokens":2,"cache_read_input_tokens":40,"output_tokens":{output}}}}}}}"#);
            }
            return;
        }
        println!(
            "{}",
            r#"{"type":"result","is_error":false,"session_id":"session1","usage":{"input_tokens":32,"cache_creation_input_tokens":3,"cache_read_input_tokens":100,"output_tokens":12},"total_cost_usd":0.03}"#
        );
    }
}
