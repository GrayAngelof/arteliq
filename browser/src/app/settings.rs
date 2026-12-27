use super::*;
use std::collections::HashMap;
use web_sys::{Notification, NotificationOptions, NotificationPermission};

thread_local! {
    static PREVIOUS:RefCell<HashMap<String,String>>=RefCell::new(HashMap::new());
    static RESTARTING:Cell<bool>=const{Cell::new(false)};
}
pub fn install() {
    if let Some(prompt) = INSTALL.take()
        && let Ok(f) = property(&prompt, "prompt").dyn_into::<js_sys::Function>()
    {
        let _ = f.call0(&prompt);
        style("instbtn", "display", "none");
        return;
    }
    modal(
        "Установить приложение",
        r#"<p>Откройте меню браузера и выберите «Установить приложение» или «Добавить на главный экран». Если команды нет, откройте панель через localhost или HTTPS в поддерживаемом браузере.</p><p>Для работы с проектами требуется запущенный Arteliq.</p>"#,
    )
}
fn supported() -> bool {
    win().is_secure_context() && property(&win(), "Notification").is_function()
}
fn enabled() -> bool {
    saved("artel-notify") == "1"
        && supported()
        && Notification::permission() == NotificationPermission::Granted
}
fn notify_label() {
    text(
        "notify-action",
        if enabled() {
            "Выключить уведомления"
        } else {
            "Включить уведомления"
        },
    );
    disabled("notify-action", !supported());
    if !supported() {
        text(
            "notify-message",
            "Уведомления требуют поддержки браузера и HTTPS или localhost.",
        )
    }
}
pub fn notify() {
    if !supported() {
        return;
    }
    if enabled() {
        save("artel-notify", "0");
        notify_label();
        return;
    }
    if let Ok(p) = Notification::request_permission() {
        spawn_local(async move {
            let granted = JsFuture::from(p).await.is_ok()
                && Notification::permission() == NotificationPermission::Granted;
            save("artel-notify", if granted { "1" } else { "0" });
            text(
                "notify-message",
                if granted {
                    "Уведомления включены"
                } else {
                    "Разрешите уведомления в настройках сайта."
                },
            );
            notify_label();
            if granted {
                notify_tick()
            }
        })
    }
}
pub fn notify_tick() {
    if !enabled() {
        return;
    }
    spawn_local(async {
        if let Ok(rows) = get(&mq("/api/portfolio")).await {
            attention(&rows)
        }
    })
}
pub fn attention(rows: &V) {
    if !enabled() {
        return;
    }
    let mut states = HashMap::new();
    for row in a(rows) {
        let slug = t(&row["slug"]);
        let signature = if needs_attention(row) {
            format!("attention-{}", row["attention"])
        } else {
            t(&row["status"]).into()
        };
        let changed = PREVIOUS.with_borrow(|old| old.get(slug).is_some_and(|v| *v != signature));
        states.insert(slug.to_owned(), signature);
        if changed && (needs_attention(row) || row["status"] == "done") {
            let title = if row["status"] == "done" {
                "Arteliq · Проект завершён"
            } else {
                "Arteliq · Нужен ответ"
            };
            let opts = NotificationOptions::new();
            opts.set_body(t(&row["name"]));
            opts.set_tag(slug);
            opts.set_icon("/static/favicon.svg");
            let _ = Notification::new_with_options(title, &opts);
        }
    }
    PREVIOUS.replace(states);
}
pub async fn load(stamp: u32) -> Ui {
    let tz = get("/api/timezone").await?;
    let version = get("/api/version").await?;
    if stamp != epoch() {
        return Ok(());
    }
    view(&format!(
        r##"<div class="wrap stack-gap">
      <div class="page-title">Настройки</div>
      <div class="option-grid">
      <section class="sheet"><h2>Внешний вид</h2><label for="theme-choice">Тема</label>
      <select id="theme-choice"><option value="">Как в системе</option><option value="light">Светлая</option><option value="dark">Тёмная</option></select>
      <label class="check-row"><input type="checkbox" id="devmode"{}>Режим разработчика</label>
      <p class="quiet">Статистика воркеров, история проверок, журнал событий, навыки и плагины.</p></section>
      <section class="sheet"><h2>Время</h2><label for="tz">Часовой пояс</label>
      <input id="tz" value="{}" list="zones" placeholder="Как в системе">
      <datalist id="zones"><option>UTC</option><option>Europe/Moscow</option><option>Asia/Sakhalin</option><option>Asia/Vladivostok</option><option>Asia/Yekaterinburg</option><option>Asia/Novosibirsk</option><option>Europe/Kaliningrad</option></datalist>
      <div class="flow option-actions">{}<span class="quiet" id="tz-message" role="status">Сейчас {}</span></div>
      <p class="quiet">Оставьте поле пустым, чтобы использовать время системы.</p></section>
      <section class="sheet"><h2>Уведомления</h2><p id="notify-message">Когда потребуется решение или завершится проект, вы получите уведомление, пока открыта панель.</p>
      <button type="button" id="notify-action" data-act="notify">Уведомления</button>
      <div class="flow option-actions"><a href="#/providers">Telegram →</a><a href="#/failures">Отчёты о сбоях →</a></div></section>
      <section class="sheet"><h2>Приложение</h2><p>Arteliq {} · {}</p>
      <p class="quiet">Панель открывается в браузере или отдельном окне.</p>
      <div class="flow option-actions">{}{}</div></section></div></div>"##,
        checked(dev()),
        e(&tz["configured"]),
        action("st-tz", "", "Сохранить", "primary"),
        e(&tz["effective"]),
        e(&version["version"]),
        if yes(&version["remote"]) {
            "удалённый доступ"
        } else {
            "локальный доступ"
        },
        action("st-update", "", "Обновления", ""),
        action("install", "", "Установить панель", "ghost")
    ));
    set("theme-choice", &saved("artel-theme"));
    notify_label();
    Ok(())
}
fn signal(v: &V) {
    let busy = v["state"]["phase"] == "restart_pending";
    let show = busy || yes(&v["available"]);
    style(
        "updbtn",
        "display",
        if show { "inline-flex" } else { "none" },
    );
    if show {
        text(
            "updbtn",
            if busy {
                "Перезапуск…"
            } else {
                "Доступно обновление"
            },
        );
        if busy && !RESTARTING.replace(true) {
            restart(0)
        }
    }
}
fn restart(tries: u32) {
    if tries >= 150 {
        RESTARTING.set(false);
        toast(
            "Ожидается завершение текущих проектов и перезапуск Arteliq",
            false,
        );
        return;
    }
    later(2000, move || {
        spawn_local(async move {
            if get("/api/update")
                .await
                .is_ok_and(|v| v["state"]["phase"] != "restart_pending")
            {
                let _ = win().location().reload();
            } else {
                restart(tries + 1)
            }
        })
    })
}
pub fn check_tick() {
    spawn_local(async {
        if let Ok(v) = get("/api/update").await {
            signal(&v)
        }
    })
}
fn updates(v: &V) {
    signal(v);
    let mut content = line("Установлено", &e(&v["current"]));
    content.push_str(&line("Источник", &e(&v["channel"])));
    if v["remote"].is_string() {
        content.push_str(&line("Последний релиз", &e(&v["remote"])))
    }
    for msg in [&v["reason"], &v["state"]["error"], &v["notes"]] {
        if !t(msg).is_empty() {
            content.push_str(&format!("<p class=\"plain-text\">{}</p>", e(msg)))
        }
    }
    if !a(&v["running_projects"]).is_empty() {
        content.push_str("<p>Перезапуск отложится до окончания активных проектов.</p>")
    }
    content.push_str("<div class=\"flow\">");
    content.push_str(&action("st-check", "", "Проверить сейчас", ""));
    if yes(&v["can_update"]) {
        content.push_str(&action("st-apply", t(&v["remote"]), "Обновить", "primary"))
    }
    if yes(&v["can_rollback"]) {
        content.push_str(&action("st-rollback", "", "Вернуть предыдущую версию", ""))
    }
    content.push_str("</div>");
    if !a(&v["history"]).is_empty() {
        content.push_str(&details("История установок", &v["history"]))
    }
    modal("Обновления Arteliq", &content)
}
pub async fn click(name: &str, id: &str) -> Ui {
    let stamp = epoch();
    match name {
        "st-tz" => {
            let tz = value("tz");
            let result = post("/api/providers/timezone", json!({"timezone":tz.trim()})).await;
            if stamp != epoch() {
                return Ok(());
            }
            match result {
                Ok(v) => {
                    text("tz-message", &format!("Сохранено · {}", t(&v["effective"])));
                    set("tz", t(&v["configured"]))
                }
                Err(msg) => text("tz-message", &msg),
            }
        }
        "st-update" | "st-check" => {
            modal(
                "Обновления Arteliq",
                "<p id=\"update-pending\">Получаю сведения о версии…</p>",
            );
            let result = get(if name == "st-check" {
                "/api/update?check=1"
            } else {
                "/api/update"
            })
            .await;
            if stamp == epoch() && by("update-pending").is_some() {
                match result {
                    Ok(v) => updates(&v),
                    Err(msg) => text("update-pending", &msg),
                }
            }
        }
        "st-apply" | "st-rollback" => {
            let update = name == "st-apply";
            if !confirm(&if update {
                format!("Установить Arteliq {id}? После установки приложение перезапустится.")
            } else {
                "Вернуть предыдущую версию и перезапустить Arteliq?".to_owned()
            }) {
                return Ok(());
            }
            modal("Установка", "<p id=\"applying\">Проверяю сборку…</p>");
            let result = post(
                if update {
                    "/api/update/apply"
                } else {
                    "/api/update/rollback"
                },
                json!({"expected":id}),
            )
            .await;
            match result {
                Ok(_) => {
                    text("applying", "Установлено. Ожидаю перезапуска…");
                    check_tick()
                }
                Err(msg) => {
                    text("applying", &msg);
                    check_tick()
                }
            }
        }
        _ => {}
    }
    Ok(())
}
