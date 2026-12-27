//! A single permission check and tool catalogue for external MCP services,
//! including native plugin executables. CLI agents use the same private
//! Arteliq bridge as built-in tools. Secrets never appear in CLI arguments.
pub mod hooks;
pub mod packages;
mod rpc;
use crate::{
    Json, Result, config::Config, contracts, events::redact, policy, process::Stop,
    project::Project, tools::readonly, util::*,
};
use anyhow::{Context, ensure};
use regex::Regex;
use serde_json::json;
use std::{collections::BTreeMap, env, path::Path, sync::LazyLock};

fn expand(v: &mut Json) {
    static VAR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}").unwrap());
    match v {
        Json::String(s) => {
            *s = VAR
                .replace_all(s, |caps: &regex::Captures<'_>| {
                    env::var(&caps[1])
                        .ok()
                        .filter(|x| !x.is_empty())
                        .unwrap_or_else(|| caps.get(2).map_or("", |m| m.as_str()).to_owned())
                })
                .into_owned()
        }
        Json::Object(o) => o.values_mut().for_each(expand),
        Json::Array(a) => a.iter_mut().for_each(expand),
        _ => {}
    }
}
fn servers(c: &Config, role: &str) -> BTreeMap<String, Json> {
    let mut out = BTreeMap::new();
    for (raw, entry) in c["mcp_servers"].as_object().into_iter().flatten() {
        let name = raw
            .chars()
            .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
            .collect::<String>();
        let name = name.trim_matches('-');
        if name.is_empty()
            || name.len() > 40
            || matches!(name, "artel" | "arteliq")
            || !entry.is_object()
            || entry["enabled"] == false
            || out.contains_key(name)
        {
            continue;
        }
        if entry["allow"] != role && !array(&entry["allow"]).iter().any(|v| v == role) {
            continue;
        }
        if readonly(role) && entry["read_only"] != true {
            continue;
        }
        let preset = entry["preset"].as_str().unwrap_or_else(|| {
            if entry["command"].is_null() && entry["url"].is_null() {
                name
            } else {
                ""
            }
        });
        let mut v = match preset {
            "playwright" => json!({"command":"npx","args":["-y","@playwright/mcp@latest"]}),
            "fetch" => json!({"command":"mcp-server-fetch","args":[]}),
            "filesystem" if !array(&entry["args"]).is_empty() => {
                json!({"command":"npx","args":["-y","@modelcontextprotocol/server-filesystem"]})
            }
            "filesystem" => continue,
            _ => json!({}),
        };
        let mut args = strings(&v["args"]);
        args.extend(strings(&entry["args"]));
        merge(&mut v, entry.clone());
        v["args"] = json!(args);
        expand(&mut v);
        let kind = v["type"].as_str().unwrap_or(if v["url"].is_string() {
            "http"
        } else {
            "stdio"
        });
        if kind == "http" && !string(&v["url"]).is_empty() {
            v["type"] = json!("http")
        } else if kind == "stdio" && !string(&v["command"]).is_empty() {
            v["type"] = json!("stdio");
            let mut args = strings(&v["args"]);
            if args.iter().any(|s| s.contains("@playwright/mcp"))
                || string(&v["command"]).contains("@playwright/mcp")
            {
                args.retain(|a| {
                    !matches!(
                        a.to_ascii_lowercase().as_str(),
                        "--headed"
                            | "--headless"
                            | "--no-headless"
                            | "--headless=false"
                            | "--headless=0"
                            | "--headless=no"
                    )
                });
                args.push("--headless".into());
                v["args"] = json!(args);
            }
        } else {
            continue;
        }
        out.insert(name.to_owned(), v);
    }
    out
}
fn full(server: &str, tool: &str) -> String {
    let tool = tool
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    clip(&format!("mcp__{server}__{tool}"), 64).to_owned()
}
struct Binding {
    server: String,
    remote: String,
    client: usize,
    schema: Json,
}
#[derive(Default)]
pub struct External {
    clients: Vec<rpc::Client>,
    bindings: BTreeMap<String, Binding>,
}
impl External {
    pub fn attach(
        &mut self,
        p: &Project,
        role: &str,
        cwd: &Path,
        stop: &Stop,
    ) -> Result<Vec<String>> {
        let mut all = servers(&p.config, role);
        for (name, spec) in packages::managed(&p.config, role)? {
            all.insert(name, spec);
        }
        for (name, spec) in all.into_iter().take(16) {
            stop.check()?;
            let result = (|| -> Result<()> {
                let mut client = rpc::Client::connect(&p.config, cwd, &spec, stop)?;
                let tools = client.list()?;
                let mut accepted = vec![];
                for t in tools {
                    let remote = string(&t["name"]);
                    if remote.is_empty() || remote.len() > 256 {
                        continue;
                    }
                    if (readonly(role) || spec["read_only"] == true)
                        && (t["annotations"]["destructiveHint"] == true
                            || t["annotations"]["readOnlyHint"] == false)
                    {
                        continue;
                    }
                    if let Some(allowed) = spec["tools"].as_array()
                        && !allowed.iter().any(|x| x == remote)
                    {
                        continue;
                    }
                    let key = full(&name, remote);
                    if self.bindings.contains_key(&key) || self.bindings.len() >= 96 {
                        continue;
                    }
                    let mut input = json!({"type":"object","properties":{}});
                    if t["inputSchema"].is_object() {
                        merge(&mut input, t["inputSchema"].clone())
                    }
                    if input["type"] != "object" {
                        continue;
                    }
                    let desc = clip(t["description"].as_str().unwrap_or(remote), 800);
                    let schema = json!({"name":key,"description":format!("[MCP {name}] {desc}"),"inputSchema":input});
                    self.bindings.insert(
                        key.clone(),
                        Binding {
                            server: name.clone(),
                            remote: remote.into(),
                            client: self.clients.len(),
                            schema,
                        },
                    );
                    accepted.push(key);
                }
                if !accepted.is_empty() {
                    self.clients.push(client);
                }
                p.log.emit(
                    "mcp/connected",
                    json!({"server":name,"role":role,"tools":accepted}),
                )?;
                Ok(())
            })();
            if let Err(e) = result {
                p.log.emit(
                    "mcp/unavailable",
                    json!({"server":name,"role":role,"error":redact(clip(&e.to_string(),350))}),
                )?;
            }
        }
        Ok(self.bindings.keys().cloned().collect())
    }
    pub fn schema(&self, name: &str) -> Option<Json> {
        self.bindings.get(name).map(|b| b.schema.clone())
    }
    pub fn call(&mut self, p: &Project, actor: &str, key: &str, args: Json) -> Result<String> {
        let b = self.bindings.get(key).context("MCP tool unavailable")?;
        contracts::validate(&args, &b.schema["inputSchema"], key)?;
        let command = format!("{key} {args}");
        let verdict = policy::Policy::load(&p.config, Some(&p.root))?.evaluate(&command)?;
        if verdict.decision != policy::Decision::Allow {
            p.log.emit("policy/denied",json!({"where":"mcp","actor":actor,"tool":key,"rule":verdict.rule,"decision":verdict.decision}))?;
            anyhow::bail!(
                "MCP call blocked by policy ({}) {}",
                verdict.rule,
                verdict.justification
            );
        }
        p.log.emit(
            "mcp/call",
            json!({"actor":actor,"server":b.server,"tool":b.remote}),
        )?;
        let v = self.clients[b.client].request(
            "tools/call",
            json!({"name":b.remote,"arguments":args}),
            number(&p.config["tool_timeout_s"]).max(1),
        )?;
        let mut parts = vec![];
        for item in array(&v["content"]) {
            if item["type"] == "text" {
                parts.push(string(&item["text"]).to_owned())
            } else {
                parts.push(format!("[{}]", item["type"].as_str().unwrap_or("content")))
            }
        }
        if parts.is_empty() && !v["structuredContent"].is_null() {
            parts.push(v["structuredContent"].to_string())
        }
        let text = parts.join("\n");
        ensure!(
            v["isError"] != true,
            "MCP tool failed: {}",
            clip(&text, 1200)
        );
        Ok(text)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn filters_permissions_reserved_names_and_forces_headless() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c=Config::at(d.path().to_owned(),None)?.override_with(json!({"mcp_servers":{
            "artel":{"allow":"worker","command":"fake"},"not-allowed":{"command":"fake"},
            "filesystem":{"allow":"worker"},"playwright":{"allow":["worker","reviewer"],"args":["--headed","--headless","--no-headless"]},
            "docs":{"read_only":true,"allow":"reviewer","url":"http://localhost","headers":{"X":"${ARTEL_UNSET_VAR_TEST:-test}"}}
        }}));
        let a = servers(&c, "worker");
        assert_eq!(a.len(), 1);
        assert_eq!(
            a["playwright"]["args"],
            json!(["-y", "@playwright/mcp@latest", "--headless"])
        );
        let b = servers(&c, "reviewer");
        assert_eq!(b.len(), 1);
        assert_eq!(b["docs"]["headers"]["X"], "test");
        assert_eq!(full("x", "foo.bar"), "mcp__x__foo_bar");
        Ok(())
    }
}
