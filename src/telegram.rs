//! Telegram Bot API. The token stays in the process environment. Persist
//! pairing, the update offset, and notification cursors under one file lock.
use crate::{Json, Result, chat, config::Config, net, reports, runner::Runner, util::*};
use anyhow::{Context, ensure};
use serde_json::json;
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
const ENV: &str = "ARTEL_TELEGRAM_TOKEN";
const HELP: &str = "Arteliq\n/status — сводка\n/projects — список проектов\n/p N — детали\n/new цель — начать проект\n/answer N текст — ответить\n/stop N и /resume N — остановить или продолжить\n/update — обновления\n/unpair — отвязать чат";
pub fn configured() -> bool {
    token().is_some()
}
fn token() -> Option<String> {
    std::env::var(ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| {
            !s.is_empty()
                && s.len() < 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
        })
}
fn state(c: &Config) -> Result<Json> {
    let file = beneath(&c.home, "telegram.json")?;
    let mut d = json!({"paired":[],"users":{},"notified":{},"offset":0});
    if file.exists() {
        merge(&mut d, read_json(&file)?)
    }
    ensure!(
        d["paired"].is_array() && d["users"].is_object() && d["notified"].is_object(),
        "Invalid Telegram state"
    );
    Ok(d)
}
fn modify<T>(c: &Config, f: impl FnOnce(&mut Json) -> T) -> Result<T> {
    let _lock = lock(&c.home.join(".telegram.lock"))?;
    let mut d = state(c)?;
    let out = f(&mut d);
    write_json(&c.home.join("telegram.json"), &d)?;
    Ok(out)
}
fn valid(d: &Json) -> bool {
    d["pair"]["expires"].as_f64().unwrap_or_default() > now() && number(&d["pair"]["attempts"]) < 8
}
pub fn status(c: &Config) -> Result<Json> {
    let d = state(c)?;
    Ok(
        json!({"token_set":configured(),"token_env":ENV,"paired":array(&d["paired"]).len(),"code":valid(&d).then(||d["pair"]["code"].clone())}),
    )
}
pub fn new_code(c: &Config) -> Result<String> {
    let code = format!("{:06}", rand::random_range(0..1_000_000));
    modify(c, |d| {
        d["pair"] = json!({"code":code,"expires":now()+900.,"attempts":0})
    })?;
    Ok(code)
}
fn pair(c: &Config, chat: i64, user: i64, code: &str) -> Result<bool> {
    if chat <= 0 || user != chat {
        return Ok(false);
    }
    modify(c, |d| {
        if !valid(d) {
            return false;
        }
        let expected = string(&d["pair"]["code"]);
        if expected.len() != 6 || !bool::from(expected.as_bytes().ct_eq(code.as_bytes())) {
            d["pair"]["attempts"] = json!(number(&d["pair"]["attempts"]) + 1);
            return false;
        }
        if !array(&d["paired"]).contains(&json!(chat)) {
            d["paired"].as_array_mut().unwrap().push(json!(chat));
        }
        d["users"][chat.to_string()] = json!(user);
        d.as_object_mut().unwrap().remove("pair");
        true
    })
}
fn owner(d: &Json, chat: i64, user: i64) -> bool {
    chat > 0
        && chat == user
        && array(&d["paired"]).contains(&json!(chat))
        && d["users"][chat.to_string()]
            .as_i64()
            .is_none_or(|id| id == user)
}
fn split(text: &str) -> (&str, &str) {
    text.trim()
        .split_once(char::is_whitespace)
        .map(|(a, b)| (a, b.trim()))
        .unwrap_or((text.trim(), ""))
}
fn message(s: &str) -> Json {
    json!({"text":clip(&reports::hide(s),3900)})
}
struct Bot {
    runner: Runner,
    token: String,
    listing: HashMap<i64, Vec<String>>,
    updates: HashMap<i64, (String, String, Instant)>,
    started: f64,
}
impl Bot {
    fn call(&self, method: &str, body: Json) -> Result<Json> {
        let url = format!("https://api.telegram.org/bot{}/{method}", self.token);
        let mut v = net::send(net::client(&url, 24)?.post(&url).json(&body))
            .map_err(|_| anyhow::anyhow!("Telegram API недоступен"))?;
        ensure!(flag(&v["ok"]), "Telegram отклонил запрос");
        Ok(v["result"].take())
    }
    fn send(&self, id: i64, mut body: Json) -> Result<()> {
        if body.is_null() {
            return Ok(());
        }
        body["chat_id"] = json!(id);
        body["link_preview_options"] = json!({"is_disabled":true});
        self.call("sendMessage", body)?;
        Ok(())
    }
    fn select(&self, id: i64, arg: &str, ps: &[Json]) -> Result<String> {
        if let Some(n) = arg.parse::<usize>().ok().and_then(|n| n.checked_sub(1)) {
            return self
                .listing
                .get(&id)
                .and_then(|v| v.get(n))
                .cloned()
                .context("Сначала запросите /projects");
        }
        chat::resolve(ps, arg)
            .map(str::to_owned)
            .context("Уточните проект через /projects")
    }
    fn handle(&mut self, id: i64, user: i64, text: &str, button: bool) -> Result<Json> {
        let c = self.runner.config();
        let r = &self.runner;
        let d = state(&c)?;
        let (cmd, arg) = split(text);
        let cmd = cmd.split('@').next().unwrap_or("").to_lowercase();
        if !owner(&d, id, user) {
            if id <= 0 || id != user || button {
                return Ok(Json::Null);
            }
            if cmd == "/pair" && pair(&c, id, user, arg)? {
                return Ok(message(HELP));
            }
            return Ok(message(
                "Отправьте /pair и действующий код из панели Arteliq",
            ));
        }
        let channel = format!("telegram-{id}");
        let session = user.to_string();
        if !r.chat.allow(&channel) {
            return Ok(message("Подождите минуту"));
        }
        if button {
            if let Some(nonce) = text.strip_prefix("update:") {
                if let Some((key, tag, at)) = self.updates.remove(&id)
                    && key == nonce
                    && at.elapsed().as_secs() < 600
                {
                    r.updater
                        .apply_version(&c, crate::update::Action::Update, Some(&tag))?;
                    return Ok(message(&format!(
                        "Версия {tag} установлена. Панель перезапустится после завершения проектов."
                    )));
                }
                return Ok(message("Подтверждение устарело. Запросите /update заново."));
            }
            if let Some(pid) = text.strip_prefix("chat:") {
                let out = r.chat.confirm(r, &channel, &session, pid, "telegram")?;
                return Ok(message(string(&out["label"])));
            }
            return Ok(Json::Null);
        }
        let response = match cmd.as_str() {
            "/start" | "/help" => message(HELP),
            "/unpair" => {
                modify(&c, |v| {
                    v["paired"].as_array_mut().unwrap().retain(|n| n != id);
                    v["users"].as_object_mut().unwrap().remove(&id.to_string());
                })?;
                message("Чат отвязан")
            }
            "/new" => {
                let slug = r.start(clip(arg, 2000), None)?;
                message(&format!("Создан проект {slug}"))
            }
            "/status" | "/projects" => {
                let ps = r.portfolio()?;
                let mut lines = vec![];
                let mut ids = vec![];
                for (i, p) in ps.iter().take(32).enumerate() {
                    let slug = string(&p["slug"]);
                    ids.push(slug.to_owned());
                    lines.push(format!(
                        "{}. {} — {} ({}/{})",
                        i + 1,
                        slug,
                        crate::analytics::project_status(string(&p["status"])),
                        number(&p["tasks_done"]),
                        number(&p["tasks_total"])
                    ))
                }
                self.listing.insert(id, ids);
                if lines.is_empty() {
                    message("Проектов пока нет")
                } else {
                    message(&lines.join("\n"))
                }
            }
            "/stop" | "/resume" | "/answer" | "/p" => {
                let (key, text) = split(arg);
                let slug = self.select(id, key, &chat::summaries(&c)?)?;
                let p = r.open(&slug)?;
                match cmd.as_str() {
                    "/stop" => message(if r.stop(&slug, "telegram")? {
                        "Запрошена остановка"
                    } else {
                        "Проект уже остановлен"
                    }),
                    "/resume" => message(if r.resume(&slug, "telegram", false)? {
                        "Проект продолжен"
                    } else {
                        "Проект уже выполняется"
                    }),
                    "/answer" => {
                        let tasks = p.board.work(&["blocked"])?;
                        let waiting = tasks
                            .iter()
                            .filter(|t| flag(&t["needs_human"]))
                            .collect::<Vec<_>>();
                        ensure!(
                            waiting.len() == 1,
                            "Выберите конкретную задачу в панели Arteliq"
                        );
                        r.comment(
                            &slug,
                            string(&waiting[0]["id"]),
                            clip(text, 2000),
                            "telegram",
                        )?;
                        message("Ответ сохранён")
                    }
                    _ => {
                        let m = p.meta()?;
                        let mut out = format!(
                            "{slug} — {}\n{}\n{}",
                            crate::analytics::project_status(string(&m["status"])),
                            clip(string(&m["goal"]), 500),
                            clip(string(&m["blocked_reason"]), 400)
                        );
                        for row in p
                            .board
                            .work(&["running", "blocked", "review", "ready", "done"])?
                            .iter()
                            .take(16)
                        {
                            out.push_str(&format!(
                                "\n{} · {}",
                                crate::analytics::task_status(string(&row["status"])),
                                clip(string(&row["title"]), 100)
                            ));
                        }
                        message(&out)
                    }
                }
            }
            "/update" => {
                let st = r.updater.status(&c, true)?;
                if flag(&st["can_update"]) {
                    let tag = string(&st["remote"]);
                    let key = uid();
                    self.updates
                        .insert(id, (key.clone(), tag.into(), Instant::now()));
                    json!({"text":format!("Доступна версия Arteliq {tag}"),"reply_markup":{"inline_keyboard":[[{"text":format!("Установить {tag}"),"callback_data":format!("update:{key}")}]]}})
                } else {
                    message(string(&st["reason"]))
                }
            }
            _ if cmd.starts_with('/') => message(HELP),
            _ => {
                let v = r.chat.respond(r, &channel, &session, text, true)?;
                let mut out = message(string(&v["reply"]));
                let buttons=array(&v["proposed"]).iter().map(|a|json!([{"text":clip(string(&a["label"]),90),"callback_data":format!("chat:{}",string(&a["id"]))}])).collect::<Vec<_>>();
                if !buttons.is_empty() {
                    out["reply_markup"] = json!({"inline_keyboard":buttons});
                }
                out
            }
        };
        Ok(response)
    }
    fn update(&mut self, v: &Json) -> Result<()> {
        let button = v["callback_query"].is_object();
        let msg = if button {
            &v["callback_query"]["message"]
        } else {
            &v["message"]
        };
        let Some(id) = msg["chat"]["id"].as_i64() else {
            return Ok(());
        };
        if msg["chat"]["type"] != "private" {
            return Ok(());
        }
        let (from, text) = if button {
            let q = &v["callback_query"];
            let _ = self.call("answerCallbackQuery", json!({"callback_query_id":q["id"]}));
            (&q["from"], string(&q["data"]))
        } else {
            (&msg["from"], string(&msg["text"]))
        };
        if text.trim().is_empty() || flag(&from["is_bot"]) {
            return Ok(());
        }
        let Some(user) = from["id"].as_i64() else {
            return Ok(());
        };
        let out = self
            .handle(id, user, text, button)
            .unwrap_or_else(|e| message(clip(&e.to_string(), 300)));
        self.send(id, out)
    }
    fn poll(&mut self) -> Result<()> {
        let c = self.runner.config();
        let updates=self.call("getUpdates",json!({"offset":number(&state(&c)?["offset"]),"timeout":10,"allowed_updates":["message","callback_query"]}))?;
        for v in array(&updates) {
            let Some(id) = v["update_id"].as_u64() else {
                continue;
            };
            // Persist before acting. A lost reply must not start the same project twice.
            if modify(&c, |d| {
                if id < number(&d["offset"]) {
                    return false;
                }
                d["offset"] = json!(id.saturating_add(1));
                true
            })? {
                let _ = self.update(v);
            }
        }
        Ok(())
    }
    fn changes(&self, d: &Json) -> Result<(Json, Vec<String>)> {
        let mut seen = d["notified"].clone();
        let mut notes = vec![];
        for p in self.runner.portfolio()? {
            let slug = string(&p["slug"]);
            let st = string(&p["status"]);
            if seen[slug] != st {
                let first = seen[slug].is_null();
                seen[slug] = json!(st);
                if matches!(st, "done" | "waiting_human" | "error" | "paused_budget")
                    && !(first
                        && st == "done"
                        && p["created_at"].as_f64().unwrap_or_default() < self.started)
                {
                    let mut line = format!("{slug} — {}", crate::analytics::project_status(st));
                    if st == "waiting_human" || st == "error" {
                        let m = self.runner.open(slug)?.meta()?;
                        line.push_str(&format!("\n{}", clip(string(&m["blocked_reason"]), 400)));
                    }
                    notes.push(line);
                }
            }
            let key = format!("{slug}#net");
            if let Some(note) = array(&p["attention"])
                .iter()
                .find(|v| v["kind"] == "network_wait")
            {
                if seen[&key] != note["since"] {
                    seen[&key] = note["since"].clone();
                    notes.push(format!(
                        "Сеть недоступна для {slug}\n{}",
                        string(&note["question"])
                    ));
                }
            } else if let Some(m) = seen.as_object_mut() {
                m.remove(&key);
            }
        }
        let cfg = self.runner.config();
        if flag(&reports::settings(&cfg)["telegram"]) {
            let since = seen["_reports"].as_f64().unwrap_or(self.started);
            for row in reports::load(&cfg, 30)?.iter().rev() {
                if row["ts"].as_f64().unwrap_or_default() > since {
                    notes.push(format!(
                        "Сбой — {}\n{}",
                        string(&row["title"]),
                        string(&row["diagnosis"]["cause"])
                    ));
                    seen["_reports"] = row["ts"].clone();
                }
            }
        }
        Ok((seen, notes))
    }
    fn notify(&self) -> Result<()> {
        let c = self.runner.config();
        let d = state(&c)?;
        if array(&d["paired"]).is_empty() {
            return Ok(());
        }
        let (seen, notes) = self.changes(&d)?;
        for id in array(&d["paired"]).iter().filter_map(Json::as_i64) {
            if !owner(&d, id, id) {
                continue;
            }
            for text in &notes {
                if !owner(&state(&c)?, id, id) {
                    break;
                }
                self.send(id, message(text))?;
            }
        }
        if seen != d["notified"] {
            modify(&c, |d| d["notified"] = seen)?
        }
        Ok(())
    }
}
pub fn run(r: Runner) -> Result<()> {
    let c = r.config();
    let token = token().context("Задайте ARTEL_TELEGRAM_TOKEN")?;
    let _guard = try_lock(&c.home.join(".telegram-poll.lock"))?.context("Telegram уже запущен")?;
    let stop = r.shutdown.clone();
    let mut bot = Bot {
        runner: r,
        token,
        listing: HashMap::new(),
        started: now(),
        updates: HashMap::new(),
    };
    let mut backoff = 1;
    let mut last = Instant::now();
    while !stop.cancelled() {
        if bot.poll().is_ok() {
            backoff = 1
        } else {
            if stop.sleep(Duration::from_secs(backoff)).is_err() {
                break;
            }
            backoff = (2 * backoff).min(60);
        }
        if last.elapsed().as_secs() >= 15 && !stop.cancelled() {
            let _ = bot.notify();
            last = Instant::now();
        }
    }
    Ok(())
}
pub fn background(r: &Runner) {
    if configured()
        && r.config()["telegram"]["enabled"] != false
        && r.config().value("provider") != "scripted"
    {
        let r = r.clone();
        let _ = std::thread::Builder::new()
            .name("telegram".into())
            .spawn(move || {
                if let Err(e) = run(r) {
                    eprintln!("{}", reports::hide(&e.to_string()))
                }
            });
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        process::Stop,
        project::{Create, Project},
    };
    fn setup() -> Result<(tempfile::TempDir, Bot)> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?
            .override_with(json!({"provider":"scripted","runtime":"native"}));
        Ok((
            d,
            Bot {
                runner: Runner::new(c, Stop::default()),
                started: now(),
                updates: HashMap::new(),
                token: "".into(),
                listing: Default::default(),
            },
        ))
    }
    #[test]
    fn project_numbers_are_bound_to_the_last_list_and_private_owner() -> Result<()> {
        let (_d, mut bot) = setup()?;
        let c = bot.runner.config();
        let code = new_code(&c)?;
        assert!(bot.handle(7, 7, &format!("/pair {code}"), true)?.is_null());
        assert_eq!(status(&c)?["paired"], 0);
        let response = bot.handle(7, 7, &format!("/pair@Arteliq {code}"), false)?;
        assert!(string(&response["text"]).contains("/projects"));
        assert!(string(&bot.handle(7, 7, "/projects", false)?["text"]).contains("пока нет"));
        let a = Project::create(&c, "First project", Create::default())?;
        let id = a.board.add(crate::board::NewTask::work("Verify result"))?;
        a.board
            .update(&id, json!({"status":"blocked","needs_human":true}))?;
        a.set(json!({"status":"waiting_human","blocked_reason":"Choose a colour"}))?;
        assert!(bot.handle(7, 7, "/p 1", false).is_err());
        let listing = bot.handle(7, 7, "/projects", false)?;
        assert!(string(&listing["text"]).contains(&a.slug), "{listing}");
        let _new = Project::create(&c, "Later project", Create::default())?;
        let status = bot.handle(7, 7, "/p 1", false)?;
        assert!(string(&status["text"]).contains("Verify result"));
        assert!(string(&status["text"]).contains("Choose a colour"));
        assert!(bot.handle(7, 7, "/p 2", false).is_err());
        let id2 = a
            .board
            .add(crate::board::NewTask::work("Second question"))?;
        a.board
            .update(&id2, json!({"status":"blocked","needs_human":true}))?;
        assert!(bot.handle(7, 7, "/answer 1 green", false).is_err());
        assert_eq!(a.board.work(&["blocked"])?.len(), 2);
        assert!(bot.handle(7, 9, "/stop 1", false)?.is_null());
        let v = bot.handle(7, 7, "/stop 1", false)?;
        assert!(string(&v["text"]).contains("остановлен"));
        bot.runner.close();
        Ok(())
    }
    #[test]
    fn stale_and_forged_buttons_never_initiate_an_update() -> Result<()> {
        let (_d, mut bot) = setup()?;
        let c = bot.runner.config();
        assert!(pair(&c, 4, 4, &new_code(&c)?)?);
        for (key, age) in [("invalid", 0), ("confirm", 601)] {
            bot.updates.insert(
                4,
                (
                    "confirm".into(),
                    "v99.0.0".into(),
                    Instant::now() - Duration::from_secs(age),
                ),
            );
            assert!(bot.handle(4, 9, "update:confirm", true)?.is_null());
            assert!(bot.updates.contains_key(&4));
            let response = bot.handle(4, 4, &format!("update:{key}"), true)?;
            assert!(string(&response["text"]).contains("устарело"));
            assert!(bot.updates.is_empty());
        }
        assert!(bot.handle(4, 4, "/new x", true)?.is_null());
        assert!(bot.runner.portfolio()?.is_empty());
        bot.runner.close();
        Ok(())
    }
    #[test]
    fn only_the_paired_private_owner_can_act() -> Result<()> {
        let (_d, mut b) = setup()?;
        let c = b.runner.config();
        let code = new_code(&c)?;
        assert!(!pair(&c, -1, 1, &code)?);
        assert!(!pair(&c, 1, 2, &code)?);
        assert!(pair(&c, 1, 1, &code)?);
        assert!(!pair(&c, 2, 2, &code)?);
        for (id, who) in [(-1, 1), (1, 2), (2, 2)] {
            b.handle(id, who, "/new foreign", false)?;
        }
        assert!(b.runner.portfolio()?.is_empty());
        assert!(string(&b.handle(1, 1, "/help", false)?["text"]).contains("/answer"));
        b.handle(1, 1, "/unpair", false)?;
        assert_eq!(status(&c)?["paired"], 0);
        Ok(())
    }
    #[test]
    fn expiry_rate_limit_and_notification_cursor() -> Result<()> {
        let (_d, b) = setup()?;
        let c = b.runner.config();
        let code = new_code(&c)?;
        modify(&c, |d| d["pair"]["expires"] = json!(0))?;
        assert!(!pair(&c, 22, 22, &code)?);
        let code = new_code(&c)?;
        for _ in 0..8 {
            assert!(!pair(&c, 22, 22, "bad")?)
        }
        assert!(!pair(&c, 22, 22, &code)?);
        let p = Project::create(&c, "demo", Create::default())?;
        p.set(json!({"status":"waiting_human","blocked_reason":"Need input"}))?;
        let mut d = state(&c)?;
        let (seen, v) = b.changes(&d)?;
        assert_eq!(v.len(), 1);
        d["notified"] = seen;
        assert!(b.changes(&d)?.1.is_empty());
        Ok(())
    }
}
