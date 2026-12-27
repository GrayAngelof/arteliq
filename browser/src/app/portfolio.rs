use super::*;
pub async fn load(stamp: u32) -> Ui {
    let rows = get(&mq("/api/portfolio")).await?;
    if stamp != epoch() {
        return Ok(());
    }
    let changed = with(|s| s.data != rows || s.last.is_empty());
    if changed {
        settings::attention(&rows);
        set_data(rows);
        draw()
    }
    Ok(())
}
pub fn draw() {
    let rows = data();
    let rows = a(&rows);
    let needs = rows.iter().filter(|v| needs_attention(v)).count();
    let running = rows.iter().filter(|v| yes(&v["live"])).count();
    let done = rows.iter().filter(|v| v["status"] == "done").count();
    let total = rows.len();
    let filter = with(|s| s.filter.clone());
    let search = with(|s| s.search.clone());
    let mut head = String::from(r#"<div class="wrap" id="pf">"#);
    if with(|s| s.ready["runtime"] == "none") {
        head.push_str(r##"<a class="alert" href="#/providers"><b>Нужен исполнитель.</b> Подключите подписку или укажите ключ модели →</a>"##)
    }
    if total == 0 {
        head.push_str(r#"<section class="welcome"><div class="section-label">Первый проект</div><h2>Что нужно сделать?</h2><p>Опишите результат. Arteliq разделит работу на задачи, назначит исполнителей и проведёт независимую проверку.</p><button class="primary" data-act="new">Создать проект</button></section></div>"#);
        view(&head);
        return;
    }
    let active = rows.iter().map(|v| n(&v["active_workers"])).sum::<u64>();
    let tokens = rows
        .iter()
        .map(|v| n(&v["efficiency"]["tokens"]))
        .sum::<u64>();
    let count = cases(total as u64, "проект", "проекта", "проектов");
    let mut filters = String::new();
    for (key, name, n) in [
        ("", "Все", total),
        ("live", "В работе", running),
        ("done", "Готово", done),
        ("attention", "Требуют внимания", needs),
    ] {
        if n == 0 && filter != key {
            continue;
        }
        filters.push_str(&format!(r#"<button data-act="filter" data-id="{key}" class="pill-filter" aria-pressed="{}">{name} <span>{n}</span></button>"#,filter==key))
    }
    head.push_str(&format!(r#"<div class="kpis">
    <button class="kpi" data-act="filter" data-id="attention"><b class="{}">{needs}</b><span>Нужно внимание</span></button>
    <button class="kpi" data-act="filter" data-id="live"><b>{running}</b><span>В работе</span></button>
    <div class="kpi dev"><b>{active}</b><span>Активные воркеры</span></div>
    <div class="kpi dev"><b>{}</b><span>Токены без кеша</span></div></div>
    <section class="portfolio-list" aria-label="Проекты"><div class="section-label">{total} {count}</div>
    <div class="flow project-tools">{filters}<input type="search" id="project-search" aria-label="Поиск по проектам" placeholder="Поиск по проектам" value="{}"></div>
    <div id="project-cards" class="grid"></div></section></div>"#,if needs>0{"bad-text"}else{""},group(tokens),h(&search)));
    let focused = doc()
        .active_element()
        .is_some_and(|x| x.id() == "project-search");
    view(&head);
    cards();
    if focused {
        focus("project-search")
    }
}
fn select(r: &V, filter: &str, query: &str) -> bool {
    let match_filter = match filter {
        "done" => r["status"] == "done",
        "live" => yes(&r["live"]),
        "attention" => needs_attention(r),
        _ => true,
    };
    match_filter
        && (query.is_empty()
            || [&r["name"], &r["goal"], &r["slug"]]
                .iter()
                .any(|v| t(v).to_lowercase().contains(query)))
}
fn cards() {
    let time = now();
    let body = with(|s| {
        let query = s.search.trim().to_lowercase();
        let mut rows = a(&s.data)
            .iter()
            .filter(|r| select(r, &s.filter, &query))
            .collect::<Vec<_>>();
        rows.sort_by_key(|r| (!yes(&r["live"]), !needs_attention(r)));
        rows.into_iter().map(|r| card(r, time)).collect::<String>()
    });
    if body.is_empty() {
        html(
            "project-cards",
            r#"<div class="sheet">Подходящих проектов нет. <button data-act="filter" data-id="clear" class="ghost">Сбросить фильтры</button></div>"#,
        )
    } else {
        html("project-cards", &body)
    }
}
pub fn filter(key: &str) {
    change(|s| {
        if key == "clear" {
            s.filter.clear();
            s.search.clear()
        } else if s.filter == key {
            s.filter.clear()
        } else {
            s.filter = key.into()
        }
    });
    draw()
}
pub fn search() {
    change(|s| s.search = value("project-search"));
    cards()
}
fn card(r: &V, time: f64) -> String {
    let id = enc(t(&r["slug"]));
    let title = if t(&r["name"]).is_empty() {
        h(&limited(t(&r["goal"]), 90))
    } else {
        e(&r["name"])
    };
    let total = n(&r["tasks_total"]);
    let done = n(&r["tasks_done"]);
    let status = t(&r["status"]);
    let current = if yes(&r["live"]) && !t(&r["stage"]).is_empty() {
        t(&r["stage"])
    } else {
        status
    };
    let mut workers = String::new();
    for worker in a(&r["workers"]).iter().take(5) {
        let name = t(&worker["name"]);
        workers.push_str(&format!(
            r#"<span class="person">{} {}</span>"#,
            avatar(name),
            h(name)
        ))
    }
    if a(&r["workers"]).len() > 5 {
        workers.push_str(&format!(
            "<span class=\"person\">+{}</span>",
            a(&r["workers"]).len() - 5
        ))
    }
    let progress = if total > 0 {
        format!(
            "Выполнено {} из {} {}",
            done,
            total,
            cases(total, "задачи", "задач", "задач")
        )
    } else if needs_attention(r) {
        "План ещё не составлен. Откройте причину остановки.".into()
    } else {
        "Подготовка плана".into()
    };
    let last = if status == "done" {
        "Цель достигнута".into()
    } else if needs_attention(r) {
        if !a(&r["attention"]).is_empty() {
            "Нужен ваш ответ".into()
        } else {
            "Требуется действие".into()
        }
    } else {
        h(&limited(t(&r["last_event"]["text"]), 100))
    };
    let when = ago(&r["updated_at"], time);
    let stats = if dev() {
        format!(
            r#"<div class="quiet">{} токенов · {} запросов · {}</div>"#,
            group(n(&r["efficiency"]["tokens"])),
            n(&r["usage"]["requests"]),
            cash(&r["cost_usd"])
        )
    } else {
        String::new()
    };
    let percent = (val(&r["progress"]) * 100.).clamp(0., 100.).round();
    let color = match status {
        "done" => "ok",
        "waiting_human" | "error" => "bad",
        _ => "run",
    };
    format!(
        r##"<a class="pcard" href="#/p/{id}"><div class="top"><span class="nm">{title}</span>{}</div>
    <div class="meter" role="progressbar" aria-valuenow="{percent}" aria-valuemin="0" aria-valuemax="100" aria-label="Прогресс"><span style="width:{percent}%;background:var(--{color})"></span></div>
    <span class="quiet">{progress}</span><div class="flow people">{workers}</div>{stats}
    <div class="quiet card-last">{last} · {when}</div></a>"##,
        badge(current)
    )
}
