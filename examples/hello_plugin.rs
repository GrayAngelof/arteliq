//! Minimal Rust stdio plugin. See examples/native-plugin/README.md.
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
fn main() -> io::Result<()> {
    for line in io::stdin().lock().lines() {
        let Ok(msg) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if msg.get("id").is_none() {
            continue;
        }
        let result = match msg["method"].as_str().unwrap_or_default() {
            "initialize" => {
                json!({"protocolVersion":"2025-06-18","serverInfo":{"name":"hello","version":"1.0.0"},"capabilities":{"tools":{}}})
            }
            "tools/list" => {
                json!({"tools":[{"name":"greet","description":"Greet a colleague by name.","annotations":{"readOnlyHint":true},"inputSchema":{"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}}]})
            }
            "tools/call" if msg["params"]["name"] == "greet" => {
                let name = msg["params"]["arguments"]["name"]
                    .as_str()
                    .unwrap_or("гость");
                json!({"content":[{"type":"text","text":format!("Здравствуйте, {name}!")} ]})
            }
            "arteliq/event" => json!({}),
            _ => json!({"isError":true,"content":[{"type":"text","text":"Unknown tool"}]}),
        };
        let mut stdout = io::stdout().lock();
        writeln!(
            stdout,
            "{}",
            json!({"jsonrpc":"2.0","id":msg["id"],"result":result})
        )?;
        stdout.flush()?;
    }
    Ok(())
}
