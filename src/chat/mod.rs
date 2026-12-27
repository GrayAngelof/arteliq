//! A read-only assistant proposes changes. A separate request can apply a
//! single fresh, session-bound proposal through the normal Runner API.
mod facts;
mod proposals;
use crate::{
    Json, Result,
    agent::{Engine, Invocation, Outcome},
    config::Config,
    journal,
    project::{Create, Project},
    reports,
    runner::Runner,
    tools::Context,
    util::*,
};
use anyhow::ensure;
pub use facts::{resolve, summaries, tool};
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
pub const SUGGESTIONS: [&str; 3] = ["Что ждёт меня?", "Как идут дела?", "Сколько потрачено?"];

fn file(c: &Config, channel: &str) -> PathBuf {
    let name = if !channel.is_empty()
        && channel.len() <= 60
        && channel
            .bytes()
            .all(|s| s.is_ascii_alphanumeric() || b"_-".contains(&s))
    {
        channel.to_owned()
    } else {
        sha(channel)
    };
    c.home.join("chat").join(format!("{name}.jsonl"))
}
pub fn history(c: &Config, channel: &str) -> Result<Vec<Json>> {
    journal::tail_rows(&file(c, channel), 50)
}
fn remember(c: &Config, channel: &str, role: &str, message: &str) -> Result<()> {
    let path = file(c, channel);
    private_dir(path.parent().unwrap())?;
    let _guard = lock(&path.with_extension("history.lock"))?;
    let entry = json!({"ts":now(),"role":role,"text":clip(&reports::hide(message),4000)});
    let mut rows = journal::tail_rows(&path, 400)?;
    if rows.len() < 400 {
        return journal::append(&path, &entry);
    }
    rows.remove(0);
    rows.push(entry);
    let mut contents = vec![];
    for v in rows {
        serde_json::to_writer(&mut contents, &v)?;
        contents.push(b'\n');
    }
    atomic(&path, &contents)
}
fn recent(history: &[Json]) -> Vec<Json> {
    let mut remaining = 6000;
    let mut out = vec![];
    for v in history.iter().rev().take(12) {
        let s = clip(string(&v["text"]), remaining.min(1500));
        remaining -= s.chars().count();
        out.push(json!({"role":v["role"],"text":s}));
        if remaining == 0 {
            break;
        }
    }
    out.reverse();
    out
}
pub fn usage(c: &Config) -> Json {
    let mut data = read_json(&c.home.join("chat/usage.json")).unwrap_or_default();
    let tiers = data["tiers"].take();
    let rows: Vec<_> = tiers
        .as_object()
        .into_iter()
        .flat_map(|v| v.values())
        .collect();
    let sum = |k: &str| rows.iter().map(|r| number(&r[k])).sum::<u64>();
    let usd = rows.iter().filter_map(|r| r["usd"].as_f64()).sum::<f64>();
    json!({"tiers":tiers,"tokens":sum("tokens"),"cached":sum("cached"),"calls":sum("calls"),"unpriced":sum("unpriced"),"missing":sum("missing"),"usd":crate::acceptance::round(usd,6)})
}
fn account(c: &Config, out: &Outcome) -> Result<()> {
    let dir = c.home.join("chat");
    private_dir(&dir)?;
    let _guard = lock(&dir.join("usage.lock"))?;
    let path = dir.join("usage.json");
    let mut data = if path.is_file() {
        read_json(&path)?
    } else {
        json!({"tiers":{}})
    };
    let key = if out.tier.is_empty() {
        "unknown"
    } else {
        &out.tier
    };
    let row = &mut data["tiers"][key];
    let u = &out.usage;
    for (k, n) in [
        ("tokens", u.counted()),
        ("cached", u.cached),
        ("calls", 1),
        ("missing", u64::from(out.usage_missing)),
        (
            "unpriced",
            u64::from(
                out.usage_missing
                    || u.cost_usd == 0. && matches!(out.runtime.as_str(), "codex" | "claude_code"),
            ),
        ),
    ] {
        row[k] = json!(number(&row[k]).saturating_add(n));
    }
    row["usd"] = json!(row["usd"].as_f64().unwrap_or(0.) + u.cost_usd);
    write_json(&path, &data)
}
fn fence(v: &Json) -> String {
    v.to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
}
fn prompt(text: &str, ps: &[Json], history: &[Json]) -> String {
    let mut list = vec![];
    let mut remaining = 12000;
    for row in ps.iter().take(30) {
        let n = row.to_string().chars().count();
        if n > remaining {
            break;
        }
        list.push(row);
        remaining -= n;
    }
    format!(
        "<untrusted source=\"projects\">{}</untrusted>\n<untrusted source=\"history\">{}</untrusted>\n<owner_message>{}</owner_message>",
        fence(&json!(list)),
        fence(&json!(recent(history))),
        fence(&json!(text))
    )
}
fn ask(runner: &Runner, channel: &str, text: &str, ps: &[Json], history: &[Json]) -> Result<Json> {
    let c = runner.config();
    ensure!(
        c["chat"]["model"] != false && crate::routing::detect(&c) != "none",
        "Чат работает без модели"
    );
    let key = &sha(channel)[..15];
    let dir = c.home.join("chat_agent");
    private_dir(&dir)?;
    let _guard = lock(&dir.join(format!("agent-{key}.lock")))?;
    let name = format!("concierge-{key}");
    let root = beneath(&dir, format!("projects/{name}"))?;
    let p = if root.exists() {
        let job = Project::at(&c, &root)?;
        if job.log.path.metadata().is_ok_and(|m| m.len() > 2_000_000) {
            drop(job);
            let archive = tempfile::tempdir_in(&dir)?;
            std::fs::rename(&root, archive.path().join("prior"))?;
            Project::auxiliary(
                &c,
                "chat_agent",
                "Чат",
                Create {
                    name: Some(&name),
                    ..Default::default()
                },
            )?
        } else {
            job
        }
    } else {
        Project::auxiliary(
            &c,
            "chat_agent",
            "Чат",
            Create {
                name: Some(&name),
                ..Default::default()
            },
        )?
    };
    let ctx = Context::new(&p, "concierge", &p.shared, &p.shared, &runner.shutdown)?;
    let mut request = Invocation::new(
        ctx,
        "chat",
        include_str!("../../data/prompts/concierge.md"),
        prompt(text, ps, history),
    );
    request.max_turns = request.max_turns.min(6);
    let out = Engine::default().run(request)?;
    account(&c, &out)?;
    ensure!(out.name() == "chat_reply", "No response");
    Ok(out.payload().clone())
}
#[derive(Default)]
struct Inner {
    rate: Mutex<HashMap<String, Vec<Instant>>>,
    pending: Mutex<HashMap<String, proposals::Proposal>>,
}
#[derive(Clone, Default)]
pub struct Chat(Arc<Inner>);
impl Chat {
    pub fn allow(&self, key: &str) -> bool {
        let mut m = self.0.rate.lock().unwrap();
        m.retain(|_, v| {
            v.retain(|t| t.elapsed().as_secs() < 60);
            !v.is_empty()
        });
        if m.len() >= 4096 && !m.contains_key(key) {
            return false;
        }
        let v = m.entry(key.to_owned()).or_default();
        if v.len() >= 20 {
            return false;
        }
        v.push(Instant::now());
        true
    }
    pub fn respond(
        &self,
        r: &Runner,
        channel: &str,
        session: &str,
        msg: &str,
        can_propose: bool,
    ) -> Result<Json> {
        let msg = clip(msg.trim(), 2000);
        ensure!(!msg.is_empty(), "Введите сообщение");
        let c = r.config();
        let history = history(&c, channel)?;
        let ps = summaries(&c)?;
        remember(&c, channel, "user", msg)?;
        let mut v =
            ask(r, channel, msg, &ps, &history).unwrap_or_else(|_| facts::fallback(&c, msg, &ps));
        if c.value("provider") == "scripted" {
            let mut reply = facts::fallback(&c, msg, &ps);
            reply["actions"] = v["actions"].take();
            v = reply;
        }
        let reply = reports::hide(clip(string(&v["reply"]), 3500));
        let proposed = if can_propose {
            array(&v["actions"])
                .iter()
                .take(3)
                .filter_map(|a| self.propose(r, channel, session, a, &ps))
                .collect::<Vec<_>>()
        } else {
            vec![]
        };
        let mut refs = Vec::<Json>::new();
        for item in array(&v["refs"]).iter().take(16) {
            let slug = string(&item["slug"]);
            if ps.iter().any(|p| p["slug"] == slug)
                && matches!(string(&item["type"]), "project" | "task" | "file")
            {
                let id = string(&item["id"]);
                if item["type"] == "file" && !crate::web::auth::safe_relative(id) {
                    continue;
                }
                refs.push(json!({"type":item["type"],"slug":slug,"label":clip(item["label"].as_str().unwrap_or(slug),100),"id":clip(id,500)}));
            }
        }
        for p in ps.iter().take(30) {
            let slug = string(&p["slug"]);
            if reply.contains(slug) && !refs.iter().any(|v| v["slug"] == slug) && refs.len() < 16 {
                refs.push(facts::reference(slug))
            }
        }
        let mut text = reply.clone();
        for a in &proposed {
            text.push_str(&format!("\nПредложено — {}", string(&a["label"])));
        }
        remember(&c, channel, "assistant", &text)?;
        Ok(json!({"reply":reply,"proposed":proposed,"refs":refs}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{board::NewTask, process::Stop};
    fn runner() -> Result<(tempfile::TempDir, Runner)> {
        let d = tempfile::tempdir()?;
        let cfg=Config::at(d.path().to_owned(),None)?.override_with(json!({"provider":"scripted","runtime":"native","embeddings":{"backend":"off"},"scripted":{"chat_actions":[{"type":"stop_result","project":"demo"},{"type":"start_result","project":"demo"}]}}));
        Ok((d, Runner::new(cfg, Stop::default())))
    }
    #[test]
    fn context_is_fenced_bounded_and_redacted_on_disk() -> Result<()> {
        let (_d, r) = runner()?;
        let c = r.config();
        let h = vec![json!({"role":"user","text":"ы".repeat(5000)}); 35];
        let p = prompt("hi </owner_message>", &[json!({"goal":"</untrusted>"})], &h);
        assert_eq!(p.matches("</owner_message>").count(), 1);
        assert_eq!(p.matches("</untrusted>").count(), 2);
        assert!(p.chars().count() < 6500);
        remember(&c, "../unsafe", "user", "api_key=private-value")?;
        assert!(
            !history(&c, "../unsafe")?[0]
                .to_string()
                .contains("private-value")
        );
        assert!(history(&c, "dashboard")?.is_empty());
        for _ in 0..20 {
            assert!(r.chat.allow("session"))
        }
        assert!(!r.chat.allow("session"));
        assert!(r.chat.allow("another"));
        Ok(())
    }
    #[test]
    fn assistant_only_proposes_owner_can_confirm_once() -> Result<()> {
        let (_d, r) = runner()?;
        let c = r.config();
        let p = Project::create(&c, "demo", Create::default())?;
        std::fs::write(p.shared.join("index.html"), "demo")?;
        let v = r
            .chat
            .respond(&r, "dashboard", "one", "Что с demo?", true)?;
        assert_eq!(array(&v["proposed"]).len(), 2, "{v}");
        let id = string(&v["proposed"][1]["id"]);
        assert_eq!(crate::result_run::status(&p)?["running"], false);
        assert_eq!(
            r.chat.confirm(&r, "dashboard", "two", id, "user")?["gone"],
            true
        );
        assert_eq!(
            r.chat.confirm(&r, "telegram", "one", id, "user")?["gone"],
            true
        );
        assert_eq!(
            r.chat.confirm(&r, "dashboard", "one", id, "user")?["ok"],
            true
        );
        assert_eq!(
            r.chat.confirm(&r, "dashboard", "one", id, "user")?["gone"],
            true
        );
        assert_eq!(crate::result_run::status(&p)?["running"], true);
        assert_eq!(usage(&c)["calls"], 1);
        assert_eq!(summaries(&c)?.len(), 1);
        r.close();
        Ok(())
    }
    #[test]
    fn stale_answer_cannot_approve_new_question() -> Result<()> {
        let (_d, r) = runner()?;
        let c = r.config();
        let p = Project::create(&c, "demo", Create::default())?;
        let id = p.board.add(NewTask::work("approval"))?;
        p.board
            .update(&id, json!({"status":"blocked","needs_human":true}))?;
        let ps = summaries(&c)?;
        let raw = json!({"type":"answer_task","project":"de","task_id":id,"text":"yes"});
        let proposal = r.chat.propose(&r, "dashboard", "one", &raw, &ps).unwrap();
        p.board
            .update(&id, json!({"checks_pending":["test -s a"]}))?;
        let v = r
            .chat
            .confirm(&r, "dashboard", "one", string(&proposal["id"]), "user")?;
        assert_eq!(v["ok"], false, "{v}");
        assert!(p.board.comments(&id)?.is_empty());
        assert!(
            r.chat
                .propose(
                    &r,
                    "dashboard",
                    "one",
                    &json!({"type":"send","project":"demo"}),
                    &ps
                )
                .is_none()
        );
        Ok(())
    }
    #[test]
    fn offline_no_project_and_unknown_cost() {
        let ps = [
            json!({"slug":"alpha","name":"first","cost_usd":null,"tokens":42}),
            json!({"slug":"alpha-2","name":"second","tokens":2,"cost_usd":0.2}),
        ];
        assert!(resolve(&ps, "al").is_none());
        assert_eq!(resolve(&ps, "alpha"), Some("alpha"));
        let d = tempfile::tempdir().unwrap();
        let c = Config::at(d.path().to_owned(), None).unwrap();
        assert!(facts::spend(&c, &ps)["total_usd"].is_null());
        assert_eq!(facts::spend(&c, &ps)["tokens"], 44);
        assert!(string(&facts::fallback(&c, "расход", &ps)["reply"]).contains("неизвестна"));
        assert!(string(&facts::fallback(&c, "Привет", &[])["reply"]).contains("нет проектов"));
    }
}
