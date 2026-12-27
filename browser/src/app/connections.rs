//! Provider discovery never requests a model generation. Changes to a route
//! and installation of a client require separate explicit actions.
use super::*;
const CLIENTS: [(&str, &str, &str); 2] = [
    ("codex", "codex", "Codex"),
    ("claude_code", "claude", "Claude Code"),
];
fn label(id: &str) -> &str {
    match id {
        "auto" => "Автоматически",
        "native" => "Встроенный клиент API",
        "codex" => "Codex",
        "claude_code" => "Claude Code",
        "none" => "Нет доступных подключений",
        "worker" => "Исполнитель",
        "planner" => "Планировщик",
        "manager" => "Менеджер",
        "tester" => "Тестировщик",
        "reviewer" => "Ревьюер",
        "auditor" => "Аудитор",
        "doctor" => "Диагностика",
        "librarian" => "Библиотекарь",
        "refiner" => "Разбор проекта",
        "evolver" => "Эксперименты",
        "absorber" => "Анализ репозиториев",
        "intake" => "Постановка задачи",
        "concierge" => "Помощник",
        "curator" => "Куратор",
        _ => id,
    }
}
fn busy(d: &V) -> bool {
    ["codex_login", "claude_login"]
        .iter()
        .any(|k| matches!(t(&d[*k]["phase"]), "starting" | "waiting" | "checking"))
        || d["installs"]
            .as_object()
            .is_some_and(|m| m.values().any(|f| f["phase"] == "running"))
}
pub fn tick(tick: u32) {
    if with(|s| busy(&s.data)) || tick.is_multiple_of(20) && !changed() {
        refresh()
    }
}
fn install(row: &V, client: &str, installed: bool, managed: bool) -> String {
    let mut out = String::new();
    let r = &row["installs"][client];
    if r["phase"] == "running" {
        out.push_str("<p>Идёт установка…</p>")
    } else if !installed {
        out.push_str(&action("provider-install", client, "Установить", "primary"))
    } else if managed {
        out.push_str(&action("provider-uninstall", client, "Удалить", "ghost"))
    }
    if r["error"].is_string() {
        out.push_str(&format!("<p class=\"bad-text\">{}</p>", e(&r["error"])))
    }
    if !a(&r["log"]).is_empty() {
        out.push_str(&details("Журнал установки", &r["log"]))
    }
    out
}
fn client_card(d: &V, rt: &str, client: &str, title: &str) -> String {
    let c = &d[rt];
    let login = &d[format!("{client}_login")];
    let installed = yes(&c["installed"]);
    let connected = yes(&c["logged_in"]);
    let phase = t(&login["phase"]);
    let mut out = format!(
        r#"<section class="sheet"><div class="split-row"><h2>{title}</h2><span class="{}">{}</span></div><p class="quiet">{} {}</p>"#,
        if connected { "connect-ok" } else { "quiet" },
        if connected {
            "Подключён"
        } else if installed {
            "Требуется вход"
        } else {
            "Клиент не найден"
        },
        e(&c["version"]),
        if connected {
            String::new()
        } else {
            e(&c["detail"])
        }
    );
    if matches!(phase, "starting" | "waiting" | "checking") {
        if phase == "waiting" {
            out.push_str(&format!(
                r#"<div class="flow">{}{}</div>"#,
                action("provider-link", client, "Открыть вход ↗", "primary"),
                action("provider-cancel", client, "Отменить", "")
            ));
            if client == "codex" {
                out.push_str(&format!(r#"<p>Введите одноразовый код на странице входа.</p><div class="flow"><code>{}</code>{}</div>"#,e(&login["code"]),action("provider-copy",client,"Копировать","")));
            } else {
                out.push_str(&field("claude-code", "Код авторизации", "", "password"));
                out.push_str(&action(
                    "provider-submit",
                    "claude",
                    "Подтвердить",
                    "primary",
                ))
            }
        } else {
            out.push_str("<p>Ожидаю ответ клиента…</p>");
            out.push_str(&action("provider-cancel", client, "Отменить", ""))
        }
    } else {
        if phase == "error" {
            out.push_str(&format!("<p class=\"bad-text\">{}</p>", e(&login["error"])))
        }
        out.push_str("<div class=\"flow option-actions\">");
        if installed {
            out.push_str(&if connected {
                action("provider-logout", client, "Выйти", "")
            } else {
                action("provider-login", client, "Войти", "primary")
            })
        }
        out.push_str(&install(d, client, installed, yes(&c["by_artel"])));
        out.push_str("</div>")
    }
    let until = val(&d["routing"]["limited"][rt]);
    if until > now() {
        out.push_str(&format!(
            "<p>Клиент временно исключён из маршрутизации. Осталось примерно {} мин.</p>{}",
            ((until - now()) / 60.).ceil() as u64,
            action("provider-unlimit", rt, "Снять локальную паузу", "")
        ))
    }
    out.push_str("</section>");
    out
}
fn client_cards(d: &V) -> String {
    CLIENTS
        .iter()
        .map(|(rt, c, title)| client_card(d, rt, c, title))
        .collect()
}
fn option(id: &str, name: &str, current: &str) -> String {
    format!(
        r#"<option value="{}"{}>{}</option>"#,
        h(id),
        selected(id == current),
        h(name)
    )
}
fn routes(r: &V, active: &str) -> String {
    a(&r["runtimes"])
        .iter()
        .map(|v| option(t(v), label(t(v)), active))
        .collect()
}
fn efforts(rt: &str, r: &V, model: &str, current: &str) -> String {
    let mut options = option("", "Как в клиенте", current);
    let selected_model = a(&r["catalogs"][rt]).iter().find(|m| m["id"] == model);
    let choices = selected_model.map(|m| a(&m["efforts"])).unwrap_or_default();
    let values: Vec<&str> = if !choices.is_empty() {
        choices.iter().map(t).collect()
    } else if rt == "codex" {
        vec!["minimal", "low", "medium", "high", "xhigh"]
    } else {
        vec!["low", "medium", "high", "max"]
    };
    for item in &values {
        options.push_str(&option(item, item, current))
    }
    if !current.is_empty() && !values.contains(&current) {
        options.push_str(&option(current, current, current))
    }
    options
}
fn routing(r: &V) -> String {
    let mut body = format!(
        r#"<section class="sheet" id="routing-panel"><h2>Выбор исполнителя</h2>
    <p>Автоматический выбор сейчас · <b>{}</b></p>
    <label class="field-label" for="route-runtime">По умолчанию</label><select id="route-runtime">{}</select>
    <div class="flow">"#,
        h(label(t(&r["auto_resolves_to"]))),
        routes(r, t(&r["runtime"]))
    );
    for rt in a(&r["togglable"]) {
        body.push_str(&format!(
            r#"<label class="check-row"><input type="checkbox" id="route-use-{}"{}> {}</label>"#,
            e(rt),
            checked(!a(&r["disabled_runtimes"]).contains(rt)),
            h(label(t(rt)))
        ))
    }
    body.push_str("</div><p class=\"quiet\">В автоматическом режиме Arteliq выбирает из включённых клиентов с учётом доступности.</p><div class=\"option-grid\">");
    for (rt, _, name) in CLIENTS {
        let model = t(&r["models"][rt]);
        let choices: String = a(&r["catalogs"][rt])
            .iter()
            .map(|m| option(t(&m["id"]), t(&m["name"]), ""))
            .collect();
        body.push_str(&format!(r#"<div><label class="field-label" for="route-model-{rt}">Модель {name}</label><input id="route-model-{rt}" list="models-{rt}" autocomplete="off" placeholder="По умолчанию" value="{}"><datalist id="models-{rt}">{choices}</datalist>
        <label for="route-effort-{rt}" class="field-label">Глубина рассуждений</label><select id="route-effort-{rt}">{}</select></div>"#,h(model),efforts(rt,r,model,t(&r["efforts"][rt]))));
    }
    body.push_str("</div><details class=\"fold\"><summary>Распределить по ролям</summary><div class=\"role-grid\">");
    for role in a(&r["roles"]) {
        let id = t(role);
        let active = t(&r["runtime_by_role"][id]);
        body.push_str(&format!(
            r#"<label>{}<select id="route-role-{}">{}{}</select></label>"#,
            h(label(id)),
            h(id),
            option("", "По умолчанию", active),
            routes(r, active)
        ))
    }
    body.push_str("</div></details><div class=\"flow option-actions\"><button type=\"button\" class=\"primary\" id=\"route-save\" data-act=\"provider-route\">Сохранить выбор</button><span class=\"quiet\" role=\"status\" id=\"route-status\"></span></div></section>");
    body
}
fn route_values(r: &V) -> V {
    let mut disabled = Vec::new();
    let mut roles = json!({});
    for rt in a(&r["togglable"]) {
        if !on(&format!("route-use-{}", t(rt))) {
            disabled.push(rt)
        }
    }
    for role in a(&r["roles"]) {
        let id = t(role);
        let entry = value(&format!("route-role-{id}"));
        if !entry.is_empty() {
            roles[id] = json!(entry)
        }
    }
    let mut models = json!({});
    let mut efforts = json!({});
    for (rt, _, _) in CLIENTS {
        let model = value(&format!("route-model-{rt}"));
        let effort = value(&format!("route-effort-{rt}"));
        // An unavailable historical model must not prevent changing another client.
        if t(&r["models"][rt]) != model.trim() {
            models[rt] = json!(model.trim())
        }
        if t(&r["efforts"][rt]) != effort {
            efforts[rt] = json!(effort)
        }
    }
    json!({"runtime":value("route-runtime"),"disabled_runtimes":disabled,"runtime_by_role":roles,"models":models,"efforts":efforts})
}
pub fn change_route(id: &str) {
    if page() != "providers" {
        return;
    }
    if id.starts_with("route-") {
        attr("routing-panel", "data-dirty", "yes");
        text("route-status", "Изменения ещё не сохранены");
    }
    if id.starts_with("em-") {
        attr("embedding-panel", "data-dirty", "yes")
    }
    if let Some(rt) = id.strip_prefix("route-model-") {
        let model = value(id);
        let effort_id = format!("route-effort-{rt}");
        let v = with(|s| {
            let r = &s.data["routing"];
            let current = a(&r["catalogs"][rt])
                .iter()
                .find(|m| m["id"] == model)
                .map_or("", |m| t(&m["default_effort"]));
            efforts(rt, r, &model, current)
        });
        html(&effort_id, &v)
    }
}
fn changed() -> bool {
    query("#view [data-dirty]").is_some()
}
fn embeddings(d: &V) -> String {
    let em = &d["embeddings"];
    let modes: String = [
        ("auto", "Автоматически"),
        ("off", "Только текстовый поиск"),
        ("local", "Локальная модель"),
        ("http", "HTTP-сервер"),
    ]
    .into_iter()
    .map(|(id, name)| option(id, name, t(&em["backend"])))
    .collect();
    let dims: String = ["128", "256", "512", "768"]
        .iter()
        .map(|size| option(size, size, &n(&em["dim"]).to_string()))
        .collect();
    format!(
        r#"<h2>Поиск по смыслу</h2><p>Состояние · <b>{}</b></p><div class="flow">{}</div>
    <div class="option-grid"><div><label class="field-label" for="em-mode">Режим</label><select id="em-mode">{modes}</select></div><div><label class="field-label" for="em-dim">Размерность</label><select id="em-dim">{dims}</select></div></div>
    <details class="fold"><summary>Настройки HTTP-сервера</summary>{}{}{}<p class="quiet">Для доступа укажите имя переменной окружения с ключом. Пустое поле сохранит текущую настройку.</p></details>
    <div class="flow option-actions">{}{}<span id="em-message" role="status" class="quiet">{}</span></div>"#,
        fmt(&em["active"]),
        install(
            d,
            "embeddings",
            yes(&em["installed"]),
            yes(&em["installed"])
        ),
        field("em-url", "URL", t(&em["url"]), "url"),
        field("em-model", "Модель", t(&em["http_model"]), "text"),
        field("em-env", "Имя переменной окружения", "", "text"),
        action("provider-embeddings", "", "Сохранить", "primary"),
        action("provider-test", "", "Проверить поиск", ""),
        e(&em["error"])
    )
}
fn telegram(tg: &V) -> String {
    if !yes(&tg["token_set"]) {
        return format!(
            "<h2>Telegram</h2><p>Для подключения бота задайте <code>{}</code> в окружении Arteliq и перезапустите приложение.</p>",
            e(&tg["token_env"])
        );
    }
    let msg = if tg["code"].is_string() {
        format!(
            "<p>Отправьте в личный чат с ботом <code>/pair {}</code>. Код действует 15 минут.</p>",
            e(&tg["code"])
        )
    } else {
        String::new()
    };
    format!(
        "<h2>Telegram</h2><p>Привязано чатов · {}</p>{msg}{}",
        n(&tg["paired"]),
        action("provider-pair", "", "Получить новый код", "")
    )
}
fn page_view(d: &V) -> String {
    let keys: String = a(&d["keys"])
        .iter()
        .map(|row| {
            line(
                t(&row["label"]),
                &format!(
                    "<code>{}</code> · {}",
                    e(&row["env"]),
                    if yes(&row["set"]) {
                        "задан"
                    } else {
                        "нет"
                    }
                ),
            )
        })
        .collect();
    format!(
        r#"<div class="wrap stack-gap"><div class="split-row"><div class="page-title">Подключения</div>{}</div>
    <div class="option-grid" id="provider-clients">{}</div>{}
    <section class="sheet" id="embedding-panel">{}</section>
    <div class="option-grid"><section class="sheet"><h2>Ключи API</h2>{keys}<p class="quiet">Ключи читаются из окружения сервера. В панель передаётся только признак их наличия.</p></section>
    <div class="stack-gap"><section id="telegram" class="sheet">{}</section>
    <section class="sheet"><h2>Изоляция команд</h2><p>{}</p>{}</section></div></div></div>"#,
        action("provider-reload", "", "Обновить статус", ""),
        client_cards(d),
        routing(&d["routing"]),
        embeddings(d),
        telegram(&d["tg"]),
        e(&d["sandbox"]["message"]),
        action("isolation", "", "Подробнее", "")
    )
}
pub async fn load(stamp: u32) -> Ui {
    let mut next = get("/api/providers").await?;
    next["tg"] = get("/api/telegram").await?;
    if stamp != epoch() || with(|s| s.data == next && !s.last.is_empty()) {
        return Ok(());
    }
    if by("provider-clients").is_some() && (changed() || active_input()) {
        if doc()
            .active_element()
            .is_none_or(|v| v.id() != "claude-code")
        {
            html("provider-clients", &client_cards(&next))
        }
        if by("embedding-panel").is_some_and(|v| !v.has_attribute("data-dirty")) {
            html("embedding-panel", &embeddings(&next))
        }
        html("telegram", &telegram(&next));
        change(|s| s.last.clear())
    } else {
        view(&page_view(&next))
    }
    set_data(next);
    Ok(())
}
fn saved_panel(id: &str) {
    if let Some(panel) = by(id) {
        let _ = panel.remove_attribute("data-dirty");
    }
    change(|s| s.last.clear());
    refresh();
    refresh_ready()
}
pub async fn click(name: &str, id: &str) -> Ui {
    let stamp = epoch();
    match name {
        "provider-reload" => {
            refresh();
            refresh_ready()
        }
        "provider-route" => {
            disabled("route-save", true);
            let patch = with(|s| route_values(&s.data["routing"]));
            let result = post("/api/providers/routing", patch).await;
            if stamp != epoch() {
                return Ok(());
            }
            disabled("route-save", false);
            match result {
                Ok(r) => {
                    change(|s| s.data["routing"] = r);
                    saved_panel("routing-panel");
                    toast("Исполнители сохранены", false)
                }
                Err(msg) => text("route-status", &msg),
            }
        }
        "provider-embeddings" => {
            let mut patch = json!({"backend":value("em-mode"),"dim":value("em-dim")});
            for (key, field_id) in [
                ("url", "em-url"),
                ("model", "em-model"),
                ("api_key_env", "em-env"),
            ] {
                let input = value(field_id);
                if (key == "api_key_env" && !input.trim().is_empty())
                    || (key != "api_key_env"
                        && with(|s| {
                            t(&s.data["embeddings"]
                                [if key == "model" { "http_model" } else { key }])
                                != input.trim()
                        }))
                {
                    patch[key] = json!(input.trim())
                }
            }
            let result = post("/api/providers/embeddings", patch).await;
            if stamp != epoch() {
                return Ok(());
            }
            match result {
                Ok(_) => {
                    saved_panel("embedding-panel");
                    toast("Поиск настроен", false)
                }
                Err(msg) => text("em-message", &msg),
            }
        }
        "provider-test" => {
            text("em-message", "Проверяю сохранённые настройки…");
            let r = post("/api/providers/embeddings/test", json!({})).await?;
            if stamp == epoch() {
                text(
                    "em-message",
                    &format!(
                        "{} · {} с · {} {}",
                        t(&r["how"]),
                        val(&r["seconds"]),
                        t(&r["top"]),
                        t(&r["error"])
                    ),
                )
            }
        }
        "provider-pair" => {
            let v = post("/api/telegram/pair", json!({})).await?;
            if stamp == epoch() {
                change(|s| s.data["tg"]["code"] = v["code"].clone());
                html("telegram", &with(|s| telegram(&s.data["tg"])))
            }
        }
        "provider-copy" => {
            let code = with(|s| t(&s.data["codex_login"]["code"]).to_owned());
            copy(&code).await?
        }
        "provider-link" => {
            let url = with(|s| t(&s.data[format!("{id}_login")]["url"]).to_owned());
            if url.starts_with("https://") {
                open_url(&url)
            }
        }
        "provider-login" | "provider-cancel" | "provider-submit" | "provider-logout"
        | "provider-install" | "provider-uninstall" | "provider-unlimit" => {
            let mut body = json!({});
            let endpoint = match name {
                "provider-submit" => {
                    let code = value("claude-code");
                    if code.trim().is_empty() {
                        focus("claude-code");
                        return Ok(());
                    }
                    body["code"] = json!(code.trim());
                    "claude/code".into()
                }
                "provider-logout" => {
                    if !confirm("Завершить сеанс в клиенте на сервере Arteliq?")
                    {
                        return Ok(());
                    }
                    format!("{}/logout", enc(id))
                }
                "provider-install" => {
                    if !confirm("Скачать и установить компонент в каталог Arteliq?")
                    {
                        return Ok(());
                    }
                    format!("install/{}", enc(id))
                }
                "provider-uninstall" => {
                    if !confirm("Удалить компонент, установленный через Arteliq?")
                    {
                        return Ok(());
                    }
                    format!("uninstall/{}", enc(id))
                }
                "provider-unlimit" => format!("unlimit/{}", enc(id)),
                "provider-login" => format!("{}/login", enc(id)),
                _ => format!("{}/cancel", enc(id)),
            };
            let r = post(&format!("/api/providers/{endpoint}"), body).await?;
            if stamp == epoch() {
                if name == "provider-submit" {
                    set("claude-code", "")
                }
                if let Some(detail) = r["detail"].as_str() {
                    toast(detail, r["ok"] == false)
                }
                refresh();
                refresh_ready();
                later(850, move || {
                    if epoch() == stamp {
                        refresh()
                    }
                })
            }
        }
        _ => {}
    }
    Ok(())
}
