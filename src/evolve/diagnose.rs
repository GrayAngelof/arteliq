//! Diagnostics read project events without opening boards for writing.
use super::*;
use crate::events::{Log, redact};
use std::fmt::Write;

pub fn health(code: &Path, stop: &Stop) -> Result<Json> {
    health_in(code, stop, None)
}
pub(super) fn health_in(code: &Path, stop: &Stop, target: Option<&Path>) -> Result<Json> {
    ensure!(
        code.join("Cargo.toml").is_file() && code.join("Cargo.lock").is_file(),
        "expected a locked Cargo project"
    );
    let run = |operation: &str| -> Result<process::Output> {
        let mut cmd = Command::new("cargo");
        cmd.current_dir(code)
            .args([operation, "--locked", "--all-targets", "--color", "never"]);
        if let Some(dir) = target {
            cmd.arg("--target-dir").arg(dir);
        }
        let result = process::capture(&mut cmd, None, Duration::from_secs(2400), stop, 2_000_000)?;
        stop.check()?;
        Ok(result)
    };
    let compile = run("check")?;
    let mut tests =
        json!({"exit":-1,"passed":0,"failed":0,"tail":"tests skipped after compilation failure"});
    if compile.success() {
        let result = run("test")?;
        let mut count = BTreeMap::new();
        for line in result
            .stdout
            .lines()
            .filter(|s| s.starts_with("test result: "))
        {
            let mut last = "";
            for field in line.split_whitespace() {
                let name = field.trim_end_matches(';');
                if matches!(name, "passed" | "failed" | "ignored" | "measured") {
                    *count.entry(name).or_insert(0u64) += last.parse::<u64>().unwrap_or_default();
                }
                last = field;
            }
        }
        tests = json!(count);
        tests["exit"] = json!(result.code);
        tests["tail"] = json!(redact(tail(&result.text(), 2500)));
        tests["timeout"] = json!(result.timed_out);
        tests["truncated"] = json!(result.truncated);
    }
    let mut loc = 0;
    let mut files = 0;
    for path in ["src", "tests", "examples", "ui", "crates"] {
        for e in walkdir::WalkDir::new(code.join(path))
            .into_iter()
            .filter_map(Result::ok)
        {
            if e.file_type().is_file() && e.path().extension().is_some_and(|s| s == "rs") {
                files += 1;
                loc += fs::read_to_string(e.path())?.lines().count();
            }
        }
    }
    let ok = compile.success()
        && tests["exit"] == 0
        && number(&tests["passed"]) > 0
        && number(&tests["failed"]) == 0;
    let summary = if compile.success() {
        format!(
            "{} passed, {} failed (exit {})",
            number(&tests["passed"]),
            number(&tests["failed"]),
            tests["exit"]
        )
    } else {
        "compilation failed".into()
    };
    Ok(
        json!({"compile_ok":compile.success(),"compile_errors":if compile.success(){String::new()}else{redact(tail(&compile.text(),2000))},"tests":tests,"rust_loc":loc,"rust_files":files,"summary":summary,"ok":ok}),
    )
}

fn add(map: &mut Json, k: &str, n: u64) {
    let key = if k.is_empty() { "?" } else { k };
    map[key] = json!(number(&map[key]).saturating_add(n));
}
fn sample(list: &mut Json, text: &str, limit: usize, len: usize) {
    if !list.is_array() {
        *list = json!([]);
    }
    if let Some(v) = list.as_array_mut()
        && v.len() < limit
    {
        v.push(json!(redact(clip(text, len))));
    }
}
fn top(data: &mut Json, n: usize) {
    if let Some(m) = data.as_object_mut() {
        let mut pairs: Vec<_> = std::mem::take(m).into_iter().collect();
        pairs.sort_by(|(a, x), (b, y)| number(y).cmp(&number(x)).then_with(|| a.cmp(b)));
        m.extend(pairs.into_iter().take(n));
    }
}
pub fn profile(home: &Path) -> Result<Json> {
    let mut p = json!({"projects":0,"events":0,"status":{},"stalls_by_role":{},"errors":{},"refusals":0,"rejections":0,"rejection_samples":[],"rejection_terms":{},"gate_failures":{},"tool_errors":{},"tool_error_samples":{},"tool_use":{},"continuations":{},"replan_decisions":{},"audits_incomplete":[],"cost_by_role":{},"cost_share":{},"turns_by_role":{},"tokens_by_role":{},"cached_by_role":{},"usage_missing":0,"usd_known":true,"unreadable":0});
    let mut charged = 0u64;
    let dirs = walkdir::WalkDir::new(home)
        .max_depth(13)
        .into_iter()
        .filter_entry(|e| {
            !matches!(
                e.file_name().to_str(),
                Some(
                    ".git"
                        | "target"
                        | "objects"
                        | "shared"
                        | "tools"
                        | "refs"
                        | "node_modules"
                        | "worktrees"
                        | "shims"
                        | "plugins"
                )
            )
        });
    for file in dirs {
        let Ok(file) = file else {
            add(&mut p, "unreadable", 1);
            continue;
        };
        if !file.file_type().is_file() || file.file_name() != "project.json" {
            continue;
        }
        let Some(dir) = file.path().parent() else {
            continue;
        };
        let Ok(meta) = read_json(file.path()) else {
            add(&mut p, "unreadable", 1);
            continue;
        };
        if !meta["status"].is_string()
            || (!dir.join("board.db").is_file() && !dir.join("events.jsonl").is_file())
        {
            continue;
        }
        let Ok(path) = beneath(dir, "events.jsonl") else {
            add(&mut p, "unreadable", 1);
            continue;
        };
        add(&mut p, "projects", 1);
        add(&mut p["status"], string(&meta["status"]), 1);
        for e in Log::new(path).all()? {
            add(&mut p, "events", 1);
            let role = string(&e["role"]);
            let tool = string(&e["tool"]);
            match string(&e["kind"]) {
                "agent/end" => {
                    charged += 1;
                    let usage = &e["usage"];
                    let cost = num(&e["cost_usd"]);
                    if e["usd_known"] == true || (e.get("usd_known").is_none() && cost > 0.) {
                        let total = num(&p["cost_by_role"][role]) + cost;
                        p["cost_by_role"][role] = json!(round(total, 6))
                    } else {
                        p["usd_known"] = json!(false);
                    }
                    if flag(&e["usage_missing"]) {
                        add(&mut p, "usage_missing", 1)
                    }
                    add(&mut p["turns_by_role"], role, number(&e["turns"]));
                    add(
                        &mut p["tokens_by_role"],
                        role,
                        number(&usage["input_tokens"])
                            .saturating_add(number(&usage["output_tokens"])),
                    );
                    add(&mut p["cached_by_role"], role, number(&usage["cached"]));
                    match string(&e["status"]) {
                        "stalled" | "turn_limit" => add(&mut p["stalls_by_role"], role, 1),
                        "refused" => add(&mut p, "refusals", 1),
                        "error" => {
                            add(&mut p["errors"], &redact(clip(string(&e["error"]), 120)), 1)
                        }
                        _ => {}
                    }
                }
                "review/verdict" if e["passed"] == false => {
                    add(&mut p, "rejections", 1);
                    let text = string(&e["feedback"]);
                    sample(&mut p["rejection_samples"], text, 8, 400);
                    for word in redact(clip(text, 400))
                        .to_lowercase()
                        .split(|c: char| !c.is_alphabetic())
                        .filter(|s| s.chars().count() >= 5)
                    {
                        add(&mut p["rejection_terms"], word, 1)
                    }
                }
                "gate/result" if e["exit"] != 0 => add(
                    &mut p["gate_failures"],
                    &redact(clip(string(&e["command"]), 120)),
                    1,
                ),
                "tool/call" => add(&mut p["tool_use"], tool, 1),
                "tool/result" if flag(&e["is_error"]) => {
                    add(&mut p["tool_errors"], tool, 1);
                    sample(
                        &mut p["tool_error_samples"][tool],
                        string(&e["output"]),
                        3,
                        200,
                    )
                }
                "agent/continuation" => add(&mut p["continuations"], string(&e["actor"]), 1),
                "manager/decision" => add(&mut p["replan_decisions"], string(&e["action"]), 1),
                "audit/verdict" if e["complete"] == false => {
                    sample(&mut p["audits_incomplete"], string(&e["summary"]), 5, 300)
                }
                _ => {}
            }
        }
    }
    for (k, n) in [
        ("errors", 10),
        ("gate_failures", 10),
        ("tool_use", 15),
        ("tool_errors", 10),
        ("rejection_terms", 15),
    ] {
        top(&mut p[k], n)
    }
    if charged == 0 {
        p["usd_known"] = json!(false)
    }
    if p["usd_known"] == true
        && let Some(costs) = p["cost_by_role"].as_object()
    {
        let total = costs.values().map(num).sum::<f64>();
        if total > 0. {
            p["cost_share"] = json!(
                costs
                    .iter()
                    .map(|(k, v)| (k, round(num(v) / total, 4)))
                    .collect::<BTreeMap<_, _>>()
            );
        }
    }
    Ok(p)
}

pub fn report(health: Option<&Json>, profile: Json, suite: Option<&Json>) -> Json {
    let mut findings = vec![];
    let mut add = |severity: &str, area: &str, title: &str, evidence: &Json| {
        findings.push(json!({"severity":severity,"area":area,"title":title,"evidence":redact(clip(&display(evidence),900))}))
    };
    if let Some(h) = health
        && h["ok"] != true
    {
        add(
            "critical",
            "code",
            "Сборка или тесты завершились с ошибкой",
            if h["compile_ok"] == true {
                &h["tests"]["tail"]
            } else {
                &h["compile_errors"]
            },
        )
    }
    if let Some(s) = suite {
        for r in array(&s["results"]).iter().filter(|r| r["pass"] != true) {
            add(
                "high",
                "outcome",
                &format!("Задача {} не прошла контроль", string(&r["id"])),
                if r["error"].is_string() {
                    &r["error"]
                } else {
                    &r["checks"]
                },
            )
        }
    }
    if number(&profile["usage_missing"]) > 0 {
        add(
            "high",
            "measurement",
            "Есть вызовы без данных о расходе",
            &profile["usage_missing"],
        )
    }
    for (key, severity, area, title) in [
        (
            "errors",
            "high",
            "runtime",
            "Агент завершил работу с ошибкой",
        ),
        (
            "stalls_by_role",
            "medium",
            "loop",
            "Агент остановился или исчерпал число шагов",
        ),
        (
            "rejection_samples",
            "medium",
            "quality",
            "Ревью вернуло работу исполнителю",
        ),
        (
            "audits_incomplete",
            "medium",
            "planning",
            "Аудит обнаружил незавершённую работу",
        ),
        (
            "gate_failures",
            "medium",
            "checks",
            "Обязательные проверки не прошли",
        ),
        (
            "tool_error_samples",
            "low",
            "tools",
            "Инструменты вернули ошибки",
        ),
    ] {
        let v = &profile[key];
        if v.as_object().is_some_and(|o| !o.is_empty()) || !array(v).is_empty() {
            add(severity, area, title, v)
        }
    }
    if let Some(roles) = profile["cost_share"].as_object()
        && roles
            .iter()
            .filter(|(k, _)| *k != "worker")
            .map(|(_, v)| num(v))
            .sum::<f64>()
            > 0.5
    {
        add(
            "medium",
            "cost",
            "На координацию приходится больше половины стоимости",
            &profile["cost_by_role"],
        )
    }
    findings.sort_by_key(|f| match string(&f["severity"]) {
        "critical" => 0,
        "high" => 1,
        "medium" => 2,
        _ => 3,
    });
    json!({"health":health,"profile":profile,"findings":findings,"bench":suite.map(|s|&s["summary"])})
}
pub fn markdown(rep: &Json) -> Result<String> {
    let mut out = String::from("# Диагностика Arteliq\n");
    if let Some(data) = rep["health"].as_object() {
        writeln!(
            out,
            "\nRust · {} файлов · {} строк\n\n{}",
            data["rust_files"],
            data["rust_loc"],
            string(&data["summary"])
        )?;
    }
    let p = &rep["profile"];
    writeln!(
        out,
        "\n## Выполнение\n\nПроектов {} · событий {} · возвратов на доработку {}\n",
        p["projects"], p["events"], p["rejections"]
    )?;
    for (field, label) in [
        ("status", "Состояния проектов"),
        ("tokens_by_role", "Токены по ролям"),
        ("cached_by_role", "Чтение кеша"),
        ("tool_use", "Инструменты"),
    ] {
        writeln!(out, "- {label} — `{}`", p[field])?
    }
    if let Some(summary) = rep.get("bench").filter(|v| !v.is_null()) {
        writeln!(out, "\n## Контрольные задачи\n\n`{summary}`")?
    }
    out.push_str("\n## Наблюдения\n\n");
    if array(&rep["findings"]).is_empty() {
        out.push_str("В доступных данных проблем не обнаружено.\n")
    }
    for row in array(&rep["findings"]) {
        writeln!(
            out,
            "- **{}** · {}  \n  {}",
            string(&row["severity"]),
            string(&row["title"]),
            string(&row["evidence"]).replace(['\n', '\r'], " ")
        )?
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn trajectory_uses_actual_turns_and_known_costs_only() -> Result<()> {
        let t = tempfile::tempdir()?;
        let d = t.path().join("projects/demo");
        private_dir(&d)?;
        write_json(&d.join("project.json"), &json!({"status":"blocked"}))?;
        let log = Log::new(d.join("events.jsonl"));
        log.emit("agent/end",json!({"status":"turn_limit","role":"worker","turns":3,"usage":{"input_tokens":10,"output_tokens":6,"cached":90},"usd_known":false}))?;
        log.emit(
            "agent/end",
            json!({"status":"ok","role":"reviewer","turns":1,"usd_known":true,"cost_usd":0.42}),
        )?;
        log.emit(
            "review/verdict",
            json!({"passed":false,"feedback":"incorrect output"}),
        )?;
        log.emit(
            "tool/result",
            json!({"is_error":true,"tool":"read_file","output":"sk-1234567890ABCDEFGHIJK"}),
        )?;
        let p = profile(t.path())?;
        assert_eq!(p["tokens_by_role"]["worker"], 16);
        assert_eq!(p["cached_by_role"]["worker"], 90);
        assert_eq!(p["cost_share"], json!({}));
        assert_eq!(p["rejections"], 1);
        assert_eq!(p["stalls_by_role"]["worker"], 1);
        let rep = report(None, p, None);
        assert_eq!(array(&rep["findings"]).len(), 3);
        assert!(!markdown(&rep)?.contains("sk-1234567890A"));
        Ok(())
    }
}
