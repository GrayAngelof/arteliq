use super::*;
use anyhow::{Context as _, bail};
pub(super) struct Proposal {
    channel: String,
    session: String,
    created: Instant,
    action: Json,
    stamp: String,
}
fn stamp(r: &Runner, s: &str, kind: &str, args: &mut Json) -> Result<String> {
    let p = r.open(s)?;
    let m = p.meta()?;
    let mut data = json!([m["created_at"], m["status"], m["goal"]]);
    if kind == "answer_task" {
        let id = string(&args["task_id"]);
        let tasks = p.board.work(&["blocked"])?;
        let found = tasks
            .iter()
            .filter(|t| flag(&t["needs_human"]) && (id.is_empty() || t["id"] == id))
            .collect::<Vec<_>>();
        ensure!(found.len() == 1, "Уточните, на какую задачу вы отвечаете");
        let t = found[0];
        args["task_id"] = t["id"].clone();
        data = json!([data, t["id"], t["revision"], t["checks_pending"]]);
    }
    if kind.ends_with("result") {
        data = json!([
            data,
            crate::result_run::spec(&p)?,
            m["run_confirmed"],
            read_json(&p.root.join("run.pid")).unwrap_or_default()["launch"]
        ]);
    }
    Ok(sha(data.to_string()))
}
impl Chat {
    pub(super) fn propose(
        &self,
        r: &Runner,
        channel: &str,
        session: &str,
        a: &Json,
        ps: &[Json],
    ) -> Option<Json> {
        let kind = string(&a["type"]);
        let mut args = json!({});
        for key in ["project", "task_id", "text", "goal", "why"] {
            let val = clip(
                string(&a[key]).trim(),
                if matches!(key, "text" | "goal") {
                    2000
                } else {
                    200
                },
            );
            if !val.is_empty() {
                args[key] = json!(val);
            }
        }
        let mut signature = String::new();
        let slug = if kind == "start_goal" {
            ""
        } else {
            let slug = resolve(ps, string(&args["project"]))?;
            args["project"] = json!(slug);
            signature = stamp(r, slug, kind, &mut args).ok()?;
            slug
        };
        let label = match kind {
            "start_goal" if args["goal"].is_string() => {
                format!("Начать проект «{}»", string(&args["goal"]))
            }
            "answer_task" if args["text"].is_string() => format!(
                "Ответить на задачу {} в {slug} — {}",
                string(&args["task_id"]),
                string(&args["text"])
            ),
            "stop_project" => format!("Остановить проект {slug}"),
            "resume_project" => format!("Продолжить проект {slug}"),
            "start_result" => format!("Запустить результат проекта {slug}"),
            "stop_result" => format!("Остановить результат проекта {slug}"),
            _ => return None,
        };
        let id = uid();
        let action = json!({"id":id,"kind":kind,"label":label,"args":args});
        let mut store = self.0.pending.lock().ok()?;
        store.retain(|_, p| p.created.elapsed().as_secs() < 600);
        if store.len() >= 256 {
            return None;
        }
        store.insert(
            id,
            Proposal {
                channel: channel.to_owned(),
                session: session.to_owned(),
                created: Instant::now(),
                action: action.clone(),
                stamp: signature,
            },
        );
        Some(action)
    }
    pub fn confirm(
        &self,
        r: &Runner,
        channel: &str,
        session: &str,
        id: &str,
        who: &str,
    ) -> Result<Json> {
        let proposed = {
            let mut m = self.0.pending.lock().unwrap();
            if m.get(id)
                .is_some_and(|p| p.channel == channel && p.session == session)
            {
                m.remove(id)
            } else {
                None
            }
        };
        let Some(p) = proposed.filter(|p| p.created.elapsed().as_secs() < 600) else {
            return Ok(
                json!({"ok":false,"gone":true,"label":"Предложение уже использовано или устарело"}),
            );
        };
        let kind = string(&p.action["kind"]);
        let out = match apply(r, &p, who) {
            Ok((label, slug)) => {
                json!({"ok":true,"type":kind,"label":label,"ref":facts::reference(&slug)})
            }
            Err(e) => json!({"ok":false,"type":kind,"label":reports::hide(&e.to_string())}),
        };
        remember(&r.config(), channel, "assistant", string(&out["label"]))?;
        Ok(out)
    }
}
fn apply(r: &Runner, p: &Proposal, who: &str) -> Result<(String, String)> {
    let kind = string(&p.action["kind"]);
    let mut a = p.action["args"].clone();
    let mut slug = string(&a["project"]).to_owned();
    if kind != "start_goal" {
        ensure!(
            p.stamp == stamp(r, &slug, kind, &mut a)?,
            "Проект изменился. Запросите действие заново."
        )
    }
    let label = match kind {
        "start_goal" => {
            slug = r.start(string(&a["goal"]), None)?;
            format!("Создан проект {slug}")
        }
        "answer_task" => {
            r.comment(&slug, string(&a["task_id"]), string(&a["text"]), "chat")?;
            format!("Ответ добавлен в {slug}")
        }
        "stop_project" => {
            ensure!(r.stop(&slug, "chat")?, "Проект не выполняется");
            format!("Остановка {slug} запрошена")
        }
        "resume_project" => {
            ensure!(
                r.resume(&slug, "chat", false)?,
                "Не удалось продолжить проект"
            );
            format!("Проект {slug} продолжен")
        }
        "start_result" => {
            let v = r.results.start(&r.open(&slug)?, None)?;
            ensure!(
                !flag(&v["confirm"]),
                "Сначала подтвердите команду запуска на странице проекта"
            );
            ensure!(flag(&v["running"]), "Приложение не запустилось");
            format!("Запущен результат {slug}")
        }
        "stop_result" => {
            ensure!(r.results.stop(&r.open(&slug)?)?, "Приложение не запущено");
            format!("Остановлен результат {slug}")
        }
        _ => bail!("Неизвестное действие"),
    };
    r.open(&slug)?
        .log
        .emit(
            "chat/action",
            json!({"actor":who,"type":kind,"reason":a["why"],"task_id":a["task_id"]}),
        )
        .context("Изменение применено, но не удалось записать его в журнал")?;
    Ok((label, slug))
}
