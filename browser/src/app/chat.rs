//! Assistant drawer. A suggestion is never an instruction to execute.
use super::*;
use std::collections::{HashMap, HashSet};
#[derive(Default)]
struct Chat {
    waiting: bool,
    history: bool,
    msgs: Vec<V>,
    suggestions: Vec<String>,
    receipts: HashMap<String, String>,
}
thread_local! {static CHAT:RefCell<Chat>=RefCell::new(Chat::default());}
pub fn hide() {
    if by("ask-form").is_none() {
        return;
    }
    visible("assistant", false);
    visible("chatbtn", true);
    attr("chatbtn", "aria-expanded", "false");
    focus("chatbtn")
}
fn draw() {
    let (body,waiting)=CHAT.with_borrow(|s|{
        let mut body=String::new();
        if s.msgs.is_empty()&&!s.waiting{
            body.push_str("<p>Спросите о ходе работы, блокировках или расходах по проектам. Предложенные действия требуют вашего подтверждения.</p>");
            for suggestion in &s.suggestions{body.push_str(&action("chat-suggest",suggestion,suggestion,"chat-suggest"))}
        }
        for msg in &s.msgs{
            let side=if msg["role"]=="user"{"owner"}else{"assistant"};
            body.push_str(&format!(r#"<div class="bubble {side}"><div class="plain-text">{}</div>"#,e(&msg["text"])));
            let mut shown=HashSet::new();
            for reference in a(&msg["refs"]){
                let slug=t(&reference["slug"]);
                let id=t(&reference["id"]);
                if slug.is_empty()||!shown.insert((slug,id)){continue}
                let text=reference["label"].as_str().filter(|x|!x.is_empty()).unwrap_or(slug);
                let file=if reference["type"]=="file"{" · файлы"}else{""};
                body.push_str(&format!(r##"<a class="chat-link" href="#/p/{}" data-project-ref="{}" data-ref-kind="{}" data-ref-id="{}">{}{file} →</a>"##,enc(slug),h(slug),e(&reference["type"]),h(id),h(text)))
            }
            for p in a(&msg["proposed"]){
                let id=t(&p["id"]);
                if id.is_empty(){continue}
                if let Some(label)=s.receipts.get(id){
                    body.push_str(&format!("<p class=\"quiet\">{}</p>",h(label)));
                }else{
                    body.push_str(&format!(r#"<div class="proposal"><b>{}</b><div class="flow">{}{}</div></div>"#,e(&p["label"]),action("chat-confirm",id,"Выполнить","primary"),action("chat-deny",id,"Отмена","")));
                }
            }
            body.push_str("</div>")
        }
        if s.waiting{body.push_str("<p class=\"quiet\">Проверяю проекты…</p>")}
        (body,s.waiting)
    });
    disabled("chat-send", waiting);
    html("chat-list", &body);
    if let Some(v) = by("chat-list") {
        v.set_scroll_top(v.scroll_height())
    }
}
async fn show() -> Ui {
    if by("ask-form").is_none() {
        html(
            "assistant",
            r#"<section class="chat-panel" role="dialog" aria-label="Спросить Arteliq"><div class="split-row"><h2>Спросить Arteliq</h2><button data-act="chat-close" aria-label="Закрыть чат" class="ghost">×</button></div>
            <div id="chat-list" aria-live="polite"></div>
            <form id="ask-form"><textarea id="chat-question" rows="3" aria-label="Сообщение" required placeholder="Вопрос о проектах"></textarea>
            <div class="split-row"><span class="quiet">Ctrl + Enter</span><button class="primary" id="chat-send" type="submit">Отправить</button></div></form></section>"#,
        );
    }
    visible("chatbtn", false);
    visible("assistant", true);
    attr("chatbtn", "aria-expanded", "true");
    focus("chat-question");
    if CHAT.with_borrow(|s| s.history || s.waiting) {
        return Ok(());
    }
    CHAT.with_borrow_mut(|s| s.waiting = true);
    draw();
    let r = get("/api/chat/history").await;
    CHAT.with_borrow_mut(|s| {
        s.waiting = false;
        if let Ok(v) = &r {
            s.history = true;
            s.msgs = a(&v["turns"]).to_vec();
            s.suggestions = a(&v["suggestions"])
                .iter()
                .map(|v| t(v).to_owned())
                .collect()
        }
    });
    draw();
    r.map(|_| ())
}
pub async fn ask(prefill: &str) -> Ui {
    show().await?;
    set("chat-question", prefill);
    focus("chat-question");
    Ok(())
}
pub async fn send() -> Ui {
    let q = value("chat-question");
    let q = q.trim();
    if q.is_empty() || CHAT.with_borrow(|s| s.waiting) {
        return Ok(());
    }
    CHAT.with_borrow_mut(|s| {
        s.msgs.push(json!({"role":"user","text":q}));
        s.waiting = true
    });
    set("chat-question", "");
    draw();
    let result = post("/api/chat", json!({"message":q})).await;
    CHAT.with_borrow_mut(|s| {
        s.waiting = false;
        let message = match result {
            Ok(mut v) => {
                v["text"] = v["reply"].take();
                v
            }
            Err(err) => json!({"text":err}),
        };
        s.msgs.push(message);
        if s.msgs.len() > 100 {
            s.msgs.drain(..s.msgs.len() - 100);
        }
    });
    draw();
    if by("assistant").is_some_and(|e| !e.has_attribute("hidden")) {
        focus("chat-question")
    }
    Ok(())
}
pub async fn click(name: &str, id: &str) -> Ui {
    match name {
        "chatbtn" => show().await?,
        "chat-close" => hide(),
        "chat-suggest" => {
            set("chat-question", id);
            send().await?
        }
        "chat-confirm" | "chat-deny" => {
            if CHAT.with_borrow(|s| s.receipts.contains_key(id)) {
                return Ok(());
            }
            CHAT.with_borrow_mut(|s| {
                s.receipts.insert(id.into(), "Выполняю…".into());
            });
            draw();
            let result = if name == "chat-deny" {
                "Отменено".to_owned()
            } else {
                match response("/api/chat/confirm", Some(json!({"id":id}))).await {
                    Ok((_, v)) => {
                        if yes(&v["ok"]) {
                            refresh()
                        }
                        v["label"]
                            .as_str()
                            .or(v["error"].as_str())
                            .unwrap_or("Не выполнено")
                            .to_owned()
                    }
                    Err(msg) => msg,
                }
            };
            CHAT.with_borrow_mut(|s| {
                s.receipts.insert(id.into(), result);
            });
            draw();
        }
        _ => {}
    }
    Ok(())
}
thread_local! {static TARGET:RefCell<Option<(String,String,String)>>=const{RefCell::new(None)};}
pub fn follow(slug_id: String, kind: String, id: String) {
    hide();
    let hash = format!("/p/{}", enc(&slug_id));
    TARGET.replace(Some((slug_id, kind, id)));
    if page() == "p" && slug() == TARGET.with_borrow(|v| v.as_ref().unwrap().0.clone()) {
        after_open()
    } else {
        go(&hash)
    }
}
pub fn after_open() {
    let Some((slug_id, kind, id)) = TARGET.take() else {
        return;
    };
    if slug() != slug_id {
        return;
    }
    let stamp = epoch();
    task(async move {
        if stamp != epoch() {
            return Ok(());
        }
        match kind.as_str() {
            "task" => project::click("p-task", &id).await?,
            "file" => {
                files::select(&id);
                project::click("p-tab", "files").await?;
                if by("file-preview").is_some() {
                    files::click("file-open", id.strip_prefix("shared/").unwrap_or(&id)).await?
                }
            }
            _ => {}
        }
        Ok(())
    })
}
