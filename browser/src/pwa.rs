//! Cache only public static assets. Sessions, owner data, previews and POST
//! requests are always fetched from the server.
use wasm_bindgen::{JsCast, prelude::*};
use wasm_bindgen_futures::JsFuture;
use web_sys::{Cache, Request, Response, ServiceWorkerGlobalScope};
const KEY: &str = "arteliq-browser-0.2.0";
fn worker() -> ServiceWorkerGlobalScope {
    js_sys::global().unchecked_into()
}
async fn cache() -> Result<Cache, JsValue> {
    JsFuture::from(worker().caches()?.open(KEY))
        .await?
        .dyn_into()
}
#[wasm_bindgen]
pub async fn install() -> Result<(), JsValue> {
    if let Ok(c) = cache().await {
        for name in [
            "/static/app.css",
            "/static/boot.js",
            "/static/dashboard.js",
            "/static/dashboard_bg.wasm",
            "/static/favicon.svg",
            "/static/fonts/fonts.css",
            "/manifest.webmanifest",
        ] {
            let _ = JsFuture::from(c.add_with_str(name)).await;
        }
    }
    JsFuture::from(worker().skip_waiting()?).await?;
    Ok(())
}
#[wasm_bindgen]
pub async fn activate() -> Result<(), JsValue> {
    let w = worker();
    let caches = w.caches()?;
    let names = JsFuture::from(caches.keys()).await?;
    for name in js_sys::Array::from(&names)
        .iter()
        .filter_map(|x| x.as_string())
    {
        if name != KEY && (name.starts_with("artel-shell-") || name.starts_with("arteliq-browser-"))
        {
            let _ = JsFuture::from(caches.delete(&name)).await;
        }
    }
    JsFuture::from(w.clients().claim()).await?;
    Ok(())
}
#[wasm_bindgen]
pub async fn fetch_asset(request: Request) -> Result<JsValue, JsValue> {
    let w = worker();
    let loc = web_sys::Url::new(&request.url())?;
    let public = request.method() == "GET"
        && loc.origin() == w.origin()
        && (loc.pathname().starts_with("/static/") || loc.pathname() == "/manifest.webmanifest");
    let result = JsFuture::from(w.fetch_with_request(&request)).await;
    if !public {
        return result;
    }
    let Ok(c) = cache().await else { return result };
    match result {
        Ok(value) => {
            if let Some(r) = value.dyn_ref::<Response>()
                && r.ok()
                && !r.redirected()
                && let Ok(copy) = r.clone()
            {
                let _ = JsFuture::from(c.put_with_request(&request, &copy)).await;
            }
            Ok(value)
        }
        Err(e) => {
            let cached = JsFuture::from(c.match_with_request(&request)).await?;
            if cached.is_undefined() {
                Err(e)
            } else {
                Ok(cached)
            }
        }
    }
}
