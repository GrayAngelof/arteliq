//! Pure project presentation. Values from projects and models are untrusted.
use crate::common::*;
pub fn tasks(p: &V) -> &[V] {
    a(&p["board"]["tasks"])
}
pub fn find<'a>(p: &'a V, id: &str) -> Option<&'a V> {
    tasks(p).iter().find(|x| x["id"] == id)
}
pub fn name(p: &V) -> &str {
    let m = &p["meta"];
    m["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| t(&p["slug"]))
}
fn para(value: &V) -> String {
    if t(value).is_empty() {
        String::new()
    } else {
        format!("<p class=\"plain-text\">{}</p>", e(value))
    }
}
fn list(title: &str, v: &V) -> String {
    if a(v).is_empty() {
        return String::new();
    }
    let items: String = a(v)
        .iter()
        .map(|x| format!("<li>{}</li>", fmt(x)))
        .collect();
    format!("<h3>{}</h3><ul>{items}</ul>", h(title))
}
fn contract(c: &V) -> String {
    if !c.is_object() {
        return String::new();
    }
    let mut body = para(&c["objective"]);
    for (k, label) in [
        ("deliverables", "Результаты"),
        ("success_criteria", "Критерии приёмки"),
        ("constraints", "Ограничения"),
        ("out_of_scope", "За рамками задачи"),
        ("assumptions", "Допущения"),
        ("open_questions", "Открытые вопросы"),
    ] {
        body.push_str(&list(label, &c[k]));
    }
    if body.is_empty() {
        return body;
    }
    format!(
        r#"<details id="contract" class="fold"><summary>Условия выполнения</summary>{body}</details>"#
    )
}
fn attention(p: &V) -> String {
    let s = &p["stats"];
    let reason = t(&p["meta"]["blocked_reason"]);
    if !needs_attention(s) && !matches!(t(&s["status"]), "paused" | "paused_limit") {
        return String::new();
    }
    let mut asks = String::new();
    for q in a(&s["attention"]) {
        let id = t(&q["task_id"]);
        let label = if t(&q["question"]).is_empty() {
            e(&q["reason"])
        } else {
            e(&q["question"])
        };
        let button = if id.is_empty() {
            String::new()
        } else {
            action(
                "p-task",
                id,
                if t(&q["question"]).is_empty() {
                    "Подробнее"
                } else {
                    "Ответить"
                },
                "primary",
            )
        };
        asks.push_str(&format!(r#"<div class="split-row"><div><b>{}</b><p class="plain-text">{label}</p></div>{button}</div>"#,e(&q["title"])));
    }
    if reason.to_lowercase().contains("usage limit") && reason.to_lowercase().contains("codex") {
        asks.push_str(&format!("<p>Исчерпан лимит Codex. Проверьте доступный лимит или выберите другое подключение перед продолжением.</p><details class=\"fold\"><summary>Ответ Codex при остановке</summary>{}</details>",para(&p["meta"]["blocked_reason"])));
    } else if !reason.is_empty() {
        asks.push_str(&para(&p["meta"]["blocked_reason"]))
    }
    if asks.is_empty() {
        asks.push_str(if s["status"] == "paused_budget" {
            "<p>Достигнут лимит бюджета. Проверьте доступный бюджет перед продолжением.</p>"
        } else {
            "<p>Проект приостановлен. Проверьте подключения и журнал событий.</p>"
        })
    }
    let link = if reason.contains("codex") || reason.contains("provider") {
        r##"<a href="#/providers">Открыть подключения →</a>"##
    } else {
        ""
    };
    format!(
        r#"<section class="sheet alert-sheet" role="alert"><h2>Нужно ваше решение</h2>{asks}<div class="flow">{link}{}</div></section>"#,
        action("p-why", "", "Разобрать причину", "")
    )
}
fn overview(p: &V, dev: bool, now: f64) -> String {
    let m = &p["meta"];
    let root = tasks(p).iter().find(|x| x["kind"] == "goal");
    let verdict=root.filter(|r|!t(&r["result"]).is_empty()).map_or_else(String::new,|r|format!(
        r#"<div class="audit-note"><div class="section-label">Заключение аудитора</div>{}{}</div>"#,
        para(&r["result"]),action("p-task",t(&r["id"]),"История проверки","ghost")));
    let mut active = String::new();
    for w in a(&p["active"]) {
        let label = match t(&w["purpose"]) {
            "plan" => "Составляет план",
            "intake" => "Уточняет цель",
            "work" => "Выполняет задачу",
            "replan" => "Меняет план",
            "audit" => "Проверяет цель",
            "review" => "Проверяет результат",
            _ => "В работе",
        };
        active.push_str(&format!(
            r#"<div class="flow data-row">{}<b>{}</b> · {} <span class="quiet">{}</span></div>"#,
            avatar(t(&w["actor"])),
            e(&w["actor"]),
            label,
            e(&w["last"])
        ));
    }
    if !active.is_empty() {
        active = format!(r#"<section class="sheet"><h2>Сейчас в работе</h2>{active}</section>"#)
    }
    let mut feed = String::new();
    for row in a(&p["happenings"]).iter().rev() {
        let body = format!(
            r#"<span>{}</span><span class="quiet">{}</span>"#,
            e(&row["text"]),
            ago(&row["ts"], now)
        );
        let task_id = t(&row["task_id"]);
        if find(p, task_id).is_some() {
            feed.push_str(&format!(
                r#"<button class="happening" data-act="p-task" data-id="{}">{body}</button>"#,
                h(task_id)
            ));
        } else {
            feed.push_str(&format!(r#"<div class="happening">{body}</div>"#))
        }
    }
    if feed.is_empty() {
        feed = "<p class=\"quiet\">Здесь появятся действия команды.</p>".into()
    }
    let mut team = String::new();
    for w in a(&p["workers"]) {
        let who = t(&w["name"]);
        let st = a(&p["stats"]["workers"])
            .iter()
            .find(|x| x["name"] == who)
            .unwrap_or(&V::Null);
        let current = match find(p, t(&w["current"])) {
            Some(v) => e(&v["title"]),
            None => format!("Выполнено {} из {}", n(&st["done"]), n(&st["tasks"])),
        };
        let metrics = if dev {
            format!(
                "<small>С первой попытки {} · возвраты {} · {}</small>",
                n(&st["first_pass"]),
                n(&st["rejections"]),
                cash(&st["cost_usd"])
            )
        } else {
            String::new()
        };
        team.push_str(&format!(r#"<button type="button" class="person-row" data-act="p-worker" data-id="{}">{}<span><b>{}</b><small>{}</small><small>{current}</small>{metrics}</span></button>"#,h(who),avatar(who),h(who),e(&w["role"])));
    }
    if !team.is_empty() {
        team = format!(
            r#"<section class="sheet"><h2>Команда</h2><div class="team-rows">{team}</div></section>"#
        )
    }
    let mut extra = String::new();
    if m["instructions_file"].is_string() {
        extra.push_str(&line(
            "Инструкции",
            &format!(
                "{}{}",
                e(&m["instructions_file"]),
                if yes(&m["instructions_truncated"]) {
                    " · показана часть"
                } else {
                    ""
                }
            ),
        ))
    }
    if dev {
        extra.push_str(&details("Доступ к путям", &p["grants"]));
        if !t(&p["notes"]).is_empty() {
            extra.push_str(&format!("<h3>Заметки</h3>{}", para(&p["notes"])))
        }
        if !a(&p["recent_problems"]).is_empty() {
            extra.push_str(&details("Последние проблемы", &p["recent_problems"]))
        }
    }
    format!(
        r#"<div class="overview-layout"><div class="stack-gap">{}{active}<section class="sheet"><h2>Цель</h2>{}{}{verdict}{extra}</section>{team}</div><div class="stack-gap"><div id="result-controls" class="sheet"></div><section class="sheet"><h2>Последние события</h2>{feed}</section></div></div>"#,
        attention(p),
        para(&m["goal"]),
        contract(&m["contract"])
    )
}
fn board(p: &V, dev: bool) -> String {
    let mut board = String::new();
    for (col, label) in [
        (0, "Очередь"),
        (1, "В работе"),
        (2, "Проверка"),
        (3, "Готово"),
        (4, "Блокировка"),
    ] {
        let mut count = 0;
        let mut cards = String::new();
        for x in tasks(p)
            .iter()
            .filter(|x| x["kind"] == "work" && x["status"] != "cancelled")
        {
            let status = t(&x["status"]);
            let group = match status {
                "done" => 3,
                "review" => 2,
                "running" => 1,
                "blocked" | "error" | "failed" => 4,
                _ => 0,
            };
            if group != col {
                continue;
            }
            count += 1;
            let assignee = t(&x["assignee"]);
            let person = if assignee.is_empty() {
                "Не назначен".into()
            } else {
                format!("{} {}", avatar(assignee), h(assignee))
            };
            let info = if dev {
                format!(
                    "<small>{} · попытки {}</small>",
                    e(&x["id"]),
                    a(&x["runs"]).len()
                )
            } else {
                String::new()
            };
            let flag = if yes(&x["needs_human"]) {
                "<b class=\"bad-text\">Нужен ответ</b>"
            } else {
                ""
            };
            cards.push_str(&format!(r#"<button class="kan-card" data-act="p-task" data-id="{}">{info}<b>{}</b><span class="flow compact">{person}</span>{flag}</button>"#,e(&x["id"]),e(&x["title"])));
        }
        if count > 0 || (col != 4 && yes(&p["live"])) {
            board.push_str(&format!(r#"<section class="kan-column"><div class="split-row"><b>{label}</b><span class="quiet">{count}</span></div>{cards}</section>"#))
        }
    }
    if n(&p["stats"]["tasks_total"]) == 0 {
        return "<section class=\"sheet\">Карточки появятся после составления плана.</section>"
            .to_owned();
    }
    format!(r#"<div class="kanban">{board}</div>"#)
}
pub fn project(p: &V, tab: &str, dev: bool, now: f64) -> String {
    let s = &p["stats"];
    let m = &p["meta"];
    let live = yes(&p["live"]);
    let mut controls = String::new();
    if p["live_elsewhere"].is_object() {
        controls.push_str("<span class=\"quiet\">Запущен в другом процессе</span>")
    } else if live {
        controls.push_str(&action("p-stop", "", "Остановить", ""))
    } else if !matches!(t(&m["status"]), "done" | "completed" | "cancelled") {
        controls.push_str(&action("p-resume", "", "Продолжить", "primary"))
    }
    let total = n(&s["tasks_total"]);
    let done = n(&s["tasks_done"]);
    let progress = if total == 0 && live {
        "Составляется план".to_string()
    } else if total == 0 {
        "Карточек пока нет".to_owned()
    } else {
        format!("Выполнено {done} из {total} задач")
    };
    let mut tabs = String::new();
    for (key, label) in [
        ("summary", "Обзор"),
        ("board", "Доска"),
        ("files", "Файлы"),
        ("events", "Журнал"),
    ] {
        if key == "events" && !dev {
            continue;
        }
        tabs.push_str(&format!(r#"<button data-act="p-tab" data-id="{key}" aria-pressed="{}" class="pill-filter">{label}</button>"#,tab==key));
    }
    let mut metrics = String::new();
    if dev {
        let u = &s["usage"];
        metrics.push_str(&format!(
            r#"<span class="quiet">Вход {} · выход {} · кеш {} · {}</span>"#,
            group(n(&u["input_tokens"])),
            group(n(&u["output_tokens"])),
            group(n(&u["cached"])),
            cash(&s["cost_usd"])
        ));
    }
    if s["budget"].is_object() {
        metrics.push_str(&format!(
            "<b>Бюджет {:.0}%</b>",
            val(&s["budget"]["fraction"]) * 100.
        ))
    }
    let content=match tab{
        "board"=>board(p,dev),
        "files"=>r#"<div id="file-area"></div>"#.into(),
        "events"=>r#"<section class="sheet"><div class="split-row"><h2>События после открытия проекта</h2><input id="feed-query" aria-label="Фильтр событий" type="search" placeholder="Фильтр событий"></div><p class="quiet">Последние 200 событий из потока. Журнал хранится по проекту целиком.</p><div id="event-rows"></div></section>"#.into(),
        _=>overview(p,dev,now)
    };
    let status = if live {
        t(&s["stage"])
    } else {
        t(&m["status"])
    };
    format!(
        r##"<div class="wrap stack-gap project-main"><a class="back" href="#/portfolio">← Все проекты</a>
    <div class="split-row project-heading"><h2>{}</h2><div class="flow">{}{controls}</div></div>
    <div class="flow">{progress}{metrics}<span class="quiet" id="stream-state" role="status"></span></div>
    <div class="flow tab-strip" aria-label="Разделы проекта">{tabs}</div>{content}</div>"##,
        h(name(p)),
        badge(status)
    )
}
pub fn task_body(p: &V, x: &V, dev: bool, now: f64) -> String {
    let mut body = format!(
        "<div class=\"flow\">{} {}</div>{}",
        badge(t(&x["status"])),
        e(&x["assignee"]),
        para(&x["body"])
    );
    body.push_str(&list("Критерии", &x["criteria"]));
    for dep in a(&x["depends_on"]) {
        if let Some(row) = find(p, t(dep)) {
            body.push_str(&line(
                "Зависит от",
                &action("p-task", t(dep), t(&row["title"]), "ghost"),
            ))
        }
    }
    for (k, label) in [("result", "Результат"), ("evidence", "Подтверждение")]
    {
        if !t(&x[k]).is_empty() {
            body.push_str(&format!("<h3>{label}</h3>{}", para(&x[k])))
        }
    }
    if dev {
        body.push_str(&list("Команды проверки", &x["checks"]));
        body.push_str(&details("Попытки", &x["runs"]));
        body.push_str(&details("Переходы", &x["timeline"]));
        if !x["risk"].is_null() {
            body.push_str(&line(
                "Риск",
                &format!("{} · {}", e(&x["risk"]), e(&x["risk_reason"])),
            ))
        }
        if yes(&x["checks_pending"]) {
            body.push_str("<p>Проверки ожидают подтверждения.</p>")
        }
    }
    if !a(&x["comments"]).is_empty() {
        body.push_str("<h3>Обсуждение</h3>");
        for row in a(&x["comments"]) {
            body.push_str(&format!(
                r#"<div class="comment-row"><b>{}</b> <span class="quiet">{}</span>{}</div>"#,
                e(&row["author"]),
                ago(&row["created_at"], now),
                para(&row["body"])
            ))
        }
    }
    if x["status"] == "blocked" {
        body.push_str(&action("p-why", t(&x["id"]), "Разобрать причину", ""))
    }
    let label = if yes(&x["needs_human"]) {
        "Ответ исполнителю"
    } else {
        "Комментарий к задаче"
    };
    body.push_str(&format!(r#"<form id="project-reply" data-task="{}"><label for="reply-text">{label}</label>
    <textarea id="reply-text" required rows="4"></textarea><div class="flow"><button id="reply-send" type="submit" class="primary">Отправить</button><span class="quiet">Ctrl + Enter</span></div><p id="reply-error" class="bad-text" role="alert"></p></form>"#,e(&x["id"])));
    body
}
pub fn worker(w: &V) -> String {
    let mut out = format!("{} {}", avatar(t(&w["name"])), e(&w["role"]));
    out.push_str(&list("Навыки", &w["skills"]));
    for (k, name) in [
        ("SOUL.md", "Роль"),
        ("IDENTITY.md", "Профиль"),
        ("RULES.md", "Правила"),
        ("MEMORY.md", "Память"),
    ] {
        if let Some(file) = w["files"][k].as_str().filter(|f| !f.is_empty()) {
            out.push_str(&format!(r#"<details class="fold"{}><summary>{name}</summary><pre class="pre">{}</pre></details>"#,if k=="SOUL.md"{" open"}else{""},h(file)));
        }
    }
    out
}
pub fn result(r: &V, remote: bool) -> String {
    let mut body = String::from("<h2>Результат</h2><div class=\"flow\">");
    let live = yes(&r["running"]);
    if live {
        let url = t(&r["url"]);
        if !remote
            && url.strip_prefix("http://127.0.0.1:").is_some_and(|addr| {
                addr.split('/')
                    .next()
                    .is_some_and(|port| port.parse::<u16>().is_ok())
            })
        {
            body.push_str(&format!(r#"<a target="_blank" rel="noopener noreferrer" href="{}">Открыть приложение ↗</a>"#,h(url)));
        } else {
            body.push_str("<b>Запущено на сервере</b>")
        }
        if !yes(&r["external"]) {
            body.push_str(&action("p-run", "stop", "Остановить приложение", ""))
        }
    } else if yes(&r["runnable"]) {
        body.push_str(&action("p-run", "start", "Запустить", "primary"))
    }
    body.push_str(&action("p-tab", "files", "Файлы", ""));
    if !remote {
        body.push_str(&action("p-folder", "", "Открыть папку", "ghost"))
    }
    body.push_str("</div>");
    if !r["command"].as_str().unwrap_or_default().is_empty() {
        body.push_str(&format!(
            "<p class=\"quiet\">Команда запуска</p><pre class=\"pre\">{}</pre>",
            e(&r["command"])
        ))
    }
    if !t(&r["log"]).is_empty() {
        body.push_str(&format!("<details class=\"fold\"><summary>Вывод приложения</summary><pre class=\"pre\">{}</pre></details>",e(&r["log"])))
    }
    body
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn project_html_is_inert() {
        let bad = "<svg onload=alert(1)>";
        let p = json!({"meta":{"goal":bad,"blocked_reason":bad,"name":bad},"stats":{"status":"waiting_human","tasks_total":1},"board":{"tasks":[{"kind":"work","id":bad,"title":bad,"status":"blocked","criteria":[bad],"comments":[{"author":bad,"body":bad}]}]}});
        for body in [
            project(&p, "board", true, 0.),
            project(&p, "summary", false, 0.),
            task_body(&p, &tasks(&p)[0], true, 0.),
        ] {
            assert!(!body.contains(bad));
            assert!(body.contains("&lt;svg"));
        }
        assert!(project(&p, "summary", false, 0.).contains("ваше решение"));
    }
    #[test]
    fn result_never_links_to_arbitrary_or_remote_hosts() {
        for url in [
            "javascript:alert(1)",
            "http://127.0.0.1:9@example.com/",
            "//example.com/",
        ] {
            assert!(!result(&json!({"url":url,"running":true}), false).contains("href"));
        }
        let v = json!({"url":"http://127.0.0.1:3278/","running":true});
        assert!(result(&v, false).contains("href"));
        assert!(!result(&v, true).contains("href"));
    }
}
