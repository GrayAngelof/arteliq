//! Failure reports are stored locally. Only explicit sends, or the owner's
//! opted-in automatic mode, use the GitHub CLI. No project attachments.
use crate::{
    Json, Result, VERSION,
    config::Config,
    events, journal,
    process::{self, Stop},
    routing,
    util::*,
};
use anyhow::{Context, ensure};
use regex::Regex;
use serde_json::json;
use std::{env, path::PathBuf, sync::LazyLock, time::Duration};
const REPO: &str = "MisterReds/arteliq";
const LABEL: &str = "artel-report";
pub fn settings(c: &Config) -> Json {
    json!({"github":match string(&c["reports"]["github"]){"auto"=>"auto","off"=>"off",_=>"ask"},"telegram":c["reports"]["telegram"]!=false})
}
pub fn patch(data: &Json) -> Result<Json> {
    ensure!(
        matches!(string(&data["github"]), "ask" | "auto" | "off")
            && data.get("telegram").is_none_or(Json::is_boolean),
        "Invalid reporting mode"
    );
    Ok(json!({"reports":{"github":data["github"],"telegram":data["telegram"]!=false}}))
}
pub fn hide(s: &str) -> String {
    let mut text = events::redact(s);
    if let Ok(home) = home_dir()
        && let Some(path) = home.to_str()
        && path.len() > 2
    {
        text = text.replace(path, "~");
    }
    if let Some(name) = env::var("USER")
        .or_else(|_| env::var("USERNAME"))
        .ok()
        .filter(|s| s.len() >= 3)
        && let Ok(re) = Regex::new(&format!(r"\b{}\b", regex::escape(&name)))
    {
        text = re.replace_all(&text, "<user>").into_owned();
    }
    text
}
fn sanitize(value: &mut Json) {
    match value {
        Json::Object(o) => {
            for v in o.values_mut() {
                sanitize(v)
            }
        }
        Json::Array(a) => {
            for v in a {
                sanitize(v)
            }
        }
        Json::String(s) => *s = hide(s),
        _ => {}
    }
}
pub fn fingerprint(kind: &str, text: &str) -> String {
    static IDS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"0x[0-9a-f]+|\b[0-9a-f]{7,}\b|\d+").unwrap());
    static PATH: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(/[\w.\-<>~]+)+").unwrap());
    let text = text.to_lowercase();
    let norm = IDS.replace_all(&text, "#");
    let norm = PATH.replace_all(&norm, "/…");
    sha(format!(
        "{kind}|{}",
        clip(&norm.split_whitespace().collect::<Vec<_>>().join(" "), 400)
    ))[..12]
        .to_owned()
}
fn folder(c: &Config) -> PathBuf {
    c.home.join("reports")
}
pub fn record(
    c: &Config,
    kind: &str,
    title: &str,
    text: &str,
    diagnosis: Option<&Json>,
) -> Result<Json> {
    let mut row = json!({"id":&uid()[..10],"ts":now(),"kind":kind,"title":clip(&hide(title),200),"text":tail(&hide(text),6000),
        "fingerprint":fingerprint(kind,&format!("{title}\n{}",clip(text,400))),"version":VERSION,
        "system":format!("{} {} · Rust",env::consts::OS,env::consts::ARCH)});
    if let Some(d) = diagnosis {
        for k in ["cause", "who", "steps", "evidence", "by", "confidence"] {
            row["diagnosis"][k] = d[k].clone();
        }
        sanitize(&mut row["diagnosis"]);
        row["project"] = d["project"].clone();
        row["task_id"] = d["task_id"].clone();
    }
    journal::append(&folder(c).join("reports.jsonl"), &row)?;
    if settings(c)["github"] == "auto" {
        let cfg = c.clone();
        let id = string(&row["id"]).to_owned();
        let _ = std::thread::Builder::new()
            .name("reports".into())
            .spawn(move || {
                let _ = send(&cfg, &id);
            });
    }
    Ok(row)
}
fn sent(c: &Config) -> Json {
    read_json(&folder(c).join("sent.json"))
        .ok()
        .filter(Json::is_object)
        .unwrap_or_else(|| json!({}))
}
pub fn load(c: &Config, limit: usize) -> Result<Vec<Json>> {
    let sent = sent(c);
    let mut records = journal::tail_rows(&folder(c).join("reports.jsonl"), limit)?;
    records.reverse();
    for r in &mut records {
        r["sent"] = sent[string(&r["fingerprint"])].clone();
    }
    Ok(records)
}
pub fn get(c: &Config, id: &str) -> Result<Json> {
    let mut r = load(c, 10_000)?
        .into_iter()
        .find(|r| r["id"] == id)
        .context("Нет такого отчёта")?;
    r["markdown"] = json!(markdown(&r));
    Ok(r)
}
fn markdown(r: &Json) -> String {
    let d = &r["diagnosis"];
    let mut out = format!(
        "**{}**\n\nArteliq `{}` · {} · `{}`\n\nОтпечаток `{}`\n",
        string(&r["title"]),
        string(&r["version"]),
        string(&r["system"]),
        string(&r["kind"]),
        string(&r["fingerprint"])
    );
    if d.is_object() {
        out.push_str(&format!(
            "\n### Диагностика\n\n{}\n\n{}\n\n",
            string(&d["cause"]),
            string(&d["evidence"])
        ));
        for (i, step) in strings(&d["steps"]).iter().enumerate() {
            out.push_str(&format!("{}. {step}\n", i + 1));
        }
    }
    out.push_str("\n### Подробности\n\n");
    for line in tail(string(&r["text"]), 4000).lines() {
        out.push_str(&format!("    {line}\n"));
    }
    // Never render mentions, HTML, or embedded images supplied by a model.
    hide(&out)
        .replace('@', "＠")
        .replace('<', "&lt;")
        .replace("![", "! [")
}
fn gh(c: &Config, args: &[&str], input: Option<&str>) -> Result<String> {
    let bin = routing::resolve(c, "gh").context("Требуется GitHub CLI")?;
    let mut cmd = process::command(c, "native", bin, &c.home);
    cmd.env("GH_PROMPT_DISABLED", "1")
        .env("GH_HOST", "github.com")
        .args(args);
    let out = process::capture(
        &mut cmd,
        input.map(|s| s.as_bytes().to_owned()),
        Duration::from_secs(if args.first() == Some(&"auth") {
            12
        } else {
            50
        }),
        &Stop::default(),
        16_384,
    )?;
    ensure!(out.success(), "{}", hide(tail(&out.stderr, 360)));
    Ok(out.stdout.trim().to_owned())
}
pub fn ready(c: &Config) -> Json {
    if routing::resolve(c, "gh").is_none() {
        return json!({"ok":false,"reason":"GitHub CLI не установлен"});
    }
    if gh(c, &["auth", "status", "--hostname", "github.com"], None).is_err() {
        return json!({"ok":false,"reason":"Войдите через gh auth login"});
    }
    json!({"ok":true,"repo":REPO})
}
pub fn send(c: &Config, id: &str) -> Result<Json> {
    ensure!(settings(c)["github"] != "off", "Публикация отключена");
    let _guard = lock(&folder(c).join(".send.lock"))?;
    let r = get(c, id)?;
    let fp = string(&r["fingerprint"]);
    ensure!(
        fp.len() == 12 && fp.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid report"
    );
    let mut sent = sent(c);
    if sent[fp]["id"] == id {
        return Ok(json!({"ok":true,"already":true,"url":sent[fp]["url"]}));
    }
    let find = gh(
        c,
        &[
            "issue",
            "list",
            "-R",
            REPO,
            "--state",
            "open",
            "--label",
            LABEL,
            "--search",
            &format!("{fp} in:body"),
            "--json",
            "number,url",
            "--limit",
            "1",
        ],
        None,
    )?;
    let list: Json = serde_json::from_str(&find)?;
    let body = string(&r["markdown"]);
    let (url, comment) = if let Some(hit) = array(&list).first() {
        let n = hit["number"]
            .as_u64()
            .context("Missing issue number")?
            .to_string();
        gh(
            c,
            &["issue", "comment", &n, "-R", REPO, "--body-file", "-"],
            Some(body),
        )?;
        (string(&hit["url"]).to_owned(), true)
    } else {
        let _ = gh(
            c,
            &[
                "label",
                "create",
                LABEL,
                "-R",
                REPO,
                "--color",
                "B5522B",
                "--description",
                "Failure reported by Arteliq",
            ],
            None,
        );
        let title = format!(
            "[сбой] {}",
            clip(&hide(string(&r["title"])).replace('@', "＠"), 120)
        );
        let url = gh(
            c,
            &[
                "issue",
                "create",
                "-R",
                REPO,
                "--title",
                &title,
                "--label",
                LABEL,
                "--body-file",
                "-",
            ],
            Some(body),
        )?;
        (url, false)
    };
    ensure!(
        url.to_ascii_lowercase()
            .starts_with("https://github.com/misterreds/arteliq/issues/"),
        "GitHub returned an unexpected link"
    );
    sent[fp] = json!({"id":id,"url":url,"at":now(),"comment":comment});
    write_json(&folder(c).join("sent.json"), &sent)?;
    Ok(json!({"ok":true,"url":url,"comment":comment}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_reports_redact_and_dedupe() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        assert_eq!(settings(&c)["github"], "ask");
        let x = record(
            &c,
            "failure",
            "Oops 23",
            "a@example.org /path/abc 79",
            Some(&json!({"project":"private","steps":["password=hidden"]})),
        )?;
        let y = record(&c, "failure", "Oops 88", "a@example.org /var/user 23", None)?;
        assert_eq!(x["fingerprint"], y["fingerprint"]);
        let x = get(&c, string(&x["id"]))?;
        assert!(!x.to_string().contains("example.org"));
        assert!(!string(&x["markdown"]).contains("hidden"));
        assert!(!string(&x["markdown"]).contains("private"));
        assert_eq!(load(&c, 1)?[0]["id"], y["id"]);
        let c = c.override_with(json!({"reports":{"github":"off"}}));
        assert!(send(&c, string(&x["id"])).is_err());
        Ok(())
    }
}
