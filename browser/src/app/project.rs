use super::*;
use crate::project_view as pv;
use std::collections::VecDeque;
use wasm_bindgen::closure::Closure;
use web_sys::{EventSource, MessageEvent};

struct Stream {
    source: EventSource,
    _message: Closure<dyn FnMut(MessageEvent)>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        self.source.set_onmessage(None);
        self.source.close();
    }
}
#[derive(Default)]
struct ProjectScreen {
    stream: Option<Stream>,
    feed: VecDeque<V>,
    scheduled: bool,
    tab: String,
    result: V,
    busy: bool,
}
thread_local! {static PROJECT:RefCell<ProjectScreen>=RefCell::new(ProjectScreen::default());}
pub fn reset() {
    PROJECT.replace(ProjectScreen {
        tab: "summary".into(),
        ..ProjectScreen::default()
    });
    files::reset()
}
pub fn search() {
    let q = value("feed-query").to_lowercase();
    let mut out = String::new();
    PROJECT.with_borrow(|s| {
        for row in s
            .feed
            .iter()
            .rev()
            .filter(|v| v.to_string().to_lowercase().contains(&q))
        {
            out.push_str(&details(
                &format!(
                    "#{} · {} · {}",
                    n(&row["seq"]),
                    t(&row["actor"]),
                    t(&row["kind"])
                ),
                row,
            ))
        }
    });
    if out.is_empty() {
        out = "<p class=\"quiet\">Новых событий по этому фильтру пока нет.</p>".to_owned()
    }
    html("event-rows", &out)
}
fn tab() -> String {
    PROJECT.with_borrow(|s| s.tab.clone())
}
fn connect(stamp: u32, seq: u64) {
    if PROJECT.with_borrow(|s| s.stream.is_some()) {
        return;
    }
    let Ok(source) = EventSource::new(&project_api(&format!("/events?after={seq}"))) else {
        return;
    };
    let handler = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if stamp != epoch() {
            return;
        }
        let schedule = PROJECT.with_borrow_mut(|s| {
            if dev()
                && let Some(v) = event
                    .data()
                    .as_string()
                    .and_then(|r| serde_json::from_str::<V>(&r).ok())
            {
                if s.feed.len() == 200 {
                    s.feed.pop_front();
                }
                s.feed.push_back(v);
            }
            !std::mem::replace(&mut s.scheduled, true)
        });
        if schedule {
            later(420, move || {
                if stamp != epoch() {
                    return;
                }
                PROJECT.with_borrow_mut(|s| s.scheduled = false);
                if by("event-rows").is_some() {
                    search()
                }
                if !doc().hidden() && !active_input() && !dialog().is_some_and(|d| d.open()) {
                    refresh()
                }
            });
        }
    });
    source.set_onmessage(Some(handler.as_ref().unchecked_ref()));
    PROJECT.with_borrow_mut(|s| {
        s.stream = Some(Stream {
            source,
            _message: handler,
        })
    })
}
pub fn tick(tick: u32) {
    let live = with(|s| yes(&s.data["live"]));
    let connected = PROJECT.with_borrow(|s| {
        s.stream
            .as_ref()
            .is_some_and(|v| v.source.ready_state() == EventSource::OPEN)
    });
    text(
        "stream-state",
        if connected {
            if live {
                "Поток подключён"
            } else {
                ""
            }
        } else {
            "Обновление по таймеру"
        },
    );
    if !connected || tick.is_multiple_of(if live { 2 } else { 6 }) {
        refresh()
    }
    if by("result-controls").is_some()
        && PROJECT.with_borrow(|s| {
            yes(&s.result["running"]) || s.result["state"] == "starting" || tick.is_multiple_of(4)
        })
    {
        task(fetch_result(epoch()))
    }
}
pub async fn load(stamp: u32) -> Ui {
    let p = get(&mq(&project_api(""))).await?;
    if stamp != epoch() {
        return Ok(());
    }
    let changed = with(|s| s.data != p || s.last.is_empty());
    connect(stamp, n(&p["seq"]));
    if !changed {
        return Ok(());
    }
    text("h1", pv::name(&p));
    doc().set_title(&format!("{} · Arteliq", pv::name(&p)));
    set_data(p);
    chat::after_open();
    if by("file-area").is_none() && by("event-rows").is_none() {
        draw()
    }
    Ok(())
}
fn draw() {
    let stamp = epoch();
    let expanded = by("contract").is_some_and(|v| v.has_attribute("open"));
    let selected = tab();
    view(&with(|s| pv::project(&s.data, &selected, s.dev, now())));
    if expanded {
        attr("contract", "open", "")
    }
    match selected.as_str() {
        "files" => task(files::mount(stamp)),
        "events" => search(),
        "summary" => {
            if PROJECT.with_borrow(|s| s.result.is_object()) {
                draw_result()
            } else {
                html("result-controls", "<h2>Результат</h2>Загрузка…")
            }
            task(fetch_result(stamp))
        }
        _ => {}
    }
}
fn draw_result() {
    html(
        "result-controls",
        &PROJECT.with_borrow(|s| pv::result(&s.result, remote())),
    )
}
async fn fetch_result(stamp: u32) -> Ui {
    if PROJECT.with_borrow(|s| s.busy) {
        return Ok(());
    }
    let result = get(&project_api("/run")).await;
    if epoch() != stamp || PROJECT.with_borrow(|s| s.busy) {
        return Ok(());
    }
    match result {
        Ok(v) => {
            if PROJECT.with_borrow_mut(|s| {
                let diff = v != s.result;
                s.result = v;
                diff
            }) {
                draw_result()
            }
        }
        Err(msg) => text("result-controls", &msg),
    }
    Ok(())
}
async fn run(action_name: &str, command: Option<String>) -> Ui {
    if PROJECT.with_borrow_mut(|s| std::mem::replace(&mut s.busy, true)) {
        return Ok(());
    }
    let stamp = epoch();
    let r = response(
        &project_api("/run"),
        Some(json!({"action":action_name,"confirmed":command.is_some(),"command":command})),
    )
    .await;
    if stamp != epoch() {
        return Ok(());
    }
    PROJECT.with_borrow_mut(|s| s.busy = false);
    let (code, v) = r?;
    if code == 428 && yes(&v["confirm"]) {
        modal(
            "Запустить приложение?",
            &format!(
                r#"<p>Проверьте команду проекта. Она будет выполнена на компьютере с Arteliq.</p><pre class="pre" id="confirm-command">{}</pre><div class="flow">{}{}</div>"#,
                e(&v["command"]),
                action("p-confirm", "", "Запустить", "primary"),
                action("close", "", "Отмена", "")
            ),
        );
        return Ok(());
    }
    if !(200..300).contains(&code) {
        return Err(v["error"]
            .as_str()
            .unwrap_or("Не удалось изменить состояние приложения")
            .into());
    }
    fetch_result(stamp).await
}
pub async fn reply() -> Ui {
    let Some(id) = by("project-reply").and_then(|v| v.get_attribute("data-task")) else {
        return Ok(());
    };
    let body = value("reply-text");
    if body.trim().is_empty() {
        focus("reply-text");
        return Ok(());
    }
    if by("reply-send").is_none_or(|v| v.has_attribute("disabled")) {
        return Ok(());
    }
    let stamp = epoch();
    disabled("reply-send", true);
    let r = post(
        &project_api(&format!("/tasks/{}/comment", enc(&id))),
        json!({"body":body.trim()}),
    )
    .await;
    if epoch() != stamp
        || by("project-reply").and_then(|v| v.get_attribute("data-task")) != Some(id)
    {
        return Ok(());
    }
    disabled("reply-send", false);
    match r {
        Ok(_) => {
            close();
            toast("Отправлено", false);
            refresh()
        }
        Err(msg) => text("reply-error", &msg),
    }
    Ok(())
}
pub async fn click(name: &str, id: &str) -> Ui {
    let stamp = epoch();
    match name {
        "p-tab" if matches!(id, "board" | "summary" | "files" | "events") => {
            if tab() != id {
                PROJECT.with_borrow_mut(|s| s.tab = id.into());
                draw()
            }
        }
        "p-task" => {
            let p = data();
            if let Some(x) = pv::find(&p, id) {
                modal(t(&x["title"]), &pv::task_body(&p, x, dev(), now()));
                if yes(&x["needs_human"]) {
                    focus("reply-text")
                }
            }
        }
        "p-worker" => {
            let p = data();
            if let Some(w) = a(&p["workers"]).iter().find(|w| w["name"] == id) {
                modal(id, &pv::worker(w))
            }
        }
        "p-why" => developer::problem(id),
        "p-run" if matches!(id, "start" | "stop") => run(id, None).await?,
        "p-confirm" => {
            let Some(command) = by("confirm-command").and_then(|v| v.text_content()) else {
                return Ok(());
            };
            close();
            run("start", Some(command)).await?
        }
        "p-folder" if !remote() => {
            let v = post(&project_api("/open-folder"), json!({})).await?;
            toast(
                if yes(&v["opened"]) {
                    "Папка открыта"
                } else {
                    t(&v["path"])
                },
                false,
            )
        }
        "p-stop" | "p-resume" => {
            let stop = name == "p-stop";
            if stop && !confirm("Остановить работу над проектом? Позже её можно продолжить.")
            {
                return Ok(());
            }
            let state = post(
                &project_api(if stop { "/stop" } else { "/resume" }),
                json!({}),
            )
            .await?;
            if stamp == epoch() {
                toast(
                    if !stop {
                        "Проект продолжен"
                    } else if yes(&state["stopped"]) {
                        "Остановка запрошена"
                    } else {
                        "Проект уже остановлен"
                    },
                    false,
                );
                refresh();
                later(950, move || {
                    if stamp == epoch() {
                        refresh()
                    }
                })
            }
        }
        _ => {}
    }
    Ok(())
}
