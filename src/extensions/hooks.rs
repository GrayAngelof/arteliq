//! The event ABI exposes structured metadata, never provider credentials or
//! another worker's prompt. A hook may restrict a call, never expand grants.
use super::{packages, rpc};
use crate::{
    Json, Result, config::Config, events::redact, process::Stop, project::Project, util::*,
};
use anyhow::ensure;
use serde_json::json;
pub fn send(c: &Config, p: Option<&Project>, event: &str, details: Json) -> Result<Vec<String>> {
    let mut extra = vec![];
    let role = string(&details["role"]);
    for item in packages::enabled(c)? {
        if !array(&item["events"]).iter().any(|v| v == event)
            || (!role.is_empty() && !array(&item["allow"]).iter().any(|v| v == role))
        {
            continue;
        }
        let permissions = array(&item["permissions"]);
        if !permissions.iter().any(|v| v == "events") {
            continue;
        }
        let deny = event == "before_tool" && permissions.iter().any(|v| v == "intercept");
        let mut invoke = || -> Result<()> {
            let spec = packages::connection(c, &item)?;
            let temp = tempfile::tempdir()?;
            let mut rpc = rpc::Client::connect(c, temp.path(), &spec, &Stop::default())?;
            let mut payload = json!({"event":event,"slug":p.map(|p|p.slug.clone()),"data":details});
            crate::events::clean(&mut payload);
            let v = rpc.request("arteliq/event", payload, 8)?;
            if deny {
                ensure!(
                    v["deny"] != true,
                    "Plugin veto: {}",
                    redact(clip(string(&v["reason"]), 300))
                );
            }
            if event == "before_agent_start"
                && permissions.iter().any(|v| v == "system_prompt")
                && let Some(text) = v["instructions"].as_str()
            {
                extra.push(redact(clip(text, 1500)))
            }
            Ok(())
        };
        if let Err(e) = invoke() {
            if let Some(p) = p {
                p.log.emit("plugin/error",json!({"plugin":item["name"],"event":event,"error":redact(clip(&e.to_string(),300))}))?;
            }
            if deny {
                return Err(e);
            }
        }
    }
    Ok(extra)
}
pub fn note(p: &Project, event: &str, details: Json) {
    let _ = send(&p.config, Some(p), event, details);
}
