use crate::{common::*, dom::*};
use std::cell::{Cell, RefCell};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{Event, KeyboardEvent};
mod chat;
mod connections;
mod developer;
mod files;
mod portfolio;
mod project;
mod settings;
#[derive(Default)]
struct Store {
    page: String,
    slug: String,
    data: V,
    ready: V,
    remote: bool,
    dev: bool,
    last: String,
    filter: String,
    search: String,
    tick: u32,
    loading: bool,
}
thread_local! {
    static APP:RefCell<Store>=RefCell::new(Store::default());
    static EPOCH:Cell<u32>=const{Cell::new(0)};
    static INSTALL:RefCell<Option<Event>>=const{RefCell::new(None)};
}
fn with<T>(f: impl FnOnce(&Store) -> T) -> T {
    APP.with_borrow(f)
}
fn change<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    APP.with_borrow_mut(f)
}
fn page() -> String {
    with(|s| s.page.clone())
}
fn slug() -> String {
    with(|s| s.slug.clone())
}
fn dev() -> bool {
    with(|s| s.dev)
}
fn remote() -> bool {
    with(|s| s.remote)
}
fn epoch() -> u32 {
    EPOCH.get()
}
fn set_data(data: V) {
    change(|s| s.data = data)
}
fn data() -> V {
    with(|s| s.data.clone())
}
fn mq(url: &str) -> String {
    if dev() {
        url.to_owned()
    } else {
        format!(
            "{url}{}mode=user",
            if url.contains('?') { "&" } else { "?" }
        )
    }
}
fn project_api(path: &str) -> String {
    format!("/api/projects/{}{path}", enc(&slug()))
}
fn active_input() -> bool {
    doc().active_element().is_some_and(|x| {
        matches!(x.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT")
            && x.id() != "project-search"
    })
}
fn view(body: &str) {
    let changed = change(|s| {
        if s.last == body {
            return false;
        }
        s.last = body.into();
        true
    });
    if changed {
        html("view", body)
    }
}
fn render_new() {
    modal(
        "Новый проект",
        r#"<form id="new-project"><label for="goal">Что нужно сделать?</label>
    <textarea id="goal" rows="6" placeholder="Опишите результат, ограничения и способ проверки" required></textarea>
    <label for="pname">Название <span class="quiet">по желанию</span></label>
    <input id="pname" maxlength="120" autocomplete="off">
    <p class="quiet">Arteliq составит план, распределит задачи и проверит результат.</p>
    <p class="bad-text" id="new-error" role="alert"></p><div class="flow">
    <button type="submit" id="go" class="primary">Запустить</button>
    <button type="button" data-act="close">Отмена</button></div></form>"#,
    );
    focus("goal")
}
async fn submit_new() -> Ui {
    let goal = value("goal");
    if goal.trim().is_empty() {
        focus("goal");
        return Ok(());
    }
    if by("go").is_none_or(|e| e.has_attribute("disabled")) {
        return Ok(());
    }
    text("new-error", "");
    disabled("go", true);
    text("go", "Запускаю…");
    let result = post(
        "/api/projects",
        json!({"goal":goal.trim(),"name":value("pname").trim()}),
    )
    .await;
    match result {
        Ok(v) if v["slug"].is_string() => {
            close();
            go(&format!("/p/{}", enc(t(&v["slug"]))));
        }
        other => {
            disabled("go", false);
            text("go", "Запустить");
            text(
                "new-error",
                &other
                    .err()
                    .unwrap_or_else(|| "Не удалось создать проект".into()),
            );
        }
    }
    Ok(())
}
fn theme(value: &str) {
    let (key, name, icon) = match value {
        "light" => (
            "light",
            "Светлая",
            r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2m0 16v2M2 12h2m16 0h2M5 5l1 1m12 12 1 1M5 19l1-1M18 6l1-1"/>"#,
        ),
        "dark" => (
            "dark",
            "Тёмная",
            r#"<path d="M21 13A9 9 0 0 1 11 3a9 9 0 1 0 10 10Z"/>"#,
        ),
        _ => (
            "",
            "Как в системе",
            r#"<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M12 17v4m-4 0h8"/>"#,
        ),
    };
    if let Some(root) = doc().document_element() {
        if key.is_empty() {
            let _ = root.remove_attribute("data-theme");
        } else {
            let _ = root.set_attribute("data-theme", key);
        }
    }
    save("artel-theme", key);
    html(
        "theme",
        &format!(r#"<svg class="ic" viewBox="0 0 24 24">{icon}</svg>"#),
    );
    attr("theme", "title", &format!("Тема · {name}"));
    attr("theme", "aria-label", &format!("Тема · {name}"));
    set("theme-choice", key);
    if let Some(meta) = query("meta[name=theme-color]") {
        let _ = meta.set_attribute("content", if key == "dark" { "#12100D" } else { "#A94A25" });
    }
}
fn devmode(on: bool) {
    change(|s| s.dev = on);
    if let Some(body) = doc().body() {
        class(&body, "devmode", on)
    }
    save("artel-dev", if on { "1" } else { "0" });
}
fn auth(s: &V) {
    let remote = yes(&s["remote"]);
    change(|state| state.remote = remote);
    let loc = win().location();
    let host = loc.hostname().unwrap_or_default();
    if yes(&s["insecure"])
        && loc.protocol().as_deref() != Ok("https:")
        && !matches!(host.as_str(), "localhost" | "[::1]")
        && !host.starts_with("127.")
    {
        toggle("netwarn", "show", true);
        style("warn", "display", "block");
    }
    if remote {
        style("logout", "display", "inline-block");
    }
    if s["session_days"].is_number() {
        text("days", &fmt(&s["session_days"]))
    }
}
async fn login() -> Ui {
    let s = value("token");
    if s.trim().is_empty() || by("go").is_some_and(|e| e.has_attribute("disabled")) {
        return Ok(());
    }
    text("err", "");
    disabled("go", true);
    let result = response("/api/auth/login", Some(json!({"token":s.trim()}))).await;
    disabled("go", false);
    match result {
        Ok((200..=299, _)) => {
            set("token", "");
            let _ = win().location().replace("/");
        }
        Ok((429, v)) => text(
            "err",
            &format!(
                "Много попыток. Повторите через {} мин.",
                n(&v["retry_after"]).max(1).div_ceil(60)
            ),
        ),
        Ok((401, _)) => text("err", "Неверный токен."),
        _ => text("err", "Войти не удалось. Проверьте подключение."),
    }
    focus("token");
    Ok(())
}
fn register() {
    if !win().is_secure_context() {
        return;
    }
    let nav = win().navigator();
    if property(&nav, "serviceWorker").is_undefined() {
        return;
    }
    let opts = web_sys::RegistrationOptions::new();
    opts.set_type("module");
    let p = nav.service_worker().register_with_options("/sw.js", &opts);
    spawn_local(async move {
        let _ = JsFuture::from(p).await;
    });
}
fn navigate() {
    EPOCH.set(epoch().wrapping_add(1));
    let url = hash();
    let (name, id) = screen(&url);
    let show_new = name == "new";
    let name = if show_new { "portfolio" } else { name };
    if show_new && let Ok(history) = win().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some("#/portfolio"));
    }
    project::reset();
    close();
    change(|s| {
        s.page = name.to_owned();
        s.slug = id;
        s.last.clear();
        s.tick = 0;
        s.loading = false;
        s.data = V::Null;
        if name != "portfolio" {
            s.filter.clear();
            s.search.clear();
        }
    });
    all("#nav a", |e| {
        let on = e.get_attribute("data-v").as_deref()
            == Some(if name == "p" { "portfolio" } else { name });
        class(&e, "on", on);
        if on {
            let _ = e.set_attribute("aria-current", "page");
        } else {
            let _ = e.remove_attribute("aria-current");
        }
    });
    text("h1", title(name));
    doc().set_title(&format!("{} · Arteliq", title(name)));
    html(
        "view",
        r#"<div class="wrap" role="status" aria-label="Загрузка"><div class="loading-bar"></div></div>"#,
    );
    win().scroll_to_with_x_and_y(0., 0.);
    refresh();
    if show_new {
        render_new()
    }
}
fn refresh() {
    if change(|s| std::mem::replace(&mut s.loading, true)) {
        return;
    }
    let stamp = epoch();
    spawn_local(async move {
        let result = match page().as_str() {
            "portfolio" => portfolio::load(stamp).await,
            "p" => project::load(stamp).await,
            "providers" => connections::load(stamp).await,
            "settings" => settings::load(stamp).await,
            other => developer::load(stamp, other).await,
        };
        if stamp != epoch() {
            return;
        }
        change(|s| s.loading = false);
        if let Err(msg) = result {
            if with(|s| s.last.is_empty()) {
                view(&format!(
                    r#"<div class="wrap"><div class="sheet"><h2>Не удалось открыть раздел</h2><p>{}</p>{}</div></div>"#,
                    h(&msg),
                    action("retry", "", "Повторить", "primary")
                ));
            } else {
                text("live", &msg)
            }
        }
    });
}
fn tick() {
    let tick = change(|s| {
        s.tick = s.tick.wrapping_add(1);
        s.tick
    });
    if doc().hidden() {
        if tick.is_multiple_of(8) {
            settings::notify_tick();
        }
        return;
    }
    if tick.is_multiple_of(12) {
        refresh_ready();
        settings::notify_tick();
    }
    if active_input() || dialog().is_some_and(|d| d.open()) {
        return;
    }
    match page().as_str() {
        "portfolio" => refresh(),
        "p" => project::tick(tick),
        "providers" => connections::tick(tick),
        "evolution" | "agents"
            if tick.is_multiple_of(3) && query("#view details[open]").is_none() =>
        {
            refresh()
        }
        _ => {}
    }
}
pub fn init() {
    std::panic::set_hook(Box::new(|e| {
        web_sys::console::error_1(&e.to_string().into())
    }));
    register();
    task(async {
        auth(&get("/api/auth/status").await?);
        Ok(())
    });
    if by("token").is_some() {
        event(&doc(), "submit", |evt| {
            evt.prevent_default();
            task(login())
        });
        focus("token");
        return;
    }
    devmode(saved("artel-dev") == "1");
    theme(&saved("artel-theme"));
    for id in [
        "newbtn", "theme", "logout", "chatbtn", "isochip", "updbtn", "instbtn",
    ] {
        attr(id, "data-act", id)
    }
    event(&win(), "beforeinstallprompt", |event| {
        event.prevent_default();
        INSTALL.with_borrow_mut(|i| *i = Some(event));
        style("instbtn", "display", "inline-block")
    });
    event(&win(), "hashchange", |_| navigate());
    event(&win(), "online", |_| refresh());
    event(&doc(), "visibilitychange", |_| {
        if !doc().hidden() {
            refresh()
        }
    });
    event(&doc(), "click", |evt| {
        if let Some(link) = closest(&evt, "[data-project-ref]") {
            evt.prevent_default();
            let get = |name: &str| link.get_attribute(name).unwrap_or_default();
            chat::follow(
                get("data-project-ref"),
                get("data-ref-kind"),
                get("data-ref-id"),
            );
            return;
        }
        let Some(item) = closest(&evt, "[data-act]") else {
            return;
        };
        if item.has_attribute("disabled") {
            return;
        }
        let name = item.get_attribute("data-act").unwrap_or_default();
        let id = item.get_attribute("data-id").unwrap_or_default();
        if name == "install" || name == "instbtn" {
            settings::install();
            return;
        }
        if name == "notify" {
            settings::notify();
            return;
        }
        evt.prevent_default();
        task(async move { click(&name, &id).await });
    });
    event(&doc(), "submit", |evt| {
        evt.prevent_default();
        if let Some(form) = el(&evt) {
            match form.id().as_str() {
                "new-project" => task(submit_new()),
                "ask-form" => task(chat::send()),
                "project-reply" => task(project::reply()),
                _ => {}
            }
        }
    });
    event(&doc(), "input", |evt| {
        let Some(item) = el(&evt) else { return };
        let id = item.id();
        match id.as_str() {
            "project-search" => portfolio::search(),
            "feed-query" => project::search(),
            "file-query" => files::search(),
            _ => developer::input(&id),
        }
    });
    event(&doc(), "change", |evt| {
        if let Some(item) = el(&evt) {
            match item.id().as_str() {
                "devmode" => {
                    devmode(on("devmode"));
                    navigate();
                }
                "theme-choice" => theme(&value("theme-choice")),
                id => {
                    developer::input(id);
                    connections::change_route(id);
                }
            }
        }
    });
    event(&doc(), "keydown", |evt| {
        let Some(k) = evt.dyn_ref::<KeyboardEvent>() else {
            return;
        };
        if k.key() == "Escape" && dialog().is_some_and(|d| !d.open()) {
            chat::hide()
        }
        if k.key() == "Enter" && (k.meta_key() || k.ctrl_key()) {
            match el(&evt)
                .unwrap_or_else(|| doc().document_element().unwrap())
                .id()
                .as_str()
            {
                "goal" => {
                    evt.prevent_default();
                    task(submit_new())
                }
                "chat-question" => {
                    evt.prevent_default();
                    task(chat::send())
                }
                "reply-text" => {
                    evt.prevent_default();
                    task(project::reply())
                }
                _ => {}
            }
        }
    });
    refresh_ready();
    settings::check_tick();
    repeat(60000, settings::check_tick);
    navigate();
    repeat(3000, tick);
}

fn isolation() {
    let s = with(|app| app.ready.clone());
    let hidden = win()
        .session_storage()
        .ok()
        .flatten()
        .and_then(|st| st.get_item("artel-iso-x").ok().flatten())
        .as_deref()
        == Some("1");
    let warn = yes(&s["unisolated"]);
    let failed = s["sandbox"]["error"].is_string();
    visible("unisolated", warn && !hidden);
    visible("isochip", warn && hidden);
    if warn {
        let msg = if failed {
            "Изоляция недоступна. Запуск команд заблокирован."
        } else {
            "Команды агентов выполняются без изоляции."
        };
        html(
            "unisolated",
            &format!(
                r#"<div class="isorow"><svg class="ic" viewBox="0 0 24 24"><path d="M12 3 3 6v6q1 6 9 10 8-4 9-10V6Z M12 8v5m0 3v.2"/></svg><b>{msg}</b>{}<span class="grow"></span><button type="button" class="x" data-act="hide-iso" aria-label="Скрыть предупреждение">×</button></div>"#,
                action("isolation", "", "Подробнее", "")
            ),
        );
    }
}
fn refresh_ready() {
    spawn_local(async {
        if let Ok(v) = get("/api/ready").await {
            let changed = change(|s| {
                let diff = s.ready["runtime"] != v["runtime"];
                s.ready = v;
                diff
            });
            isolation();
            if changed && page() == "portfolio" && data().is_array() {
                portfolio::draw();
            }
        }
    });
}
async fn click(name: &str, id: &str) -> Ui {
    match name {
        "newbtn" | "new" => render_new(),
        "theme" => theme(match saved("artel-theme").as_str() {
            "" => "light",
            "light" => "dark",
            _ => "",
        }),
        "close" => close(),
        "logout" => {
            post("/api/auth/logout", json!({})).await?;
            let _ = win().location().replace("/login");
        }
        "retry" => refresh(),
        "hide-iso" | "isochip" => {
            if let Ok(Some(st)) = win().session_storage() {
                let _ = st.set_item("artel-iso-x", if name == "hide-iso" { "1" } else { "0" });
            }
            isolation()
        }
        "isolation" => {
            let s = with(|app| app.ready["sandbox"].clone());
            modal(
                "Изоляция команд",
                &format!(
                    r#"<p>Без изоляции команда получает права пользователя, от имени которого запущен Arteliq. Запускайте только доверенные проекты.</p><p class="quiet">{}</p>{}{}"#,
                    e(if s["error"].is_string() {
                        &s["error"]
                    } else {
                        &s["note"]
                    }),
                    line("Режим", &e(&s["mode"])),
                    line("Механизм", &e(&s["backend"]))
                ),
            )
        }
        "filter" => portfolio::filter(id),
        "updbtn" => settings::click("st-update", id).await?,
        s if s.starts_with("st-") => settings::click(name, id).await?,
        s if s.starts_with("p-") => project::click(name, id).await?,
        s if s.starts_with("file-") => files::click(name, id).await?,
        s if s.starts_with("provider-") => connections::click(name, id).await?,
        s if s.starts_with("chat") => chat::click(name, id).await?,
        _ => developer::click(name, id).await?,
    }
    Ok(())
}
