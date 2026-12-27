//! Arteliq dashboard. Pure presentation and route helpers are also tested on
//! the host. All DOM, browser events and application state live in Rust.
#[cfg(target_arch = "wasm32")]
mod app;
pub mod common;
#[cfg(target_arch = "wasm32")]
mod dom;
#[cfg(target_arch = "wasm32")]
mod pwa;

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn start() {
    if web_sys::window().is_some() {
        app::init()
    }
}
pub mod file_view;
pub mod project_view;
