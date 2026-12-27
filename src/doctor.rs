//! Local diagnoses remain available without a model or a network connection.
use crate::{
    Json, Result,
    agent::{Engine, Invocation},
    analytics,
    config::Config,
    journal,
    process::Stop,
    project::{Create, Project},
    reports, routing,
    tools::Context,
    util::*,
};
use anyhow::{Context as _, ensure};
use regex::Regex;
use serde_json::json;
use std::sync::{Arc, LazyLock, Mutex};
type Rule = (Regex, &'static str, &'static str, &'static str);
static HINTS: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    [
    (r"bwrap: .*(uid map|loopback|RTM_NEWADDR|operation not permitted|permission denied)|setting up uid map|isolation unavailable","Системная политика препятствует запуску изолированной среды.","owner","Проверьте состояние изоляции командой arteliq providers. Проверьте разрешения bubblewrap и правила AppArmor для него."),
    (r"(llama-server|embedding server).*(не ответил|завершился|exited|timed out|not installed)","Локальный сервер поиска не запустился.","owner","Посмотрите последние строки файла tools/models/llama-server.log в каталоге Arteliq. Повторите arteliq providers test-search."),
    (r"usage limit|session limit|rate limit|hit your .*limit|\b429\b|исчерпан лимит","Провайдер ограничил число запросов.","provider","Проверьте время сброса в arteliq providers. Если доступен другой исполнитель, выберите его для этой роли."),
    (r"no terminal tool|without a terminal tool|did not call.*terminal|terminal tool missing|mcp.*unavailable","Агент не вызвал обязательный инструмент завершения.","artel","Проверьте в журнале агента доступность инструментов Arteliq через MCP и последнюю ошибку вызова."),
    (r"not logged in|не подключ|login required|unauthorized|invalid api key|\b401\b","У исполнителя нет действующей авторизации.","owner","Откройте «Подключения», войдите в аккаунт нужного клиента и проверьте arteliq providers."),
    (r"не установлен|not installed|command not found|no such file or directory|missing_tool","Программа или файл не найдены.","owner","Сверьте путь и рабочий каталог проверки. Для недостающей программы проверьте arteliq tools list."),
    (r"no space left|disk full|enospc","Недостаточно места на диске.","owner","Проверьте свободное место на диске проекта и во временном каталоге. После освобождения места продолжите проект."),
    (r"failed to write file|read-only file system|permission denied","Запись по указанному пути запрещена.","owner","Проверьте права на каталог проекта и выберите доступный рабочий каталог."),
    (r"connection refused|unable to connect|connection reset|proxyerror|timed out|network is unreachable|dns error|ошибка сети","Сетевое соединение с сервисом не установлено.","owner","Проверьте адрес сервиса, доступ в сеть и настройки прокси. Затем повторите запрос."),
    (r"\b50[0234]\b|overloaded|service unavailable","У провайдера временно недоступен сервис.","provider","Повторите запрос после паузы или выберите другого исполнителя."),
    (r"budget|бюджет","Достигнуто ограничение бюджета проекта.","owner","Сопоставьте фактический расход в метриках с ограничениями проекта до продолжения."),
    (r"stalled|repetitive|loop detected|зацикл","Агент повторяет одинаковые действия без результата.","artel","Посмотрите последний ответ инструмента. Уточните в задаче доступный путь и критерий готовности."),
].into_iter().map(|(re,c,w,s)|(Regex::new(&format!("(?i){re}")).unwrap(),c,w,s)).collect()
});
fn hints(text: &str) -> Vec<Json> {
    HINTS
        .iter()
        .filter_map(|(re, cause, who, step)| {
            let evidence = re.find(text)?.as_str();
            Some(json!({"cause":cause,"who":who,"steps":[step],"evidence":clip(evidence,250)}))
        })
        .collect()
}
fn choose(c: &Config, exclude: &str) -> String {
    if c.value("provider") == "scripted" {
        return "native".into();
    }
    let forced = string(&c["runtime_by_role"]["doctor"]);
    if routing::ORDER.contains(&forced) {
        return forced.into();
    }
    let disabled = strings(&c["disabled_runtimes"]);
    let limits = routing::limits(c);
    let omit = exclude.split(':').next().unwrap_or_default();
    routing::ORDER
        .iter()
        .copied()
        .filter(|&rt| !disabled.iter().any(|s| s == rt) && !limits[rt].is_number())
        .find(|&rt| rt != omit && routing::connected(c, rt, c.value("provider")))
        .unwrap_or_else(|| routing::detect(c))
        .into()
}
fn facts(p: Option<&Project>, task: &str) -> Result<String> {
    let Some(p) = p else { return Ok(String::new()) };
    let m = p.meta()?;
    let mut facts = json!({"status":m["status"],"reason":m["blocked_reason"],"usage":m["usage"]});
    if !task.is_empty() {
        let t = p.board.get(task)?;
        facts["task"] = json!({"id":task,"state":t["status"],"attempts":t["attempts"],"failure":t["failure_class"]});
        let comments = p.board.comments(task)?;
        facts["question"] = json!(clip(analytics::question(&comments).0, 600));
    }
    let events = analytics::events(p)?;
    let history=events.iter().rev().filter(|e|{
        (task.is_empty()||e["task_id"]==task||e["task_id"].is_null())&&
        (e["error"].is_string()||e["reason"].is_string()||e["exit"].as_i64().is_some_and(|n|n!=0))
    }).take(8).map(|e|json!({"seq":e["seq"],"kind":e["kind"],"reason":clip(string(&e["reason"]),250),"error":clip(string(&e["error"]),250),"output":tail(string(&e["output"]),300)})).collect::<Vec<_>>();
    facts["recent"] = json!(history);
    Ok(reports::hide(&facts.to_string()))
}
fn ask(c: &Config, rt: &str, base: &Json, evidence: &str, stop: &Stop) -> Result<Json> {
    ensure!(rt != "none", "Нет подключённого исполнителя");
    let cfg = c.override_with(json!({"runtime_by_role":{"doctor":rt}}));
    let p = Project::auxiliary(
        &cfg,
        "doctor",
        "Диагностика",
        Create {
            name: Some(string(&base["id"])),
            ..Default::default()
        },
    )?;
    let ctx = Context::new(&p, "doctor", &p.shared, &p.shared, stop)?;
    let mut inv = Invocation::new(
        ctx,
        "diagnose",
        include_str!("../data/prompts/doctor.md"),
        format!("Problem and hints: {base}\nRedacted evidence: {evidence}"),
    );
    inv.max_turns = inv.max_turns.min(12);
    let out = Engine::default().run(inv)?;
    ensure!(
        out.name() == "diagnosis_report",
        "{} {}",
        out.status,
        out.error
    );
    let mut rep = out.payload().clone();
    rep["by"] = json!(rt);
    rep["usage"] = out.counters();
    Ok(rep)
}
#[derive(Default)]
pub struct Request<'a> {
    pub problem: &'a str,
    pub project: Option<&'a Project>,
    pub task: &'a str,
    pub exclude: &'a str,
    pub model: bool,
}
pub fn diagnose(c: &Config, r: Request<'_>, stop: &Stop) -> Result<Json> {
    let problem = reports::hide(r.problem.trim());
    ensure!(!problem.is_empty(), "Опишите проблему");
    let brief = facts(r.project, r.task)?;
    let mut rules = hints(&problem);
    for hint in hints(&brief) {
        if !rules.iter().any(|h| h["cause"] == hint["cause"]) {
            rules.push(hint)
        }
    }
    let mut base = json!({"id":&uid()[..10],"ts":now(),"problem":clip(&problem,2000),"project":r.project.map(|p|&p.slug),"task_id":(!r.task.is_empty()).then_some(r.task),"hints":rules});
    if r.model && !stop.cancelled() {
        let rt = choose(c, r.exclude);
        match ask(c, &rt, &base, &brief, stop) {
            Ok(v) => merge(&mut base, v),
            Err(e) => base["model_error"] = json!(clip(&reports::hide(&e.to_string()), 400)),
        }
    }
    if !base["cause"].is_string() {
        if let Some(first) = rules.first() {
            merge(&mut base, first.clone());
            base["confidence"] = json!(0.6)
        } else {
            merge(
                &mut base,
                json!({"cause":"В журнале недостаточно данных для определения причины.","steps":["Откройте последнее неудачное действие в ленте проекта и проверьте сообщение об ошибке."],"who":"unknown","confidence":0.1,"evidence":""}),
            );
        }
        base["by"] = json!("rules")
    }
    crate::events::clean(&mut base);
    journal::append(&c.home.join("doctor/reports.jsonl"), &base)?;
    reports::record(
        c,
        "failure",
        problem.lines().next().unwrap_or("Сбой"),
        &format!("{problem}\n\n{brief}"),
        Some(&base),
    )?;
    Ok(base)
}
pub fn format_report(v: &Json) -> String {
    let mut result = string(&v["cause"]).to_owned();
    if let Some(e) = v["evidence"].as_str().filter(|x| !x.is_empty()) {
        result.push_str(&format!("\nОснование — {e}"));
    }
    for (i, step) in strings(&v["steps"]).iter().enumerate() {
        result.push_str(&format!("\n{}. {step}", i + 1));
    }
    let who = match string(&v["who"]) {
        "provider" => "провайдер",
        "owner" => "владелец",
        "artel" => "разработчик Arteliq",
        _ => "нужно выяснить",
    };
    result.push_str(&format!("\nКто может исправить — {who}"));
    result
}
/// Diagnose persistent failures once per attempt. Automatic advice uses
/// rules by default so a failed or exhausted provider incurs no new charge.
pub fn explain(p: &Project, why: &str, stop: &Stop) -> Result<()> {
    if p.config["doctor"]["auto"] == false || stop.cancelled() {
        return Ok(());
    }
    let mut work = vec![];
    for t in p.board.work(&["blocked"])? {
        if !flag(&t["needs_human"]) {
            continue;
        }
        let id = string(&t["id"]);
        let comments = p.board.comments(id)?;
        let reason = analytics::question(&comments).0;
        work.push((
            id.to_owned(),
            number(&t["attempts"]),
            if reason.is_empty() {
                why.to_owned()
            } else {
                reason.to_owned()
            },
        ))
    }
    if work.is_empty() {
        work.push((String::new(), 0, why.into()))
    }
    let mut seen = p.meta()?["diagnosed"].clone();
    if !seen.is_object() {
        seen = json!({})
    }
    for (task, attempt, problem) in work {
        let key = sha(format!("{task}|{attempt}|{problem}"));
        if seen[&key].is_boolean() || problem.trim().is_empty() {
            continue;
        }
        let rep = diagnose(
            &p.config,
            Request {
                problem: &problem,
                project: Some(p),
                task: &task,
                exclude: p.config.value("runtime"),
                model: flag(&p.config["doctor"]["model"]),
            },
            stop,
        )?;
        if task.is_empty() {
            p.set(json!({"diagnosis":rep}))?;
        } else {
            p.board.comment(&task, "Диагност", &format_report(&rep))?;
        }
        p.log.emit("doctor/report",json!({"task_id":rep["task_id"],"cause":rep["cause"],"who":rep["who"],"steps":rep["steps"],"by":rep["by"],"report_id":rep["id"]}))?;
        seen[key] = json!(true);
        p.set(json!({"diagnosed":seen}))?;
    }
    Ok(())
}
#[derive(Default, Clone)]
pub struct Jobs(Arc<Mutex<Vec<Json>>>);
impl Jobs {
    pub fn get(&self, id: &str) -> Json {
        self.0
            .lock()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .cloned()
            .unwrap_or_else(|| json!({"phase":"unknown"}))
    }
    pub fn start(&self, c: Config, d: &Json, stop: Stop) -> Result<Json> {
        let problem = clip(string(&d["problem"]).trim(), 4000).to_owned();
        ensure!(!problem.is_empty(), "Опишите проблему");
        let task = string(&d["task_id"]).to_owned();
        let exclude = string(&d["exclude_runtime"]).to_owned();
        let proj = d["slug"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| Project::open(&c, s))
            .transpose()?;
        let model = d["model"] != false;
        let id = uid();
        let state = json!({"id":id,"phase":"running","since":now()});
        let mut jobs = self.0.lock().unwrap();
        ensure!(
            jobs.iter().filter(|v| v["phase"] == "running").count() < 3,
            "Слишком много запросов"
        );
        while jobs.len() >= 100 {
            let slot = jobs
                .iter()
                .position(|v| v["phase"] != "running")
                .context("No free job slot")?;
            jobs.remove(slot);
        }
        let inner = self.0.clone();
        std::thread::Builder::new()
            .name("diagnose".into())
            .spawn(move || {
                let res = diagnose(
                    &c,
                    Request {
                        problem: &problem,
                        project: proj.as_ref(),
                        task: &task,
                        exclude: &exclude,
                        model,
                    },
                    &stop,
                );
                if let Some(v) = inner.lock().unwrap().iter_mut().find(|j| j["id"] == id) {
                    *v = match res {
                        Ok(r) => json!({"id":id,"phase":"done","report":r}),
                        Err(e) => {
                            json!({"id":id,"phase":"error","error":reports::hide(&e.to_string())})
                        }
                    }
                }
            })?;
        jobs.push(state.clone());
        Ok(state)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_analysis_masks_credentials_and_attaches_once() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?;
        let p = Project::create(&c, "foo", Create::default())?;
        for _ in 0..2 {
            explain(&p, "session limit 429 token=secret-value", &Stop::default())?
        }
        let v = p.meta()?;
        assert_eq!(v["diagnosis"]["who"], "provider");
        assert!(!v.to_string().contains("secret-value"));
        assert_eq!(reports::load(&c, 100)?.len(), 1);
        assert!(!hints("no space left on device").is_empty());
        Ok(())
    }
    #[test]
    fn scripted_diagnostic_is_outside_portfolio() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Config::at(d.path().to_owned(), None)?
            .override_with(json!({"provider":"scripted","runtime":"native"}));
        let v = diagnose(
            &c,
            Request {
                problem: "hello",
                model: true,
                ..Default::default()
            },
            &Stop::default(),
        )?;
        assert_eq!(v["by"], "native", "{v}");
        assert!(crate::project::list(&c)?.is_empty());
        Ok(())
    }
}
