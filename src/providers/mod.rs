//! Settings are validated before a single locked update. CLI login processes
//! retain account credentials. The dashboard receives only status and a link.
mod login;
use crate::{
    Json, Result,
    config::Config,
    embeddings, process,
    routing::{self, ORDER, ROLES, RUNTIMES},
    sandbox, timezone,
    util::*,
};
use anyhow::{Context, bail, ensure};
pub use login::Login;
use serde_json::json;
use std::time::Instant;

pub fn routing(c: &Config) -> Json {
    json!({"runtime":c["runtime"],"auto_resolves_to":routing::detect(c),"disabled_runtimes":array(&c["disabled_runtimes"]),
        "togglable":ORDER,"limited":routing::limits(c),"runtime_by_role":c["runtime_by_role"],"roles":ROLES,"runtimes":RUNTIMES,
        "models":{"claude_code":string(&c["claude_code"]["model"]),"codex":string(&c["codex"]["model"])},
        "efforts":{"claude_code":string(&c["claude_code"]["effort"]),"codex":string(&c["codex"]["reasoning_effort"])},
        "catalogs":{"claude_code":routing::catalog(c,"claude_code"),"codex":routing::catalog(c,"codex")}})
}
pub fn overview(c: &Config) -> Json {
    let mut keys = vec![];
    for (name, label) in [
        ("ANTHROPIC_API_KEY", "Anthropic API"),
        ("OPENAI_API_KEY", "OpenAI API"),
        ("OPENROUTER_API_KEY", "OpenRouter"),
        ("DEEPSEEK_API_KEY", "DeepSeek"),
        (
            string(&c["openai_compat"]["api_key_env"]),
            "OpenAI-совместимый API",
        ),
    ] {
        if !name.is_empty() && !keys.iter().any(|k: &Json| k["env"] == name) {
            keys.push(json!({"env":name,"label":label,"set":routing::present(name)}));
        }
    }
    let mut isolation = sandbox::status(c);
    isolation["unisolated"] = json!(!flag(&isolation["active"]));
    isolation["message"] = if flag(&isolation["active"]) {
        json!(format!("Включена ({})", string(&isolation["backend"])))
    } else if isolation["error"].is_string() {
        isolation["error"].clone()
    } else {
        json!("Изоляция команд отключена или недоступна")
    };
    let (codex, claude) = std::thread::scope(|s| {
        let first = s.spawn(|| routing::cli_status(c, "codex", false));
        let second = routing::cli_status(c, "claude_code", false);
        (first.join().unwrap_or_default(), second)
    });
    json!({"sandbox":isolation,"embeddings":embeddings::status(c),"codex":codex,"claude_code":claude,
        "keys":keys,"routing":routing(c),"timezone":timezone::info(c)})
}
pub fn route_patch(c: &Config, data: &Json) -> Result<Json> {
    let mut patch = json!({});
    if let Some(name) = data.get("runtime") {
        ensure!(RUNTIMES.contains(&string(name)), "Неизвестный исполнитель");
        patch["runtime"] = name.clone();
    }
    if let Some(value) = data.get("runtime_by_role") {
        let mut m = json!({});
        for (role, v) in value.as_object().context("Invalid routing table")? {
            ensure!(
                ROLES.contains(&role.as_str()) && RUNTIMES.contains(&string(v)),
                "Неизвестная роль или исполнитель"
            );
            m[role] = v.clone();
        }
        patch["runtime_by_role"] = m;
    }
    if let Some(v) = data.get("disabled_runtimes") {
        ensure!(
            v.is_array() && array(v).iter().all(|s| ORDER.contains(&string(s))),
            "Неизвестный исполнитель"
        );
        patch["disabled_runtimes"] = v.clone();
    }
    for rt in ["claude_code", "codex"] {
        if let Some(s) = data["models"][rt].as_str() {
            let s = s.trim();
            ensure!(
                s.len() <= 160 && !s.starts_with('-') && !s.chars().any(char::is_control),
                "Invalid model"
            );
            let id = if rt == "codex" && !s.is_empty() {
                routing::normalize(c, s)?
            } else {
                s.to_string()
            };
            patch[rt]["model"] = json!((!id.is_empty()).then_some(id));
        }
        if let Some(s) = data["efforts"][rt].as_str() {
            ensure!(
                matches!(
                    s,
                    "" | "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max"
                ) || (rt == "codex" && s == "ultra"),
                "Invalid reasoning effort"
            );
            let key = if rt == "codex" {
                "reasoning_effort"
            } else {
                "effort"
            };
            patch[rt][key] = json!((!s.is_empty()).then_some(s));
        }
    }
    Ok(patch)
}
pub fn embedding_patch(data: &Json) -> Result<Json> {
    let mut next = json!({});
    if let Some(s) = data.get("backend") {
        ensure!(
            matches!(string(s), "auto" | "local" | "http" | "off"),
            "Invalid embedding backend"
        );
        next["backend"] = s.clone();
    }
    if let Some(dim) = data.get("dim") {
        let n = display(dim).parse::<u64>()?;
        ensure!(
            matches!(n, 128 | 256 | 512 | 768),
            "Invalid embedding dimension"
        );
        next["dim"] = json!(n);
    }
    for key in ["url", "model", "api_key_env"] {
        if let Some(s) = data[key].as_str() {
            let s = s.trim();
            if key == "url" && !s.is_empty() {
                crate::net::client(s, 5)?;
            }
            if key == "api_key_env" {
                ensure!(
                    s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                    "Expected environment variable name"
                )
            }
            next[key] = json!(s);
        }
    }
    Ok(json!({"embeddings":next}))
}
pub fn test_search(c: &Config) -> Json {
    let start = Instant::now();
    embeddings::reset();
    let docs = [
        "When Claude hits its usage limit, the work moves to Codex.",
        "Рецепт борща со сметаной и чесноком.",
    ];
    let found = crate::retrieval::rank_text(c, "как переключить провайдера при лимите", &docs, 2);
    let state = embeddings::status(c);
    let (how, top) = found.first().map_or(("lexical", ""), |r| (r.2, docs[r.0]));
    json!({"how":how,"top":top,"seconds":crate::acceptance::round(start.elapsed().as_secs_f64(),2),"error":state["error"]})
}
pub fn logout(c: &Config, rt: &str) -> Result<Json> {
    let args = match rt {
        "codex" => &["logout"][..],
        "claude_code" => &["auth", "logout"][..],
        _ => bail!("Unsupported login type"),
    };
    let out = process::run(routing::cli(c, rt, &c.home)?.args(args), 30)?;
    routing::invalidate();
    Ok(
        json!({"ok":out.success(),"detail":if out.success(){"Выход выполнен"}else{"Не удалось выйти. Проверьте клиент."}}),
    )
}
pub fn login_command(c: &Config, rt: &str) -> Result<std::process::Command> {
    let args = match rt {
        "codex" => &["login", "--device-auth"][..],
        "claude_code" => &["auth", "login", "--claudeai"][..],
        _ => bail!("Unsupported login type"),
    };
    let mut cmd = routing::cli(c, rt, &c.home)?;
    cmd.args(args);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn persist_overrides_clear_one_role_and_preserve_effort() -> Result<()> {
        let t = tempfile::tempdir()?;
        let dir = t.path().to_owned();
        let c = Config::at(dir.clone(), None)?;
        let c=c.save(json!({"runtime_by_role":{"worker":"codex","reviewer":"native"},"codex":{"binary":"no-test-client","model":"example","reasoning_effort":"medium"},"custom":{"a":1}}))?;
        let session = c.override_with(json!({"secret_in_session":"do not write"}));
        let d = route_patch(
            &session,
            &json!({"runtime_by_role":{"reviewer":"native"},"models":{"codex":"new-model"}}),
        )?;
        let live = session.save(d)?;
        assert!(live["runtime_by_role"]["worker"].is_null());
        let saved = Config::at(dir, None)?;
        assert!(saved["secret_in_session"].is_null());
        assert_eq!(saved["custom"]["a"], 1);
        assert_eq!(saved["codex"]["model"], "new-model");
        assert_eq!(saved["codex"]["reasoning_effort"], "medium");
        assert_eq!(saved["runtime_by_role"], json!({"reviewer":"native"}));
        assert!(route_patch(&saved, &json!({"runtime":"wrong"})).is_err());
        Ok(())
    }
    #[test]
    fn codex_extended_effort_and_independent_defaults() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let c = Config::at(tmp.path().to_owned(), None)?;
        let patch = route_patch(&c, &json!({"efforts":{"codex":"ultra"}}))?;
        assert_eq!(patch["codex"]["reasoning_effort"], "ultra");
        assert!(patch.get("claude_code").is_none());
        for bad in [json!({"codex":"unbounded"}), json!({"claude_code":"ultra"})] {
            assert!(route_patch(&c, &json!({"efforts":bad})).is_err())
        }
        let remote = c.override_with(json!({"embeddings":{"model":"remote-1"}}));
        assert_eq!(embeddings::status(&remote)["http_model"], "remote-1");
        Ok(())
    }
    #[test]
    fn timezone_and_embedding_inputs() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let selected = cfg.save(timezone::patch(&json!("Asia/Sakhalin"))?)?;
        assert_eq!(timezone::info(&selected)["effective"], "Asia/Sakhalin");
        assert!(timezone::patch(&json!("../UTC")).is_err());
        assert_eq!(timezone::fmt(&selected, 1767225600., "%H:%M"), "11:00");
        assert!(selected.save(timezone::patch(&json!(""))?)?["ui"]["timezone"].is_null());
        assert!(embedding_patch(&json!({"dim":334})).is_err());
        assert!(embedding_patch(&json!({"url":"file:///not-an-api"})).is_err());
        assert_eq!(
            embedding_patch(&json!({"dim":"512"}))?["embeddings"]["dim"],
            512
        );
        Ok(())
    }
}
mod install;
pub use install::{Installer, install, uninstall};
