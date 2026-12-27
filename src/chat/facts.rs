//! Size-bounded, read-only facts for both the assistant and the offline view.
use crate::{
    Json, Result, analytics,
    config::Config,
    project::{self, Project},
    result_run, routing,
    util::*,
};
use anyhow::{Context, bail};
use serde_json::json;

pub fn summary(row: &Json) -> Json {
    let notes=array(&row["attention"]).iter().take(5).map(|a|json!({"task_id":a["task_id"],"title":clip(string(&a["title"]),100),"reason":clip(string(&a["reason"]),180)})).collect::<Vec<_>>();
    let u = &row["usage"];
    json!({"slug":row["slug"],"name":clip(string(&row["name"]),80),"goal":clip(string(&row["goal"]),160),
        "status":row["status"],"stage":row["stage"],"live":row["live"],"done":row["tasks_done"],"total":row["tasks_total"],
        "attention":notes,"last":clip(string(&row["last_event"]["text"]),120),"updated_at":row["updated_at"],
        "cost_usd":row["cost_usd"],"tokens":number(&u["input_tokens"])+number(&u["output_tokens"]),"cached":number(&u["cached"])})
}
pub fn summaries(c: &Config) -> Result<Vec<Json>> {
    Ok(analytics::portfolio(c, &Default::default())?
        .iter()
        .map(summary)
        .collect())
}
pub fn resolve<'a>(ps: &'a [Json], name: &str) -> Option<&'a str> {
    let s = name.trim().to_lowercase();
    if s.is_empty() {
        return None;
    }
    for key in ["slug", "name", "prefix"] {
        let mut hits = ps.iter().filter(|p| {
            if key == "prefix" {
                string(&p["slug"]).to_lowercase().starts_with(&s)
            } else {
                string(&p[key]).to_lowercase() == s
            }
        });
        if let Some(p) = hits.next()
            && hits.next().is_none()
        {
            return p["slug"].as_str();
        }
    }
    None
}
pub fn spend(c: &Config, ps: &[Json]) -> Json {
    let mine = super::usage(c);
    let records=ps.iter().filter(|p|number(&p["tokens"])>0||p["cost_usd"].as_f64().unwrap_or_default()>0.).map(|p|json!({"slug":p["slug"],"tokens":p["tokens"],"cached":p["cached"],"usd":p["cost_usd"]})).collect::<Vec<_>>();
    let known = records
        .iter()
        .filter_map(|v| v["usd"].as_f64())
        .sum::<f64>()
        + mine["usd"].as_f64().unwrap_or(0.);
    let complete = records.iter().all(|p| p["usd"].is_number()) && number(&mine["unpriced"]) == 0;
    json!({"total_usd":complete.then_some(known),"known_usd":known,
        "tokens":records.iter().map(|v|number(&v["tokens"])).sum::<u64>()+number(&mine["tokens"]),
        "cached":records.iter().map(|v|number(&v["cached"])).sum::<u64>()+number(&mine["cached"]),
        "concierge":mine,"by_project":records,"limited_runtimes":routing::limits(c)})
}
pub fn tool(c: &Config, name: &str, a: &Json) -> Result<Json> {
    if name == "portfolio" {
        let mut list = summaries(c)?;
        list.truncate(30);
        return Ok(json!(list));
    }
    if name == "spend" {
        return Ok(spend(c, &summaries(c)?));
    }
    let p = Project::open(c, string(&a["slug"]))?;
    match name {
        "result_status" => result_run::status(&p),
        "project_brief" => {
            let m = p.meta()?;
            let mut row = summary(&analytics::stats(&p, project::owner(&p.root)?.is_some())?);
            row["blocked_reason"] = json!(clip(string(&m["blocked_reason"]), 400));
            row["tasks"]=json!(p.board.list()?.iter().take(40).map(|t|json!({"id":t["id"],"title":clip(string(&t["title"]),100),"status":t["status"],"assignee":t["assignee"]})).collect::<Vec<_>>());
            Ok(row)
        }
        "task_lookup" => {
            let id = a["task_id"].as_str().context("Expected task id")?;
            let mut t = p.board.get(id)?;
            t["comments"] = json!(
                p.board
                    .comments(id)?
                    .iter()
                    .rev()
                    .take(5)
                    .map(|v| json!({"author":v["author"],"body":clip(string(&v["body"]),450)}))
                    .collect::<Vec<_>>()
            );
            Ok(t)
        }
        _ => bail!("Unknown query"),
    }
}
pub fn reference(slug: &str) -> Json {
    json!({"slug":slug,"type":"project","label":slug,"id":""})
}
fn line(p: &Json) -> String {
    let mut text = format!(
        "{} — {}, {}/{}",
        string(&p["slug"]),
        analytics::project_status(string(&p["status"])),
        number(&p["done"]),
        number(&p["total"])
    );
    if let Some(note) = array(&p["attention"]).first() {
        text.push_str(&format!(
            ". {}",
            note["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| string(&note["title"]))
        ))
    }
    text
}
pub fn fallback(c: &Config, msg: &str, ps: &[Json]) -> Json {
    let low = msg.to_lowercase();
    let contains = |terms: &[&str]| terms.iter().any(|t| low.contains(t));
    let mut refs = vec![];
    let reply = if contains(&[
        "расход",
        "потрач",
        "стоим",
        "токен",
        "сколько денег",
        "spend",
        "cost",
    ]) {
        let v = spend(c, ps);
        let usd = v["total_usd"]
            .as_f64()
            .map(|f| format!("{f:.4} USD"))
            .unwrap_or_else(|| "полная стоимость неизвестна".into());
        format!(
            "Проекты и чат израсходовали {} токенов. Из кеша прочитано ещё {}. Денежная оценка — {usd}.",
            number(&v["tokens"]),
            number(&v["cached"])
        )
    } else if ps.is_empty() {
        "Пока нет проектов. Создайте проект и укажите цель.".to_owned()
    } else {
        let wait = contains(&[
            "ждёт",
            "ждет",
            "ждут",
            "вниман",
            "застр",
            "заблок",
            "ответ",
            "blocked",
            "waiting",
        ]);
        let mentions = ps
            .iter()
            .filter(|p| {
                ["slug", "name"].iter().any(|k| {
                    let v = string(&p[*k]).to_lowercase();
                    v.chars().count() > 1 && low.contains(&v)
                })
            })
            .collect::<Vec<_>>();
        let mut lines = vec![];
        let chosen = if !mentions.is_empty() {
            mentions
        } else {
            ps.iter()
                .filter(|p| {
                    !wait || !array(&p["attention"]).is_empty() || p["status"] == "waiting_human"
                })
                .collect()
        };
        for p in chosen.iter().take(12) {
            refs.push(reference(string(&p["slug"])));
            lines.push(line(p));
            if chosen.len() == 1 && !string(&p["last"]).is_empty() {
                lines.push(string(&p["last"]).to_owned());
            }
        }
        if lines.is_empty() {
            "Сейчас ни один проект не ждёт ответа.".into()
        } else {
            lines.join("\n")
        }
    };
    json!({"reply":reply,"refs":refs,"actions":[]})
}
