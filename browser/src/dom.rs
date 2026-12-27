use crate::common::*;
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{
    Document, Element, Event, EventTarget, HtmlDialogElement, HtmlElement, Request, RequestInit,
    Response, Window,
};
pub type Ui<T = ()> = Result<T, String>;
pub fn win() -> Window {
    web_sys::window().expect("window")
}
pub fn doc() -> Document {
    win().document().expect("document")
}
pub fn by(id: &str) -> Option<Element> {
    doc().get_element_by_id(id)
}
pub fn query(sel: &str) -> Option<Element> {
    doc().query_selector(sel).ok().flatten()
}
pub fn all(sel: &str, mut f: impl FnMut(Element)) {
    if let Ok(list) = doc().query_selector_all(sel) {
        for i in 0..list.length() {
            if let Some(e) = list.item(i).and_then(|n| n.dyn_into::<Element>().ok()) {
                f(e)
            }
        }
    }
}
pub fn now() -> f64 {
    js_sys::Date::now() / 1000.
}
pub fn text(id: &str, txt: &str) {
    if let Some(e) = by(id) {
        e.set_text_content(Some(txt))
    }
}
pub fn html(id: &str, body: &str) {
    if let Some(e) = by(id) {
        e.set_inner_html(body)
    }
}
pub fn attr(id: &str, k: &str, v: &str) {
    if let Some(e) = by(id) {
        let _ = e.set_attribute(k, v);
    }
}
pub fn class(e: &Element, name: &str, on: bool) {
    let _ = e.class_list().toggle_with_force(name, on);
}
pub fn toggle(id: &str, name: &str, on: bool) {
    if let Some(e) = by(id) {
        class(&e, name, on)
    }
}
pub fn visible(id: &str, on: bool) {
    if let Some(e) = by(id) {
        let _ = e.toggle_attribute_with_force("hidden", !on);
    }
}
pub fn style(id: &str, name: &str, val: &str) {
    if let Some(e) = by(id).and_then(|e| e.dyn_into::<HtmlElement>().ok()) {
        let _ = e.style().set_property(name, val);
    }
}
pub fn disabled(id: &str, on: bool) {
    if let Some(e) = by(id) {
        let _ = e.toggle_attribute_with_force("disabled", on);
    }
}
pub fn focus(id: &str) {
    if let Some(e) = by(id).and_then(|e| e.dyn_into::<HtmlElement>().ok()) {
        let _ = e.focus();
    }
}
pub fn property(e: &JsValue, key: &str) -> JsValue {
    js_sys::Reflect::get(e, &key.into()).unwrap_or_default()
}
pub fn value(id: &str) -> String {
    by(id)
        .and_then(|e| property(&e, "value").as_string())
        .unwrap_or_default()
}
pub fn set(id: &str, s: &str) {
    if let Some(e) = by(id) {
        let _ = js_sys::Reflect::set(&e, &"value".into(), &s.into());
    }
}
pub fn on(id: &str) -> bool {
    by(id)
        .and_then(|e| property(&e, "checked").as_bool())
        .unwrap_or(false)
}
pub fn save(key: &str, value: &str) {
    if let Ok(Some(store)) = win().local_storage() {
        let _ = store.set_item(key, value);
    }
}
pub fn saved(key: &str) -> String {
    win()
        .local_storage()
        .ok()
        .flatten()
        .and_then(|s| s.get_item(key).ok())
        .flatten()
        .unwrap_or_default()
}
pub fn event(target: &EventTarget, name: &str, f: impl FnMut(Event) + 'static) {
    let handler = Closure::<dyn FnMut(Event)>::new(f);
    if target
        .add_event_listener_with_callback(name, handler.as_ref().unchecked_ref())
        .is_ok()
    {
        handler.forget()
    }
}
pub fn el(event: &Event) -> Option<Element> {
    event.target()?.dyn_into::<Element>().ok()
}
pub fn closest(event: &Event, sel: &str) -> Option<Element> {
    el(event)?.closest(sel).ok().flatten()
}
pub fn later(ms: i32, f: impl FnOnce() + 'static) {
    let cb = Closure::once_into_js(f);
    let _ = win().set_timeout_with_callback_and_timeout_and_arguments_0(cb.unchecked_ref(), ms);
}
pub fn repeat(ms: i32, f: impl FnMut() + 'static) {
    let cb = Closure::<dyn FnMut()>::new(f);
    if win()
        .set_interval_with_callback_and_timeout_and_arguments_0(cb.as_ref().unchecked_ref(), ms)
        .is_ok()
    {
        cb.forget();
    }
}
pub fn task(f: impl Future<Output = Ui> + 'static) {
    spawn_local(async move {
        if let Err(msg) = f.await {
            toast(&msg, true)
        }
    })
}
pub fn toast(msg: &str, bad: bool) {
    if msg.trim().is_empty() {
        return;
    }
    let Some(root) = by("toasts") else {
        text("err", msg);
        return;
    };
    if let Ok(node) = doc().create_element("div") {
        node.set_class_name(if bad { "notice-pop bad" } else { "notice-pop" });
        node.set_text_content(Some(msg));
        let _ = node.set_attribute("role", if bad { "alert" } else { "status" });
        let _ = root.append_child(&node);
        later(if bad { 7200 } else { 3700 }, move || node.remove())
    }
}
pub fn hash() -> String {
    win().location().hash().unwrap_or_default()
}
pub fn go(path: &str) {
    let _ = win().location().set_hash(path);
}
pub fn dialog() -> Option<HtmlDialogElement> {
    by("dlg")?.dyn_into().ok()
}
pub fn modal(title: &str, body: &str) {
    html(
        "dlgbody",
        &format!(
            r#"<button type="button" class="modal-x ghost" data-act="close" aria-label="Закрыть">×</button><h2 id="dlg-title">{}</h2>{body}"#,
            h(title)
        ),
    );
    attr("dlg", "aria-labelledby", "dlg-title");
    if let Some(d) = dialog() {
        if !d.open() {
            let _ = d.show_modal();
        }
        d.set_scroll_top(0);
    }
}
pub fn close() {
    if let Some(d) = dialog() {
        d.close();
        html("dlgbody", "")
    }
}
pub fn confirm(message: &str) -> bool {
    win().confirm_with_message(message).unwrap_or(false)
}
pub async fn response(path: &str, body: Option<V>) -> Ui<(u16, V)> {
    if !path.starts_with("/api/") {
        return Err("Некорректный путь запроса".into());
    }
    let init = RequestInit::new();
    init.set_credentials(web_sys::RequestCredentials::SameOrigin);
    if let Some(v) = body.as_ref() {
        init.set_method("POST");
        init.set_body(&v.to_string().into());
    }
    let req =
        Request::new_with_str_and_init(path, &init).map_err(|_| "Не удалось создать запрос")?;
    if body.is_some() {
        req.headers()
            .set("Content-Type", "application/json")
            .map_err(|_| "Ошибка заголовка")?;
    }
    let r = JsFuture::from(win().fetch_with_request(&req))
        .await
        .map_err(|_| "Нет связи с Arteliq")?
        .dyn_into::<Response>()
        .map_err(|_| "Нет ответа")?;
    let code = r.status();
    if code == 401 && path != "/api/auth/login" && by("token").is_none() {
        let _ = win().location().replace("/login");
        return Err("Войдите ещё раз".into());
    }
    let txt = JsFuture::from(r.text().map_err(|_| "Ошибка ответа")?)
        .await
        .map_err(|_| "Чтение прервано")?
        .as_string()
        .unwrap_or_default();
    let v = serde_json::from_str(&txt)
        .map_err(|_| format!("Не удалось прочитать ответ сервера ({code})"))?;
    Ok((code, v))
}
fn checked(result: (u16, V)) -> Ui<V> {
    let (code, v) = result;
    if (200..300).contains(&code) {
        Ok(v)
    } else {
        Err(v["error"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Сервер вернул код {code}")))
    }
}
pub async fn get(path: &str) -> Ui<V> {
    checked(response(path, None).await?)
}
pub async fn post(path: &str, data: V) -> Ui<V> {
    checked(response(path, Some(data)).await?)
}
pub fn open_url(url: &str) {
    if (url.starts_with('/') && !url.starts_with("//") && !url.contains('\\'))
        || url.starts_with("https://")
        || url.starts_with("http://127.0.0.1:")
    {
        let _ = win().open_with_url_and_target_and_features(url, "_blank", "noopener,noreferrer");
    }
}
pub async fn copy(s: &str) -> Ui {
    if win().is_secure_context() {
        JsFuture::from(win().navigator().clipboard().write_text(s))
            .await
            .map_err(|_| "Браузер не разрешил копирование")?;
        toast("Скопировано", false)
    } else {
        return Err("Для копирования нужен HTTPS или localhost".into());
    }
    Ok(())
}
