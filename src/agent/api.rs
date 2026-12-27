//! API transports use the same conversation format as the scripted provider.
//! Keep assistant thinking blocks intact when sending the next request.
use super::*;
use crate::{config::Config, net};
use reqwest::blocking::Client;
use std::env;

pub(super) struct Api {
    client: Client,
    anthropic: bool,
    url: String,
    token: String,
    auth_token: bool,
    fallbacks: bool,
}
fn openai_messages(system: &str, messages: &[Json]) -> Vec<Json> {
    let mut out = vec![json!({"role":"system","content":system})];
    for m in messages {
        if m["content"].is_string() {
            out.push(m.clone());
            continue;
        }
        let mut texts = vec![];
        let mut calls = vec![];
        for b in array(&m["content"]) {
            match string(&b["type"]){
                "text"=>texts.push(string(&b["text"])),
                "tool_use"=>calls.push(json!({"type":"function","id":b["id"],"function":{"name":b["name"],"arguments":b["input"].to_string()}})),
                "tool_result"=>out.push(json!({"role":"tool","tool_call_id":b["tool_use_id"],"content":b["content"]})),
                _=>{}
            }
        }
        if m["role"] == "assistant" {
            let mut row =
                json!({"role":"assistant","content":(!texts.is_empty()).then(||texts.join(""))});
            if !calls.is_empty() {
                row["tool_calls"] = json!(calls);
            }
            if let Some(reason) = m.get("reasoning_content") {
                row["reasoning_content"] = reason.clone();
            }
            out.push(row);
        } else if !texts.is_empty() {
            out.push(json!({"role":"user","content":texts.join("\n")}));
        }
    }
    out
}
impl Api {
    pub(super) fn new(c: &Config, r: &Route) -> Result<Self> {
        let anthropic = r.provider == "anthropic" && !c["providers"][&r.provider].is_object();
        let (url, token, auth_token) = if anthropic {
            let url = env::var("ANTHROPIC_BASE_URL")
                .unwrap_or_else(|_| "https://api.anthropic.com".into());
            let auth = !routing::present("ANTHROPIC_API_KEY");
            let token = env::var(if auth {
                "ANTHROPIC_AUTH_TOKEN"
            } else {
                "ANTHROPIC_API_KEY"
            })
            .unwrap_or_default();
            ensure!(
                !token.is_empty() || routing::local(&url),
                "Missing API key for Anthropic"
            );
            (
                format!("{}/v1/messages", url.trim_end_matches('/')),
                token,
                auth,
            )
        } else {
            let spec = routing::endpoint(c, &r.provider);
            let base = spec["base_url"]
                .as_str()
                .with_context(|| format!("Unknown or incomplete provider {}", r.provider))?
                .trim_end_matches('/');
            let key = spec["api_key_env"].as_str().unwrap_or("OPENAI_API_KEY");
            let token = if routing::present(key) {
                env::var(key)?
            } else {
                String::new()
            };
            ensure!(
                !token.is_empty() || routing::local(base) || spec["allow_anonymous"] == true,
                "Missing API key {key}"
            );
            (format!("{base}/chat/completions"), token, true)
        };
        let client = net::client(&url, c["api_timeout_s"].as_u64().unwrap_or(600))?;
        Ok(Self {
            client,
            anthropic,
            url,
            token,
            auth_token,
            fallbacks: flag(&c["fallbacks"]),
        })
    }
    fn body(&self, r: &Route, system: &str, messages: &[Json], specs: &[Json], max: u64) -> Json {
        let mut body = json!({"model":r.model,"max_tokens":max});
        let mut tools = vec![];
        if self.anthropic {
            body["messages"] = json!(messages);
            body["system"] =
                json!([{"type":"text","text":system,"cache_control":{"type":"ephemeral"}}]);
            body["thinking"] = json!({"type":"adaptive"});
            body["output_config"] = json!({"effort":r.effort});
            if self.fallbacks {
                body["fallbacks"] = json!("default");
            }
            for t in specs {
                tools.push(json!({"name":t["name"],"description":t["description"],"input_schema":t["inputSchema"]}));
            }
            if let Some(last) = tools.last_mut() {
                last["cache_control"] = json!({"type":"ephemeral"});
            }
        } else {
            body["messages"] = json!(openai_messages(system, messages));
            for t in specs {
                tools.push(json!({"type":"function","function":{"name":t["name"],"description":t["description"],"parameters":t["inputSchema"]}}));
            }
        }
        if !tools.is_empty() {
            body["tools"] = json!(tools);
        }
        body
    }
    pub(super) fn chat(
        &self,
        r: &Route,
        system: &str,
        messages: &[Json],
        specs: &[Json],
        max: u64,
    ) -> Result<Response> {
        let mut req = self
            .client
            .post(&self.url)
            .json(&self.body(r, system, messages, specs, max));
        if self.anthropic {
            req = req.header("anthropic-version", "2023-06-01");
            if self.fallbacks {
                req = req.header("anthropic-beta", "server-side-fallback-2026-07-01");
            }
        }
        if !self.token.is_empty() {
            req = if self.auth_token {
                req.bearer_auth(&self.token)
            } else {
                req.header("x-api-key", &self.token)
            };
        }
        let data = net::send(req)?;
        if self.anthropic {
            ensure!(data["content"].is_array(), "Missing Anthropic content");
            return Ok(Response {
                blocks: array(&data["content"]).to_vec(),
                usage: Usage::anthropic(&data["usage"]),
                model: string(&data["model"]).into(),
                stop: data["stop_reason"].as_str().unwrap_or("end_turn").into(),
                reasoning: None,
            });
        }
        parse_openai(&data)
    }
}
fn parse_openai(data: &Json) -> Result<Response> {
    let choice = &data["choices"][0];
    let msg = &choice["message"];
    ensure!(msg.is_object(), "Missing Chat Completions message");
    let mut blocks = vec![];
    if let Some(s) = msg["content"].as_str().filter(|s| !s.is_empty()) {
        blocks.push(text(s));
    }
    for call in array(&msg["tool_calls"]) {
        let f = &call["function"];
        let args = match &f["arguments"] {
            Json::String(s) => {
                serde_json::from_str(s).unwrap_or_else(|_| json!({"_invalid_json":clip(s,100)}))
            }
            v if v.is_object() => v.clone(),
            _ => json!({"_invalid_json":"expected JSON arguments"}),
        };
        blocks.push(json!({"type":"tool_use","id":call["id"].as_str().map(str::to_owned).unwrap_or_else(uid),"name":f["name"],"input":args}));
    }
    let stop = match string(&choice["finish_reason"]) {
        "tool_calls" => "tool_use",
        "length" => "max_tokens",
        "content_filter" => "refusal",
        _ => "end_turn",
    };
    Ok(Response {
        blocks,
        usage: Usage::openai(&data["usage"]),
        stop: stop.into(),
        model: string(&data["model"]).into(),
        reasoning: msg.get("reasoning_content").cloned(),
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn round_trip_json_arguments_and_missing_counters() -> Result<()> {
        let input = json!({"choices":[{"finish_reason":"tool_calls","message":{"content":null,"reasoning_content":"state","tool_calls":[{"id":"t","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]}}]});
        let r = parse_openai(&input)?;
        assert_eq!(r.blocks[0]["input"]["path"], "x");
        assert_eq!(r.usage, None);
        let msgs = vec![
            json!({"role":"assistant","content":r.blocks,"reasoning_content":r.reasoning}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"data"},{"type":"text","text":"next"}]}),
        ];
        let list = openai_messages("system", &msgs);
        assert_eq!(list[1]["reasoning_content"], "state");
        assert_eq!(list[2]["tool_call_id"], "t");
        assert_eq!(list[3]["role"], "user");
        assert_eq!(
            list[1]["tool_calls"][0],
            input["choices"][0]["message"]["tool_calls"][0]
                .as_object()
                .map(|o| {
                    let mut v = json!(o);
                    v["type"] = json!("function");
                    v
                })
                .unwrap()
        );
        Ok(())
    }
    #[test]
    fn malformed_calls_are_never_executed() -> Result<()> {
        let response = parse_openai(
            &json!({"choices":[{"message":{"tool_calls":[{"function":{"name":"write_file","arguments":"{"}}]}}]}),
        )?;
        assert!(response.blocks[0]["input"]["_invalid_json"].is_string());
        Ok(())
    }
}
