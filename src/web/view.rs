//! Dashboard view models and optional Russian labels. Persisted events and
//! comments from people always retain their original wording.
use crate::{Json, Result, analytics, project::Project, runner::Runner, tools::Grants, util::*};
use serde_json::json;
use std::{collections::HashMap, sync::LazyLock};
static LABELS: LazyLock<Json> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../data/ru.json")).expect("Bundled labels")
});
pub fn role(name: &str) -> &str {
    LABELS["roles"][name.trim().to_lowercase()]
        .as_str()
        .unwrap_or(name)
}
pub fn translate(text: &str) -> String {
    let phrase = |s: &str| LABELS["phrases"][s].as_str().unwrap_or(s).to_owned();
    for (prefix, ru) in [
        (
            "ACCEPTED (not merged yet): ",
            "Принято ревьюером, ожидает слияния. ",
        ),
        ("ACCEPTED: ", "Принято ревьюером. "),
        ("REJECTED: ", "Ревьюер вернул на доработку. "),
        ("GOAL MET: ", "Аудитор подтвердил достижение цели. "),
        ("BLOCKED: ", "Исполнитель остановился. "),
    ] {
        if let Some(rest) = text.strip_prefix(prefix) {
            return format!("{ru}{}", phrase(rest));
        }
    }
    phrase(text)
        .replace("reviewer ACCEPTED", "ревьюер принял")
        .replace("reviewer REJECTED", "ревьюер отклонил")
        .replace("auditor GOAL MET", "аудитор подтвердил выполнение")
        .replace("auditor GOAL NOT MET", "аудитор нашёл недочёты")
}
fn text(q: &mut Json) {
    if let Some(s) = q.as_str() {
        *q = json!(translate(s));
    }
}
fn roles(rows: &mut Json) {
    if let Some(rows) = rows.as_array_mut() {
        for w in rows {
            if let Some(r) = w["role"].as_str() {
                w["role"] = json!(role(r));
            }
        }
    }
}
pub fn localize(stats: &mut Json) {
    roles(&mut stats["workers"]);
    if let Some(items) = stats["attention"].as_array_mut() {
        for item in items {
            for k in ["title", "question", "reason"] {
                if item[k].is_string() {
                    text(&mut item[k]);
                }
            }
        }
    }
    if stats["last_event"].is_object() {
        text(&mut stats["last_event"]["text"]);
    }
}
fn task(t: &mut Json) {
    for k in ["title", "result"] {
        text(&mut t[k])
    }
    if let Some(comments) = t["comments"].as_array_mut() {
        for c in comments.iter_mut().filter(|c| c["author"] != "human") {
            text(&mut c["body"]);
            c["author"] = json!(role(string(&c["author"])));
        }
    }
    if let Some(timeline) = t["timeline"].as_array_mut() {
        for step in timeline {
            if let Some(r) = step["actor"].as_str() {
                step["actor"] = json!(role(r));
            }
        }
    }
}
pub fn happenings(events: &[Json], tasks: &[Json], limit: usize) -> Vec<Json> {
    let tasks = tasks
        .iter()
        .map(|t| (string(&t["id"]), t))
        .collect::<HashMap<_, _>>();
    let mut rows = vec![];
    for e in events.iter().rev() {
        if rows.len() >= limit {
            break;
        }
        let id = string(&e["task_id"]);
        let t = tasks.get(id).copied().unwrap_or(&Json::Null);
        let title = format!("«{}»", t["title"].as_str().unwrap_or("задача"));
        let name = t["assignee"]
            .as_str()
            .unwrap_or_else(|| role(string(&e["actor"])));
        let (message, tone) = match string(&e["kind"]) {
            "board/task_moved" => match string(&e["to"]) {
                "running" => (format!("{name} приступает к задаче {title}"), "info"),
                "review" => (format!("{name} отправляет {title} на проверку"), "info"),
                "blocked" if flag(&t["needs_human"]) => {
                    (format!("Нужен ваш ответ по задаче {title}"), "bad")
                }
                "blocked" => (format!("Задача {title} заблокирована"), "bad"),
                _ => continue,
            },
            "review/verdict" if flag(&e["passed"]) => (format!("Ревьюер принял {title}"), "ok"),
            "review/verdict" => (format!("Ревьюер вернул {title} на доработку"), "bad"),
            "audit/verdict" if flag(&e["complete"]) => {
                ("Аудитор подтвердил выполнение цели".into(), "ok")
            }
            "audit/verdict" => ("Аудитор добавил задачи для доработки".into(), "info"),
            "board/comment" if e["author"] == "human" => {
                (format!("Вы ответили по задаче {title}"), "info")
            }
            "owner/stop" => ("Вы поставили проект на паузу".into(), "info"),
            "owner/resume" => ("Проект продолжен".into(), "info"),
            "project/status" if e["status"] == "done" => ("Проект завершён".into(), "ok"),
            _ => continue,
        };
        if rows.last().is_none_or(|r: &Json| r["text"] != message) {
            rows.push(json!({"ts":e["ts"],"text":message,"tone":tone,"task_id":e["task_id"]}));
        }
    }
    rows.reverse();
    rows
}
pub fn project(p: &Project, r: &Runner, user: bool, remote: bool) -> Result<Json> {
    let live = r.live(&p.slug)?;
    let is_live = flag(&live["live"]);
    let mut snap = p.board.snapshot()?;
    let mut workers = vec![];
    for w in p.personas()? {
        let mine = array(&snap["tasks"])
            .iter()
            .filter(|t| t["assignee"] == w.name)
            .collect::<Vec<_>>();
        let running = mine
            .iter()
            .find(|t| t["status"] == "running")
            .map(|t| &t["id"]);
        workers.push(json!({"name":w.name,"role":w.role,"files":p.worker_files(&w.name)?,"current":running,"done":mine.iter().filter(|t|t["status"]=="done").count(),"skills":w.skills}));
    }
    let events = analytics::events(p)?;
    let timeline = analytics::timelines(&events);
    let mut risks = HashMap::new();
    for e in events.iter().filter(|e| e["kind"] == "guardian/assessed") {
        risks.insert(string(&e["task_id"]), e);
    }
    if let Some(tasks) = snap["tasks"].as_array_mut() {
        for t in tasks {
            let id = string(&t["id"]).to_owned();
            t["timeline"] = json!(array(&timeline[&id]));
            if let Some(r) = risks.get(id.as_str()) {
                merge(
                    t,
                    json!({"risk":r["risk"],"risk_score":r["score"],"risk_reason":r["reason"]}),
                );
            }
            if user {
                task(t)
            }
        }
    }
    let mut problems = events
        .iter()
        .rev()
        .filter(|e| {
            matches!(
                string(&e["kind"]),
                "llm/error"
                    | "manager/escalated"
                    | "manager/provider_switch"
                    | "manager/provider_limit"
                    | "provider/limited"
            )
        })
        .take(5)
        .collect::<Vec<_>>();
    problems.reverse();
    let mut stats = analytics::stats(p, is_live)?;
    let mut workers = json!(workers);
    let mut active = json!(analytics::active_agents(&events, is_live));
    if user {
        roles(&mut workers);
        roles(&mut active);
        localize(&mut stats);
    }
    let g = Grants::new(p, "worker", &p.shared, &p.shared)?;
    let mut view = json!({"slug":p.slug,"meta":p.meta()?,"board":snap,"workers":workers,"stats":stats,
        "grants":{"read":g.read,"write":g.write,"refs":p.refs},"happenings":happenings(&events,array(&snap["tasks"]),7),
        "active":active,"stage":stats["stage"],"recent_problems":problems,"notes":p.notes(),"remote":remote,"seq":events.last().map_or(0,|v|number(&v["seq"]))});
    merge(&mut view, live);
    Ok(view)
}
