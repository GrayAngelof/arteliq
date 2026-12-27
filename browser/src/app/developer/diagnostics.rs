use super::*;
pub fn reports(d: &V) -> String {
    let s = &d["settings"];
    let gh = &d["github"];
    let controls = [
        ("off", "Выключено"),
        ("ask", "После подтверждения"),
        ("auto", "Автоматически"),
    ]
    .iter()
    .map(|(key, label)| {
        format!(
            "<option value=\"{key}\"{}>{label}</option>",
            selected(s["github"] == *key)
        )
    })
    .collect::<String>();
    let mut html = format!(
        r#"<section class="sheet"><h2>Диагностика</h2><p>Опишите проблему для проверки журналов и доступных подключений.</p>{}</section>
    <section class="sheet"><h2>Сообщения о сбоях</h2>
    <label for="report-mode">Отправка отчётов в публичный репозиторий GitHub</label>
    <select id="report-mode">{controls}</select><p class="quiet">{}</p>
    <label class="check-row"><input type="checkbox" id="report-telegram"{}>Уведомлять в Telegram</label>{}</section>
    <section class="sheet"><h2>Недавние сбои</h2>"#,
        action("diagnose", "", "Разобрать проблему", "primary"),
        if yes(&gh["ok"]) {
            e(&gh["repo"])
        } else {
            e(&gh["reason"])
        },
        checked(yes(&s["telegram"])),
        action("report-save", "", "Сохранить", "")
    );
    if a(&d["reports"]).is_empty() {
        html.push_str("<p>Нет отчётов.</p>")
    }
    for entry in a(&d["reports"]) {
        let id = t(&entry["id"]);
        let state = if entry["sent"].is_object() {
            "Отправлен"
        } else {
            "Локальный"
        };
        html.push_str(&format!(r#"<div class="split-row data-row"><div><b>{}</b><div class="quiet">{} · {state} · {}</div></div>{}</div>"#,e(&entry["title"]),e(&entry["kind"]),ago(&entry["ts"],now()),action("report-view",id,"Просмотреть","")))
    }
    html.push_str("</section>");
    html
}
pub fn open(task: &str) {
    let p = data();
    let problem = if page() == "p" {
        if let Some(x) = crate::project_view::find(&p, task) {
            format!(
                "{} · {}\n{}",
                t(&x["title"]),
                t(&x["status"]),
                a(&x["comments"]).last().map_or("", |m| t(&m["body"]))
            )
        } else {
            format!(
                "{} · {}\n{}",
                crate::project_view::name(&p),
                t(&p["meta"]["status"]),
                t(&p["meta"]["blocked_reason"])
            )
        }
    } else {
        String::new()
    };
    modal(
        "Разобрать проблему",
        &format!(
            r#"<label for="problem">Что произошло?</label><textarea id="problem" rows="6" maxlength="4000">{}</textarea>
       <label class="check-row"><input type="checkbox" id="doctor-model">Подключить модель к диагностике</label>
       <p class="quiet">По умолчанию работают локальные правила. Вызов модели расходует доступный лимит.</p>
       <div class="flow">{}{}{}</div>"#,
            h(&limited(problem.trim(), 3900)),
            action("diagnose-start", task, "Проверить", "primary"),
            action("diagnose-chat", task, "В чат", "ghost"),
            action("close", "", "Отмена", "")
        ),
    );
    focus("problem")
}
fn result(r: &V) {
    let steps = a(&r["steps"])
        .iter()
        .map(|v| format!("<li>{}</li>", fmt(v)))
        .collect::<String>();
    modal(
        "Результат диагностики",
        &format!(
            "<b>{}</b><ol>{steps}</ol>{}{}{}",
            e(&r["cause"]),
            para(&r["evidence"]),
            line("Источник", &e(&r["by"])),
            details("Подробности", r)
        ),
    )
}
fn poll(stamp: u32, id: String, left: u32) {
    later(1250, move || {
        task(async move {
            if stamp != epoch()
                || by("diagnosing")
                    .and_then(|v| v.get_attribute("data-id"))
                    .as_deref()
                    != Some(&id)
            {
                return Ok(());
            }
            if left == 0 {
                text("diagnosing", "Время ожидания истекло. Проверьте журнал.");
                return Ok(());
            }
            let r = get(&format!("/api/doctor/{}", enc(&id))).await;
            if stamp != epoch()
                || by("diagnosing")
                    .and_then(|v| v.get_attribute("data-id"))
                    .as_deref()
                    != Some(&id)
            {
                return Ok(());
            }
            match r {
                Ok(v) if v["phase"] == "done" => result(&v["report"]),
                Ok(v) if v["phase"] == "running" => poll(stamp, id, left - 1),
                Ok(v) => text(
                    "diagnosing",
                    v["error"].as_str().unwrap_or("Диагностика недоступна"),
                ),
                Err(msg) => text("diagnosing", &msg),
            }
            Ok(())
        })
    })
}
pub async fn click(name: &str, id: &str) -> Ui {
    let stamp = epoch();
    match name {
        "diagnose" => open(id),
        "diagnose-start" => {
            let problem = value("problem");
            if problem.trim().is_empty() {
                focus("problem");
                return Ok(());
            }
            let request =
                json!({"problem":problem,"slug":slug(),"task_id":id,"model":on("doctor-model")});
            modal("Диагностика", "<p id=\"diagnosing\">Проверяю причины…</p>");
            let job = post("/api/doctor", request).await;
            if epoch() != stamp || by("diagnosing").is_none() {
                return Ok(());
            }
            match job {
                Ok(v) => {
                    let job = t(&v["id"]);
                    attr("diagnosing", "data-id", job);
                    poll(stamp, job.to_owned(), 200)
                }
                Err(msg) => text("diagnosing", &msg),
            }
        }
        "diagnose-chat" => {
            let problem = value("problem");
            close();
            chat::ask(&format!(
                "Помоги разобраться, почему это произошло и что проверить.\n{problem}"
            ))
            .await?
        }
        "report-save" => {
            let mode = value("report-mode");
            if mode == "auto"
                && !confirm(
                    "Автоматически публиковать будущие отчёты о сбоях на GitHub? Они будут общедоступны.",
                )
            {
                return Ok(());
            }
            post(
                "/api/reports/settings",
                json!({"github":mode,"telegram":on("report-telegram")}),
            )
            .await?;
            toast("Настройки отчётов сохранены", false);
            refresh()
        }
        "report-view" => {
            let row = get(&format!("/api/reports/{}", enc(id))).await?;
            if stamp != epoch() {
                return Ok(());
            }
            let mut body = format!("<pre class=\"pre\">{}</pre>", e(&row["markdown"]));
            if with(|s| yes(&s.data["github"]["ok"]) && s.data["settings"]["github"] != "off")
                && !row["sent"].is_object()
            {
                body.push_str("<p>Проверьте содержимое отчёта перед публичной отправкой.</p>");
                body.push_str(&action("report-send", id, "Опубликовать на GitHub", ""))
            }
            modal("Предпросмотр отчёта", &body)
        }
        "report-send" if confirm("Опубликовать показанный отчёт на GitHub?") =>
        {
            let x = post(&format!("/api/reports/{}/send", enc(id)), json!({})).await?;
            if stamp == epoch() {
                close();
                toast(
                    if yes(&x["ok"]) {
                        "Отчёт отправлен"
                    } else {
                        "Не удалось отправить отчёт"
                    },
                    !yes(&x["ok"]),
                );
                refresh()
            }
        }
        _ => {}
    }
    Ok(())
}
