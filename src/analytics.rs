//! Dashboard aggregates. Reuse immutable snapshots between identical polls.
use crate::{
    Json, Result,
    acceptance::{self, per, ratio, round},
    config::Config,
    project::{self, Project},
    routing,
    util::*,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
type Cache = Mutex<HashMap<PathBuf, (SystemTime, u64, Arc<Vec<Json>>)>>;
static EVENTS: LazyLock<Cache> = LazyLock::new(Default::default);
pub fn events(p: &Project) -> Result<Arc<Vec<Json>>> {
    let path = &p.log.path;
    let Ok(meta) = path.metadata() else {
        return Ok(Arc::new(p.log.all()?));
    };
    let stamp = meta.modified()?;
    if let Ok(cache) = EVENTS.lock()
        && let Some((old, len, data)) = cache.get(path)
        && *old == stamp
        && *len == meta.len()
    {
        return Ok(data.clone());
    }
    let data = Arc::new(p.log.all()?);
    if meta.len() < 16 * 1024 * 1024
        && let Ok(mut cache) = EVENTS.lock()
    {
        if cache.len() >= 32
            || cache.values().map(|v| v.1).sum::<u64>() + meta.len() > 32 * 1024 * 1024
        {
            cache.clear();
        }
        cache.insert(path.to_owned(), (stamp, meta.len(), data.clone()));
    }
    Ok(data)
}
pub fn stage<'a>(meta: &'a Json, tasks: &[Json]) -> &'a str {
    let status = string(&meta["status"]);
    if matches!(status, "running" | "planning") && meta["network_wait"].is_object() {
        return "network_wait";
    }
    if status != "running" {
        return status;
    }
    let v = tasks
        .iter()
        .filter(|t| t["kind"] == "work")
        .collect::<Vec<_>>();
    if v.is_empty() {
        "planning"
    } else if v
        .iter()
        .any(|t| matches!(string(&t["status"]), "running" | "ready" | "todo"))
    {
        "execution"
    } else if v.iter().any(|t| t["status"] == "review") {
        "review"
    } else if v
        .iter()
        .any(|t| t["status"] == "blocked" && flag(&t["needs_human"]))
    {
        "waiting_human"
    } else {
        "audit"
    }
}
pub fn active_agents(events: &[Json], live: bool) -> Vec<Json> {
    if !live {
        return vec![];
    }
    let mut open = HashMap::new();
    for e in events {
        let key = (
            string(&e["actor"]),
            string(&e["task_id"]),
            string(&e["purpose"]),
        );
        match string(&e["kind"]) {
            "agent/start" => {
                let model = string(&e["model"]);
                let rt = e["runtime"].as_str().unwrap_or_else(|| {
                    if model.starts_with("claude-code") {
                        "claude_code"
                    } else if model.starts_with("codex") {
                        "codex"
                    } else {
                        "native"
                    }
                });
                open.insert(key,json!({"actor":e["actor"],"role":e["role"],"task_id":e["task_id"],"purpose":e["purpose"],
                    "runtime":rt,"model":model,"since":e["ts"],"last":"","last_ts":e["ts"]}));
            }
            "agent/end" => {
                open.remove(&key);
            }
            "tool/call" | "llm/error" | "provider/limited" => {
                for a in open.values_mut().filter(|a| {
                    a["actor"] == e["actor"] && (key.1.is_empty() || a["task_id"] == e["task_id"])
                }) {
                    a["last"] = if e["kind"] == "tool/call" {
                        json!(e["tool"].as_str().unwrap_or(string(&e["name"])))
                    } else {
                        json!(format!("ошибка: {}", clip(string(&e["error"]), 160)))
                    };
                    a["last_ts"] = e["ts"].clone();
                }
            }
            _ => {}
        }
    }
    let mut list = open.into_values().collect::<Vec<_>>();
    list.sort_by(|a, b| ts(&a["since"]).total_cmp(&ts(&b["since"])));
    list
}
fn ts(v: &Json) -> f64 {
    v.as_f64().unwrap_or_default()
}
pub fn timelines(events: &[Json]) -> Json {
    let mut map = BTreeMap::<&str, Vec<Json>>::new();
    for e in events {
        let entry = match string(&e["kind"]) {
            "board/task_created" => json!({"ts":e["ts"],"to":"todo","actor":e["created_by"]}),
            "board/task_moved" => {
                json!({"ts":e["ts"],"frm":e["frm"],"to":e["to"],"actor":e["actor"]})
            }
            _ => continue,
        };
        map.entry(string(&e["task_id"])).or_default().push(entry)
    }
    json!(map)
}
pub fn project_status(s: &str) -> &str {
    match s {
        "done" => "цель достигнута",
        "running" => "в работе",
        "waiting_human" => "ждёт человека",
        "stopped" => "остановлен",
        "error" => "ошибка",
        "paused_budget" => "бюджет исчерпан",
        "needs_review" => "нужна проверка",
        "network_wait" => "нет сети / прокси недоступен, жду",
        _ => s,
    }
}
pub fn task_status(s: &str) -> &str {
    match s {
        "todo" => "ожидает",
        "ready" => "готова к работе",
        "running" => "в работе",
        "review" => "на ревью",
        "done" => "принята",
        "blocked" => "заблокирована",
        "cancelled" => "отменена",
        _ => s,
    }
}
fn purpose(s: &str) -> &str {
    match s {
        "plan" => "план",
        "work" => "задача",
        "review" => "ревью",
        "audit" => "аудит цели",
        "test" => "тесты",
        "refine" => "улучшение харнесса",
        "librarian" | "skill_review" => "навыки",
        _ => s,
    }
}
fn run_status(s: &str) -> &str {
    match s {
        "terminal" => "готово",
        "stalled" => "завис",
        "error" => "ошибка",
        "turn_limit" | "max_turns" => "лимит ходов",
        "budget" => "бюджет",
        "stopped" => "остановлен",
        "refused" => "отказ модели",
        _ => s,
    }
}
pub fn summary(e: &Json) -> String {
    let status = string(&e["status"]);
    let actor = string(&e["actor"]);
    match string(&e["kind"]) {
        "tool/call" => format!("{actor}: {}", string(&e["tool"])),
        "board/task_moved" => format!(
            "задача {} → {}",
            task_status(string(&e["frm"])),
            task_status(string(&e["to"]))
        ),
        "review/verdict" => format!(
            "ревью: {}",
            if flag(&e["passed"]) {
                "принято"
            } else {
                "отклонено"
            }
        ),
        "audit/verdict" => format!(
            "аудит: {}",
            if flag(&e["complete"]) {
                "цель достигнута"
            } else {
                "не готово"
            }
        ),
        "board/comment" => format!("{}: {}", string(&e["author"]), clip(string(&e["body"]), 80)),
        "agent/end" => format!(
            "{actor}: {} — {}",
            purpose(string(&e["purpose"])),
            run_status(status)
        ),
        "manager/finished" => format!("работа завершена: {}", project_status(status)),
        "project/status" => format!("статус: {}", project_status(status)),
        "run/finished" => format!("запуск #{}: {}", e["run_id"], run_status(status)),
        "skills/reviewed" => "обновлена библиотека навыков".into(),
        "harness/refined" | "harness/edited" => "обновлены инструкции проекта".into(),
        k => k.into(),
    }
}
pub fn question(comments: &[Json]) -> (&str, Json) {
    for c in comments.iter().rev() {
        if c["author"] == "human" {
            break;
        }
        let body = string(&c["body"]).trim();
        if let Some(reason) = body.strip_prefix("BLOCKED:") {
            return (
                reason
                    .split("\nEvidence:")
                    .next()
                    .unwrap_or_default()
                    .trim(),
                c["id"].clone(),
            );
        }
        if c["author"] == "manager"
            && [
                "Нужна настройка",
                "Перепланирование",
                "Менеджер передал",
                "Подтвердите замену проверки",
                "После ",
                "Требуется настройка",
            ]
            .iter()
            .any(|s| body.starts_with(s))
        {
            return (body, c["id"].clone());
        }
    }
    ("", Json::Null)
}
/// Prefer observations over the configuration of the machine viewing the project.
fn actual_model(all: &[Json], name: &str) -> Option<String> {
    let mut seen = std::collections::BTreeSet::new();
    for e in all.iter().filter(|e| {
        e["kind"] == "agent/end"
            && e["actor"] == name
            && matches!(string(&e["role"]), "worker" | "tester")
    }) {
        let model = string(&e["model"]);
        let prefix = match string(&e["runtime"]) {
            "codex" => "codex:",
            "claude_code" => "claude-code:",
            _ => "",
        };
        if !model.is_empty() {
            seen.insert(if model.starts_with(prefix) {
                model.to_owned()
            } else {
                format!("{prefix}{model}")
            });
        }
    }
    (!seen.is_empty()).then(|| seen.into_iter().collect::<Vec<_>>().join(", "))
}
fn known_cost<'a>(recorded: f64, jobs: impl Iterator<Item = &'a Json>) -> Option<f64> {
    let mut seen = false;
    for e in jobs {
        if e["kind"] != "agent/end" {
            continue;
        }
        seen = true;
        if !flag(&e["synthetic"])
            && e["model"] != "scripted"
            && (flag(&e["usage_missing"])
                || e["usd_known"] == false
                || (!flag(&e["usd_known"])
                    && ts(&e["cost_usd"]) <= 0.
                    && ts(&e["usage"]["cost_usd"]) <= 0.))
        {
            return None;
        }
    }
    (seen || recorded > 0.).then(|| round(recorded, 4))
}
pub fn efficiency(cfg: &Config, meta: &Json, tasks: &[Json], events: &[Json]) -> Json {
    let first = events.first().and_then(|e| e["ts"].as_f64());
    let limited = events
        .iter()
        .find(|e| e["kind"] == "provider/limited")
        .and_then(|e| e["ts"].as_f64());
    let end = limited
        .or_else(|| events.last()?.get("ts")?.as_f64())
        .unwrap_or_default();
    let degraded = events
        .iter()
        .filter(|e| e["kind"] == "tier/usage" && flag(&e["degraded"]))
        .count();
    let replans = events
        .iter()
        .filter(|e| e["kind"] == "agent/start" && e["purpose"] == "replan")
        .count();
    let count = tasks.iter().filter(|t| t["kind"] != "goal").count();
    let metrics = acceptance::measure(events, tasks, meta);
    let mut tokens = json!({});
    let mut calls = json!({});
    let mut total = 0u64;
    for &k in routing::TIERS {
        let n = number(&meta["tiers"][format!("{k}_tokens")]);
        tokens[k] = json!(n);
        calls[k] = json!(number(&meta["tiers"][format!("{k}_calls")]));
        total = total.saturating_add(n);
    }
    json!({"tokens":tokens,"calls":calls,"expensive_share":metrics["expensive_token_share"],"expensive_call_share":metrics["expensive_call_share"],
        "expensive_budget":cfg["tiers"]["expensive_budget_tokens"],"degraded_runs":degraded,
        "tokens_per_done":per(total,number(&metrics["tasks_done"])),"escalation_rate":ratio(replans as u64,count as u64),
        "success_rate":metrics["success_rate"],"hours_to_limit":first.map(|f|round((end-f)/3600.,2)),"hit_limit":limited.is_some()})
}

fn worker_rows(p: &Project, work: &[&Json], all: &[Json], runs: &[Json]) -> Result<Vec<Json>> {
    let cfg = &p.config;
    let script = cfg.value("provider") == "scripted";
    let mut workers = vec![];
    let mut rejected = HashMap::new();
    for e in all
        .iter()
        .filter(|e| e["kind"] == "review/verdict" && !flag(&e["passed"]))
    {
        *rejected.entry(string(&e["task_id"])).or_insert(0_u64) += 1;
    }
    let persons = p.personas()?;
    for w in persons {
        let mine = work
            .iter()
            .filter(|t| t["assignee"] == w.name)
            .collect::<Vec<_>>();
        let jobs = runs
            .iter()
            .filter(|r| r["worker"] == w.name)
            .collect::<Vec<_>>();
        let rejections = |t: &Json| rejected.get(string(&t["id"])).copied().unwrap_or(0);
        let accepted = mine
            .iter()
            .filter(|t| t["status"] == "done")
            .collect::<Vec<_>>();
        let first = accepted
            .iter()
            .filter(|t| {
                rejections(t) == 0 && jobs.iter().filter(|r| r["task_id"] == t["id"]).count() == 1
            })
            .count();
        let sum = |k: &str| {
            jobs.iter()
                .map(|r| number(&r[k]))
                .fold(0_u64, u64::saturating_add)
        };
        let input = sum("tokens_in");
        let output = sum("tokens_out");
        let recorded = jobs.iter().map(|r| ts(&r["cost_usd"])).sum::<f64>();
        let model = actual_model(all, &w.name).unwrap_or_else(|| {
            if !jobs.is_empty() {
                "unknown".into()
            } else if script {
                "scripted".into()
            } else {
                w.model.unwrap_or_else(|| {
                    cfg["models"]["worker"]
                        .as_str()
                        .unwrap_or("auto")
                        .to_owned()
                })
            }
        });
        let usd = known_cost(
            recorded,
            all.iter().filter(|e| {
                e["actor"] == w.name && matches!(string(&e["role"]), "worker" | "tester")
            }),
        );
        let busy = mine
            .iter()
            .find(|t| t["status"] == "running")
            .map(|t| &t["title"]);
        workers.push(json!({"name":w.name,"role":w.role,"model":model,"tasks":mine.len(),"done":accepted.len(),"first_pass":first,
          "rejections":mine.iter().map(|t|rejections(t)).sum::<u64>(),"runs":jobs.len(),
          "stalls":jobs.iter().filter(|r|matches!(string(&r["status"]),"stalled"|"turn_limit"|"max_turns"|"error"|"refused")).count(),
          "blocked":jobs.iter().filter(|r|r["status"]=="blocked").count(),"tokens_in":input,"tokens_out":output,
          "cost_usd":usd,"busy_on":busy}));
    }
    Ok(workers)
}
fn attention(p: &Project, work: &[&Json], meta: &Json) -> Result<Vec<Json>> {
    let mut rows = vec![];
    for t in work.iter().filter(|t| t["status"] == "blocked") {
        let ask = flag(&t["needs_human"]);
        let comments = if ask {
            p.board.comments(string(&t["id"]))?
        } else {
            vec![]
        };
        let (prompt, asked) = question(&comments);
        rows.push(json!({"task_id":t["id"],"title":t["title"],"reason":if ask{"нужен человек"}else{"заблокирована"},"assignee":t["assignee"],"question":prompt,"asked":asked}));
    }
    for (k, title) in [
        ("network_wait", "Нет сети"),
        ("proxy_down", "Прокси недоступен"),
    ] {
        let data = &meta[k];
        if data.is_object() && (k != "network_wait" || flag(&data["escalated"])) {
            let reason = clip(string(&data["reason"]), 120);
            let advice = if k == "network_wait" {
                "Проверьте подключение. Проект продолжится автоматически."
            } else {
                "Запустите локальный прокси или уберите его из окружения."
            };
            rows.push(json!({"kind":"network_wait","task_id":"","title":title,"reason":"нужно внимание владельца","assignee":"","since":data["since"],"question":format!("{reason}. {advice}")}));
        }
    }
    Ok(rows)
}
pub fn stats(p: &Project, live: bool) -> Result<Json> {
    let m = p.meta()?;
    let tasks = p.board.list()?;
    let all = events(p)?;
    let work = tasks
        .iter()
        .filter(|t| t["kind"] == "work" && t["status"] != "cancelled")
        .collect::<Vec<_>>();
    let mut counts = json!({"done":0});
    for t in &work {
        let k = string(&t["status"]);
        counts[k] = json!(number(&counts[k]) + 1);
    }
    let done = number(&counts["done"]);
    let workers = worker_rows(p, &work, &all, &p.board.runs()?)?;
    let last = all
        .iter()
        .rev()
        .find(|e| {
            !matches!(
                string(&e["kind"]),
                "llm/response"
                    | "tool/result"
                    | "agent/start"
                    | "manager/job_started"
                    | "manager/job_finished"
            )
        })
        .map(|e| json!({"ts":e["ts"],"text":summary(e)}));
    let updated = p
        .log
        .path
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64())
        .unwrap_or(ts(&m["created_at"]));
    let u = &m["usage"];
    let input = number(&u["input_tokens"]);
    let output = number(&u["output_tokens"]);
    let cap = p.config.budget("max_total_tokens");
    let budget=(cap!=0).then(||{
        let used=input.saturating_add(output);
        let frac=used as f64/cap as f64;
        json!({"used":used,"cap":cap,"fraction":round(frac,3),"alert":if frac>=1.{Some("exhausted")}else if frac>=0.8{Some("warning")}else{None}})
    });
    Ok(
        json!({"slug":p.slug,"name":m["name"],"goal":m["goal"],"status":m["status"],"stage":stage(&m,&tasks),"live":live,
        "created_at":m["created_at"],"updated_at":updated,"tasks_total":work.len(),"tasks_done":done,"counts":counts,
        "progress":ratio(done,work.len() as u64).unwrap_or_default(),"audit_rounds":number(&m["audit_rounds"]),
        "usage":u,"cost_usd":known_cost(ts(&u["cost_usd"]),all.iter()),"workers":workers,
        "active_workers":workers.iter().filter(|w|!string(&w["busy_on"]).is_empty()).count(),"attention":attention(p,&work,&m)?,
        "last_event":last,"budget":budget,"efficiency":efficiency(&p.config,&m,&tasks,&all)}),
    )
}
pub fn portfolio(cfg: &Config, live: &HashSet<String>) -> Result<Vec<Json>> {
    let mut rows = vec![];
    for item in project::list(cfg)? {
        let id = string(&item["slug"]);
        let result = Project::open(cfg, id)
            .and_then(|p| stats(&p, live.contains(id) || project::owner(&p.root)?.is_some()));
        rows.push(result.unwrap_or_else(|e|json!({"slug":id,"name":id,"status":"error","stage":"error","error":crate::events::redact(&e.to_string()),"progress":0,"tasks_total":0,"tasks_done":0,"workers":[],"attention":[],"updated_at":now()})));
    }
    rows.sort_by(|a, b| {
        flag(&b["live"])
            .cmp(&flag(&a["live"]))
            .then_with(|| ts(&b["updated_at"]).total_cmp(&ts(&a["updated_at"])))
    });
    Ok(rows)
}

#[derive(Default)]
struct Group<'a> {
    projects: HashSet<&'a str>,
    workers: u64,
    tasks: u64,
    done: u64,
    first: u64,
    rejections: u64,
    stalls: u64,
    runs: u64,
    tokens: u64,
    cost: f64,
    unknown: bool,
}
impl<'a> Group<'a> {
    fn add(&mut self, project: &'a str, w: &Json) {
        self.projects.insert(project);
        self.workers += 1;
        self.tasks += number(&w["tasks"]);
        self.done += number(&w["done"]);
        self.first += number(&w["first_pass"]);
        self.rejections += number(&w["rejections"]);
        self.stalls += number(&w["stalls"]);
        self.runs += number(&w["runs"]);
        self.tokens = self
            .tokens
            .saturating_add(number(&w["tokens_in"]))
            .saturating_add(number(&w["tokens_out"]));
        if let Some(n) = w["cost_usd"].as_f64() {
            self.cost += n
        } else {
            self.unknown = true
        }
    }
    fn rows(d: BTreeMap<String, Self>) -> Vec<Json> {
        let mut rows=d.into_iter().map(|(k,g)|json!({"key":k,"workers":g.workers,"projects":g.projects.len(),"tasks":g.tasks,"done":g.done,"first_pass_rate":ratio(g.first,g.done),"rejections":g.rejections,
        "stall_rate":ratio(g.stalls,g.runs),"tokens_per_done":per(g.tokens,g.done),"cost_per_done":(g.done>0&&!g.unknown).then(||round(g.cost/g.done as f64,4))})).collect::<Vec<_>>();
        rows.sort_by(|a, b| number(&b["done"]).cmp(&number(&a["done"])));
        rows
    }
}
pub fn agents(projects: &[Json]) -> Json {
    let (mut models, mut roles) = (
        BTreeMap::<String, Group>::new(),
        BTreeMap::<String, Group>::new(),
    );
    let (mut rows, mut eff) = (vec![], vec![]);
    for p in projects {
        let id = string(&p["slug"]);
        for w in array(&p["workers"]) {
            let role = w["role"]
                .as_str()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or("—")
                .trim()
                .to_lowercase();
            models
                .entry(string(&w["model"]).into())
                .or_default()
                .add(id, w);
            roles.entry(role).or_default().add(id, w);
            let mut detail = w.clone();
            merge(&mut detail, json!({"project":id,"project_name":p["name"]}));
            rows.push(detail);
        }
        if p["efficiency"].is_object() {
            let mut data = json!({"project":id,"name":p["name"]});
            merge(&mut data, p["efficiency"].clone());
            eff.push(data)
        }
    }
    rows.sort_by(|a, b| {
        number(&b["done"])
            .cmp(&number(&a["done"]))
            .then_with(|| string(&a["project"]).cmp(string(&b["project"])))
    });
    json!({"by_model":Group::rows(models),"by_role":Group::rows(roles),"workers":rows,"efficiency":eff})
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn late_costs_and_verdicts_survive_large_journals() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = Config::at(dir.path().to_owned(), None)?;
        let p = Project::create(&cfg, "Long", Default::default())?;
        let initial = events(&p)?;
        assert!(Arc::ptr_eq(&initial, &events(&p)?));
        let mut f =
            std::io::BufWriter::new(std::fs::OpenOptions::new().append(true).open(&p.log.path)?);
        for i in 2..=10001 {
            writeln!(f, r#"{{"seq":{i},"kind":"tool/call","ts":{i}}}"#)?;
        }
        f.flush()?;
        p.log.emit("agent/end",json!({"runtime":"codex","role":"worker","actor":"N","model":"testmodel","usage":{"input_tokens":98,"output_tokens":2}}))?;
        p.log
            .emit("acceptance/verdict", json!({"complete":false}))?;
        let read = events(&p)?;
        assert_eq!(read.len(), 10003);
        assert_eq!(actual_model(&read, "N").as_deref(), Some("codex:testmodel"));
        let m = acceptance::measure(&read, &[], &json!({"usage":{"cost_usd":0.}}));
        assert_eq!(m["tokens_total"], 100);
        assert_eq!(m["verdict"]["complete"], false);
        assert!(m["cost_usd"].is_null());
        assert!(stats(&p, false)?["cost_usd"].is_null());
        Ok(())
    }
    #[test]
    fn older_answers_do_not_hide_new_owner_requests() {
        let mut c =
            vec![json!({"id":1,"author":"W","body":"BLOCKED: Need input\nEvidence:\nlarge"})];
        assert_eq!(question(&c), ("Need input", json!(1)));
        c.push(json!({"id":2,"author":"human","body":"ok"}));
        assert_eq!(question(&c).0, "");
        c.push(json!({"id":3,"author":"manager","body":"Подтвердите замену проверки"}));
        assert_eq!(question(&c).1, 3);
    }
    #[test]
    fn mixed_billing_is_not_a_total() {
        let mut charges = [
            json!({"kind":"agent/end","runtime":"claude_code","usd_known":true,"cost_usd":1.2}),
            json!({"kind":"agent/end","runtime":"codex","cost_usd":0.}),
        ];
        assert_eq!(known_cost(1.2, charges.iter()), None);
        charges[1]["usd_known"] = json!(true);
        assert_eq!(known_cost(1.2, charges.iter()), Some(1.2));
    }
    #[test]
    fn grouped_unknown_costs_and_empty_rates() {
        let stats = agents(&[
            json!({"slug":"q","workers":[{"name":"A","model":"x","role":"Lead","tasks":2,"done":1,"first_pass":1,"runs":3,"stalls":1,"cost_usd":0.5},{"name":"B","model":"x","role":"lead","tasks":0,"runs":0,"cost_usd":null}]}),
        ]);
        let g = &stats["by_role"][0];
        assert_eq!(g["projects"], 1);
        assert_eq!(g["workers"], 2);
        assert_eq!(g["first_pass_rate"], 1.0);
        assert_eq!(g["stall_rate"], 0.333);
        assert!(g["cost_per_done"].is_null());
    }
    #[test]
    fn active_requires_both_open_event_and_live_owner() {
        let mut v = vec![
            json!({"ts":10,"kind":"agent/start","actor":"A","purpose":"work","task_id":"t","model":"codex:abc"}),
            json!({"ts":11,"kind":"tool/call","actor":"A","task_id":"t","tool":"grep"}),
        ];
        assert_eq!(active_agents(&v, true)[0]["last"], "grep");
        assert!(active_agents(&v, false).is_empty());
        v.push(json!({"kind":"agent/end","actor":"A","task_id":"t","purpose":"work"}));
        assert!(active_agents(&v, true).is_empty());
    }
}
