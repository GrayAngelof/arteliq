//! Select a runtime and its model together. Provider limits are shared across
//! processes, whereas token and tier budgets belong to a single project.
use crate::{
    Json, Result,
    budget::Usage,
    config::Config,
    events::redact,
    process,
    project::{Persona, Project},
    util::*,
};
use anyhow::{Context, ensure};
use chrono::{Days, Utc};
use regex::Regex;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    process::Command,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const ROLES: &[&str] = &[
    "manager",
    "planner",
    "worker",
    "tester",
    "reviewer",
    "auditor",
    "librarian",
    "refiner",
    "evolver",
    "absorber",
    "doctor",
    "intake",
    "concierge",
    "curator",
];
pub const RUNTIMES: &[&str] = &["auto", "native", "claude_code", "codex"];
pub const ORDER: &[&str] = &["claude_code", "codex", "native"];
pub const TIERS: &[&str] = &["cheap", "medium", "expensive"];
pub const NO_EXECUTOR: &str =
    "Нет подключённых исполнителей. Войдите в Codex или Claude Code либо задайте ключ API.";
pub fn limits(c: &Config) -> Json {
    let mut data = read_json(&c.home.join("limits.json")).unwrap_or_default();
    let Some(map) = data.as_object_mut() else {
        return json!({});
    };
    let ts = now();
    map.retain(|_, v| v.as_f64().is_some_and(|t| t > ts));
    data
}
pub fn mark(c: &Config, name: &str, until: f64) -> Result<f64> {
    ensure!(until.is_finite(), "Invalid reset time");
    let _lock = lock(&c.home.join(".limits.lock"))?;
    let mut l = limits(c);
    let t = until.max(l[name].as_f64().unwrap_or(0.));
    l[name] = json!(t);
    write_json(&c.home.join("limits.json"), &l)?;
    Ok(t)
}
pub fn clear(c: &Config, name: Option<&str>) -> Result<()> {
    let _lock = lock(&c.home.join(".limits.lock"))?;
    let mut l = limits(c);
    if let Some(k) = name {
        l.as_object_mut().unwrap().remove(k);
    } else {
        l = json!({})
    }
    write_json(&c.home.join("limits.json"), &l)
}
pub fn classify(text: &str) -> &'static str {
    static CLASS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
        [
        ("limit",r"session limit|usage limit|rate limit|hit your [a-z ]*limit|overloaded_error|credit balance|insufficient balance|quota exceeded|resource_exhausted|exhausted your capacity|too many requests|\b(429|529)\b"),
        ("network",r"connection (refused|reset|error)|connect ?(error|timeout)|read ?timeout|timed out|proxy ?error|cannot connect to proxy|api ?connection ?error|name or service not known|temporary failure in name resolution|getaddrinfo failed|network is unreachable|no route to host|remote ?protocol ?error|server disconnected|error sending request for url"),
        ("setup",r"не установлен|нет подключённых исполнителей|not installed|command not found|no such file or directory|not logged in|invalid api key|authentication_error|authentication failed|unauthorized|\b401\b|api key .*not set|missing api key|no api key|missing_credential|invalid_credential|sandbox cannot start commands|bwrap: .*operation not permitted")
    ].into_iter().map(|(k,r)|(k,Regex::new(&format!("(?i){r}")).unwrap())).collect()
    });
    CLASS
        .iter()
        .find(|(_, r)| r.is_match(text))
        .map_or("work", |(k, _)| k)
}
pub fn retry_at(text: &str) -> Option<f64> {
    static WHEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:resets|try again at)\s*(?:at\s*)?(\d{1,2})(?::(\d{2}))?\s*(am|pm)?\b")
            .unwrap()
    });
    let m = WHEN.captures(text)?;
    let mut h = m[1].parse::<u32>().ok()?;
    let minute = m.get(2).map_or("0", |s| s.as_str()).parse::<u32>().ok()?;
    if let Some(ampm) = m.get(3) {
        if !(1..=12).contains(&h) {
            return None;
        }
        h = h % 12
            + if ampm.as_str().eq_ignore_ascii_case("pm") {
                12
            } else {
                0
            }
    }
    let n = Utc::now();
    let mut t = n.date_naive().and_hms_opt(h, minute, 0)?.and_utc();
    if t <= n {
        t = t.checked_add_days(Days::new(1))?;
    }
    Some(t.timestamp() as f64)
}
pub fn note_limit(p: &Project, runtime: &str, err: &str) -> Result<()> {
    if classify(err) == "limit" {
        let until = mark(
            &p.config,
            runtime,
            retry_at(err).unwrap_or_else(|| now() + 900.),
        )?;
        p.log.emit(
            "provider/limited",
            json!({"runtime":runtime,"until":until,"reason":clip(err,300)}),
        )?;
    }
    Ok(())
}
pub fn local(base: &str) -> bool {
    url::Url::parse(base)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .is_some_and(|h| {
            matches!(h.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "0.0.0.0")
                || h.ends_with(".localhost")
        })
}
pub fn present(key: &str) -> bool {
    !key.is_empty() && !key.contains(['\0', '=']) && env::var_os(key).is_some_and(|x| !x.is_empty())
}
pub fn endpoint<'a>(c: &'a Config, provider: &str) -> &'a Json {
    if c["providers"][provider].is_object() {
        &c["providers"][provider]
    } else {
        &c[provider]
    }
}
pub fn native_ready(c: &Config, provider: &str) -> bool {
    if provider == "scripted" {
        return true;
    }
    if provider == "anthropic" && !c["providers"][provider].is_object() {
        return present("ANTHROPIC_API_KEY") || present("ANTHROPIC_AUTH_TOKEN");
    }
    let spec = endpoint(c, provider);
    spec.is_object()
        && (present(spec["api_key_env"].as_str().unwrap_or("OPENAI_API_KEY"))
            || local(string(&spec["base_url"])))
}
pub fn resolve(c: &Config, name: &str) -> Option<PathBuf> {
    if component(name)
        && let Some(b) = which(c.home.join("tools/bin").join(name).to_str()?)
    {
        return Some(b);
    }
    which(name).or_else(|| {
        if component(name) {
            crate::provision::conda_dirs(c)
                .iter()
                .find_map(|d| which(d.join(name).to_str()?))
        } else {
            None
        }
    })
}
pub fn binary(c: &Config, rt: &str) -> Option<PathBuf> {
    resolve(
        c,
        c[rt]["binary"]
            .as_str()
            .unwrap_or(if rt == "codex" { "codex" } else { "claude" }),
    )
}
pub fn cli(c: &Config, rt: &str, cwd: &Path) -> Result<Command> {
    let bin = binary(c, rt).with_context(|| format!("{rt} not installed"))?;
    let mut cmd = process::command(c, rt, bin, cwd);
    if rt == "codex"
        && let Some(home) = c["codex"]["home"].as_str().filter(|p| !p.is_empty())
    {
        let path = if let Some(rest) = home.strip_prefix("~/") {
            home_dir()?.join(rest)
        } else {
            PathBuf::from(home)
        };
        cmd.env("CODEX_HOME", path);
    }
    Ok(cmd)
}
fn probe(c: &Config, rt: &str, args: &[&str]) -> Result<String> {
    let out = process::run(cli(c, rt, &c.home)?.args(args), 20)?;
    ensure!(out.success(), "{}", clip(&redact(&out.text()), 160));
    Ok(if out.stdout.trim().is_empty() {
        out.stderr
    } else {
        out.stdout
    })
}
fn status(c: &Config, rt: &str) -> Json {
    let Some(bin) = binary(c, rt) else {
        return json!({"installed":false,"logged_in":false,"detail":"не установлен"});
    };
    let codex = rt == "codex";
    let login = probe(
        c,
        rt,
        if codex {
            &["login", "status"]
        } else {
            &["auth", "status"]
        },
    );
    let text = login.as_deref().unwrap_or("");
    let status: Json =
        serde_json::from_str(text.trim_start_matches(|x| x != '{')).unwrap_or_default();
    let ok = if codex {
        login.is_ok() && !text.to_ascii_lowercase().contains("not logged in")
    } else {
        flag(&status["loggedIn"])
    };
    let method = if codex {
        let line = text.to_ascii_lowercase();
        if line.contains("chatgpt") {
            "ChatGPT"
        } else if line.contains("api key") {
            "API key"
        } else {
            ""
        }
    } else {
        match string(&status["authMethod"]) {
            "oauth_token" | "claude.ai" => "подписка Claude",
            "api_key" => "API key",
            _ => "",
        }
    };
    let ver = probe(c, rt, &["--version"]).unwrap_or_default();
    json!({"installed":true,"by_artel":bin.starts_with(c.home.join("tools/bin")),
        "version":clip(&redact(ver.lines().last().unwrap_or("")),120),"logged_in":ok,"method":method,
        "detail":if ok {"Вход выполнен"}else{"Для работы войдите в аккаунт"},
        "model":c[rt]["model"].as_str().unwrap_or("по умолчанию аккаунта"),
        "sandbox":if codex{c[rt]["sandbox"].as_str().unwrap_or("workspace-write")}else{""}})
}
type Cache = Mutex<HashMap<String, (Instant, Json)>>;
static CACHE: LazyLock<Cache> = LazyLock::new(Default::default);
pub fn invalidate() {
    if let Ok(mut m) = CACHE.lock() {
        m.clear()
    }
}
fn cached(c: &Config, rt: &str, kind: &str, ttl: u64, probe: impl FnOnce() -> Json) -> Json {
    let k = format!(
        "{}:{rt}:{kind}:{}:{:?}",
        c.home.display(),
        sha(c[rt].to_string()),
        binary(c, rt)
    );
    if let Ok(m) = CACHE.lock()
        && let Some((t, v)) = m.get(&k)
        && t.elapsed() < Duration::from_secs(ttl)
    {
        return v.clone();
    }
    let result = probe();
    if let Ok(mut m) = CACHE.lock() {
        m.insert(k, (Instant::now(), result.clone()));
    }
    result
}
pub fn cli_status(c: &Config, rt: &str, refresh: bool) -> Json {
    cached(c, rt, "login", if refresh { 0 } else { 120 }, || {
        status(c, rt)
    })
}
pub fn catalog(c: &Config, rt: &str) -> Json {
    if rt == "claude_code" {
        return cached(c, rt, "models", 600, || {
            let help = probe(c, rt, &["--help"]).unwrap_or_default();
            let model = help
                .split_once("--model <model>")
                .map(|v| v.1)
                .unwrap_or("")
                .lines()
                .take_while(|s| !s.trim_start().starts_with('-'))
                .take(6)
                .collect::<Vec<_>>()
                .join(" ");
            let re = Regex::new("'([a-z][a-z0-9.-]*)'").unwrap();
            let mut names = vec![];
            for id in re
                .captures_iter(&model)
                .map(|c| c[1].to_string())
                .chain(["sonnet", "opus", "haiku"].map(str::to_string))
            {
                if !names.contains(&id) {
                    names.push(id);
                }
            }
            json!(names.into_iter().map(|id|json!({"name":format!("{}{}",&id[..1].to_ascii_uppercase(),&id[1..]),"id":id})).collect::<Vec<_>>())
        });
    }
    if rt != "codex" {
        return json!([]);
    }
    cached(c, rt, "models", 600, || {
        let data: Json = probe(c, rt, &["debug", "models"])
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut models = Vec::new();
        for m in array(&data["models"]) {
            let Some(id) = m["slug"].as_str().filter(|x| !x.is_empty()) else {
                continue;
            };
            if m["visibility"].as_str().unwrap_or("list") != "list" {
                continue;
            }
            models.push(json!({"id":id,"name":m["display_name"].as_str().unwrap_or(id),"description":string(&m["description"]),
                "default_effort":m["default_reasoning_level"],"efforts":array(&m["supported_reasoning_levels"]).iter().filter_map(|s|s["effort"].as_str()).collect::<Vec<_>>() }));
        }
        json!(models)
    })
}
pub fn normalize(c: &Config, name: &str) -> Result<String> {
    let id = name.trim();
    let catalog = catalog(c, "codex");
    if id.is_empty() || array(&catalog).is_empty() {
        return Ok(id.to_owned());
    }
    let m = array(&catalog)
        .iter()
        .find(|m| {
            ["id", "name"]
                .iter()
                .any(|k| string(&m[k]).eq_ignore_ascii_case(id))
        })
        .context("Модель недоступна в каталоге Codex")?;
    Ok(string(&m["id"]).into())
}
fn enabled(c: &Config, rt: &str) -> bool {
    !array(&c["disabled_runtimes"]).iter().any(|x| x == rt)
}
fn auto(c: &Config, provider: &str, l: &Json, connected: impl Fn(&str) -> bool) -> &'static str {
    if provider == "scripted" {
        return "native";
    }
    let mut wait = ("none", f64::INFINITY);
    for &rt in ORDER {
        if !enabled(c, rt) || !connected(rt) {
            continue;
        }
        let Some(until) = l[rt].as_f64() else {
            return rt;
        };
        if until < wait.1 {
            wait = (rt, until)
        }
    }
    wait.0
}
fn runtime<'a>(
    c: &'a Config,
    role: &str,
    provider: &str,
    l: &Json,
    connected: impl Fn(&str) -> bool,
) -> &'a str {
    if provider == "scripted" {
        return "native";
    }
    let name = c["runtime_by_role"][role]
        .as_str()
        .unwrap_or_else(|| c.value("runtime"));
    let base = name.split(':').next().unwrap_or_default();
    if matches!(base, "auto" | "dsh" | "acp" | "") {
        return auto(c, provider, l, connected);
    }
    if (l[base].is_number() || !enabled(c, base)) && c["failover"] != false {
        let alt = auto(c, provider, l, connected);
        if alt != "none" && !l[alt].is_number() {
            return alt;
        }
    }
    if enabled(c, base) { base } else { "none" }
}
pub fn connected(c: &Config, rt: &str, provider: &str) -> bool {
    if rt == "native" {
        native_ready(c, provider)
    } else {
        flag(&cli_status(c, rt, false)["logged_in"])
    }
}
pub fn detect(c: &Config) -> &'static str {
    let provider = c.value("provider");
    auto(c, provider, &limits(c), |rt| connected(c, rt, provider))
}
#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub role: String,
    pub runtime: String,
    pub provider: String,
    pub model: String,
    pub effort: String,
    pub tier: String,
    pub degraded: bool,
    pub simple_request: bool,
    pub limited_until: Option<f64>,
}
fn ordinary(m: &Json) -> bool {
    let d = &m["contract"];
    matches!(string(&d["complexity"]), "low" | "medium")
        && string(&m["goal"]).chars().count() <= 1500
        && array(&d["deliverables"]).len() <= 6
        && array(&d["constraints"]).len() <= 6
}
fn expensive(p: &Project, m: &Json) -> Result<u64> {
    if let Some(v) = m["tiers"]["expensive_tokens"].as_u64() {
        return Ok(v);
    }
    Ok(p.log
        .all()?
        .iter()
        .filter(|e| e["kind"] == "agent/end" && e["tier"] == "expensive")
        .fold(0u64, |a, e| {
            a.saturating_add(number(&e["usage"]["input_tokens"]))
                .saturating_add(number(&e["usage"]["output_tokens"]))
        }))
}
impl Route {
    pub fn select(p: &Project, role: &str, persona: Option<&Persona>) -> Result<Self> {
        let c = &p.config;
        let provider = if c.value("provider") == "scripted" {
            "scripted"
        } else {
            c["provider_by_role"][role]
                .as_str()
                .unwrap_or_else(|| c.value("provider"))
        };
        let l = limits(c);
        let rt = runtime(c, role, provider, &l, |rt| connected(c, rt, provider));
        ensure!(rt != "none", "{NO_EXECUTOR}");
        ensure!(ORDER.contains(&rt), "Unknown runtime {rt}");
        let m = p.meta()?;
        let s = &c["tiers"];
        let tier = s["roles"][role].as_str().unwrap_or("medium");
        ensure!(TIERS.contains(&tier), "Unknown model tier {tier}");
        let simple_request = tier == "expensive"
            && role == "planner"
            && flag(&s["simple_planner_on_medium"])
            && ordinary(&m);
        let limit = number(&s["expensive_budget_tokens"]);
        let degraded = tier == "expensive"
            && !simple_request
            && limit > 0
            && (expensive(p, &m)? as f64) >= limit as f64 * s["degrade_at"].as_f64().unwrap_or(0.9);
        let tier = if simple_request || degraded {
            "medium"
        } else {
            tier
        };
        let tiered = s["models"][rt][tier]
            .as_str()
            .filter(|x| !x.is_empty() && flag(&s["enabled"]));
        let specific = persona
            .and_then(|w| w.model.as_deref())
            .filter(|v| !v.is_empty());
        let model = if rt == "native" {
            c["providers"][provider]["model"]
                .as_str()
                .or(specific)
                .or_else(|| c["models"][role].as_str())
                .or(if provider == "anthropic" {
                    tiered
                } else {
                    None
                })
                .unwrap_or(string(&c["models"]["default"]))
        } else {
            specific.or(tiered).unwrap_or(string(&c[rt]["model"]))
        };
        let effort = persona
            .and_then(|w| w.effort.as_deref())
            .unwrap_or_else(|| match rt {
                "codex" => string(&c[rt]["reasoning_effort"]),
                "claude_code" => string(&c[rt]["effort"]),
                _ => c["effort"][role].as_str().unwrap_or("high"),
            });
        Ok(Self {
            runtime: rt.into(),
            role: role.into(),
            provider: provider.into(),
            model: model.into(),
            tier: tier.into(),
            effort: effort.into(),
            degraded,
            simple_request,
            limited_until: if provider == "scripted" {
                None
            } else {
                l[rt].as_f64()
            },
        })
    }
    pub fn record(&self, p: &Project, usage: Usage) -> Result<()> {
        p.modify(|m| {
            let t = &mut m["tiers"];
            for (s, v) in [
                ("tokens", usage.counted()),
                ("cached", usage.cached),
                ("calls", 1),
            ] {
                let key = format!("{}_{s}", self.tier);
                t[&key] = json!(number(&t[&key]).saturating_add(v));
            }
            Ok(())
        })?;
        if self.degraded || self.simple_request || self.tier == "expensive" {
            p.log.emit("tier/usage",json!({"role":self.role,"tier":self.tier,"usage":usage,"degraded":self.degraded,"simple_request":self.simple_request}))?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::Create;
    #[test]
    fn prefer_free_and_respect_explicit_disabled() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().to_owned(), None)?;
        assert_eq!(auto(&c, "anthropic", &json!({}), |_| true), "claude_code");
        let l = json!({"codex":2.0,"native":3.0,"claude_code":4.0});
        assert_eq!(auto(&c, "anthropic", &l, |_| true), "codex");
        let c = c.override_with(json!({"runtime":"codex","disabled_runtimes":["native"]}));
        assert_eq!(
            runtime(&c, "worker", "anthropic", &json!({"codex":4.0}), |_| true),
            "claude_code"
        );
        assert_eq!(
            runtime(&c, "worker", "scripted", &l, |_| panic!()),
            "native"
        );
        assert_eq!(runtime(&c, "worker", "anthropic", &l, |_| false), "codex");
        assert_eq!(
            runtime(
                &c.override_with(json!({"runtime":"native","failover":false})),
                "planner",
                "anthropic",
                &l,
                |_| true
            ),
            "none"
        );
        Ok(())
    }
    #[test]
    fn tiers_across_resume_and_cli_model() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c=Config::at(t.path().to_owned(),None)?.override_with(json!({"runtime":"codex","runtime_by_role":{"planner":"native","manager":"native"},"codex":{"model":"gpt-6.3-astra","reasoning_effort":"medium"},"tiers":{"expensive_budget_tokens":100}}));
        let p = Project::create(&c, "short", Create::default())?;
        let route = Route::select(&p, "worker", None)?;
        assert_eq!((&*route.model, &*route.effort), ("gpt-6.3-astra", "medium"));
        let first = Route::select(&p, "planner", None)?;
        assert_eq!(first.tier, "expensive");
        first.record(
            &p,
            Usage {
                input_tokens: 90,
                cached: 900,
                ..Default::default()
            },
        )?;
        let p = Project::open(&c, &p.slug)?;
        assert!(Route::select(&p, "manager", None)?.degraded);
        p.set(json!({"contract":{"complexity":"low"}}))?;
        let simple = Route::select(&p, "planner", None)?;
        assert!(simple.simple_request && !simple.degraded);
        assert_eq!(simple.model, c["tiers"]["models"]["native"]["medium"]);
        assert_eq!(p.meta()?["tiers"]["expensive_cached"], 900);
        Ok(())
    }
    #[test]
    fn limits_merge_and_reset() -> Result<()> {
        let t = tempfile::tempdir()?;
        let c = Config::at(t.path().to_owned(), None)?;
        let n = now() + 100.;
        mark(&c, "codex", n)?;
        assert_eq!(mark(&c, "codex", n - 1.)?, n);
        mark(&c, "native", now() - 5.)?;
        assert_eq!(limits(&c), json!({"codex":n}));
        clear(&c, Some("codex"))?;
        assert_eq!(limits(&c), json!({}));
        assert_eq!(classify("Session limit, resets 4:20pm"), "limit");
        assert!(retry_at("Resets at 4:20 PM (UTC)").unwrap() >= now() - 2.);
        assert_eq!(classify("invalid api key"), "setup");
        assert_eq!(classify("connection refused"), "network");
        assert_eq!(classify("test failed"), "work");
        assert!(local("http://[::1]:3304/v1"));
        assert!(!local("https://localhost.other.invalid/v1"));
        Ok(())
    }
}
