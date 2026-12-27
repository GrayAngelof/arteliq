// Service worker listeners have to be attached synchronously before Wasm starts.
import init, { install, activate, fetch_asset } from "/static/dashboard.js";
const ready = init();
self.addEventListener("install", e => e.waitUntil(ready.then(install)));
self.addEventListener("activate", e => e.waitUntil(ready.then(activate)));
self.addEventListener("fetch", e => e.respondWith(ready.then(() => fetch_asset(e.request))));
