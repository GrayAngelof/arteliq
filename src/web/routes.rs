use super::{
    State,
    files::Files,
    http::{Http, fail, ok, reply, sse, stream},
    view,
};
use crate::{Result, VERSION, analytics, project, routing, sandbox, skills::Library, util::*};
use axum::{body::Body, http::header, response::Response};
use include_dir::{Dir, include_dir};
use serde_json::json;
static UI: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/ui");
fn asset(path: &str) -> Result<Response> {
    let bytes: &'static [u8] = match path {
        "static/dashboard.js" => include_bytes!(concat!(env!("OUT_DIR"), "/dashboard.js")),
        "static/dashboard_bg.wasm" => {
            include_bytes!(concat!(env!("OUT_DIR"), "/dashboard_bg.wasm"))
        }
        _ => match UI.get_file(path) {
            Some(f) => f.contents(),
            None => return Ok(fail(404, "Not found")),
        },
    };
    let ty = match path.rsplit('.').next().unwrap_or_default() {
        "js" => "text/javascript; charset=utf-8",
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        _ => mime_guess::from_path(path)
            .first_raw()
            .unwrap_or("application/octet-stream"),
    };
    let stale = if path.ends_with(".woff2") || path.ends_with(".png") {
        "public, max-age=86400"
    } else {
        "no-cache"
    };
    let mut b = Response::builder()
        .header(header::CONTENT_TYPE, ty)
        .header(header::CACHE_CONTROL, stale)
        .header("x-frame-options", "DENY")
        .header(header::CONTENT_LENGTH, bytes.len());
    if path.ends_with(".html") {
        b=b.header("content-security-policy","default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; frame-src 'self' blob:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'");
    }
    if path == "static/sw.js" {
        b = b.header("service-worker-allowed", "/");
    }
    Ok(b.body(Body::from(bytes))?)
}
pub(super) fn get(app: &State, r: &Http, path: &[&str]) -> Result<Response> {
    let runner = &app.runner;
    let cfg = runner.config();
    let remote = app.auth.is_some();
    let user = r.q("mode") == "user";
    match path {
        [] => asset("index.html"),
        ["login"] => asset("login.html"),
        ["favicon.svg" | "favicon.ico"] => asset("static/favicon.svg"),
        [a @ ("sw.js" | "manifest.webmanifest")] => asset(&format!("static/{a}")),
        ["static", ..] => asset(&path.join("/")),
        ["api", "evolution"] => Ok(ok(crate::evolve::store::views(&cfg, remote)?)),
        ["api", "version"] => Ok(ok(
            json!({"name":"arteliq","version":VERSION,"pid":std::process::id(),"remote":remote}),
        )),
        ["api", "plugins"] => Ok(ok(crate::extensions::packages::overview(&cfg)?)),
        ["api", "update"] => {
            let mut v = runner.updater.status(&cfg, r.q("check") == "1")?;
            v["running_projects"] = json!(runner.active());
            Ok(ok(v))
        }
        ["api", "telegram"] => Ok(ok(crate::telegram::status(&cfg)?)),
        ["api", "chat", "history"] => Ok(ok(
            json!({"turns":crate::chat::history(&cfg,"dashboard")?,"suggestions":crate::chat::SUGGESTIONS}),
        )),
        ["api", "ready"] => {
            let state = sandbox::status(&cfg);
            Ok(ok(
                json!({"concierge":crate::chat::usage(&cfg),"runtime":routing::detect(&cfg),"unisolated":!flag(&state["active"]),"version":VERSION,"sandbox":state}),
            ))
        }
        ["api", "reports"] => Ok(ok(
            json!({"reports":crate::reports::load(&cfg,100)?,"settings":crate::reports::settings(&cfg),"github":crate::reports::ready(&cfg)}),
        )),
        ["api", "reports", id] => match crate::reports::get(&cfg, id) {
            Ok(v) => Ok(ok(v)),
            Err(_) => Ok(fail(404, "Нет такого отчёта")),
        },
        ["api", "doctor", id] => Ok(ok(app.doctor.get(id))),
        ["api", "providers"] => {
            let mut data = crate::providers::overview(&cfg);
            merge(
                &mut data,
                json!({"installs":app.installer.state(),"codex_login":app.codex.state(),"claude_login":app.claude.state()}),
            );
            Ok(ok(data))
        }
        ["api", "providers", "models"] => {
            Ok(ok(json!({"models":routing::catalog(&cfg,r.q("runtime"))})))
        }
        ["api", "providers", "codex", "login"] => Ok(ok(app.codex.state())),
        ["api", "providers", "claude", "login"] => Ok(ok(app.claude.state())),
        ["api", "timezone"] => Ok(ok(crate::timezone::info(&cfg))),
        ["api", "registry"] => Ok(Response::builder()
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(include_str!("../../data/harnesses.json")))?),
        ["api", "projects"] => {
            let mut items = project::list(&cfg)?;
            for item in &mut items {
                let live = runner.live(string(&item["slug"]))?;
                merge(item, live);
            }
            Ok(ok(json!(items)))
        }
        ["api", "portfolio"] => {
            let mut rows = runner.portfolio()?;
            if user {
                rows.iter_mut().for_each(view::localize);
            }
            Ok(ok(json!(rows)))
        }
        ["api", "analytics"] => Ok(ok(analytics::agents(&runner.portfolio()?))),
        ["api", "skills"] => Ok(ok(json!(Library::open(&cfg)?.list(r.q("q"))?))),
        ["api", "skills", s] => {
            let lib = Library::open(&cfg)?;
            Ok(ok(
                json!({"name":s,"text":lib.view(s,"")?,"ledger":lib.ledger(Some(s))?}),
            ))
        }
        ["api", "projects", id, tail @ ..] => {
            let Ok(p) = runner.open(id) else {
                return Ok(fail(404, "No such project"));
            };
            let rel = r.q("path");
            match tail {
                [] => Ok(ok(view::project(&p, runner, user, remote)?)),
                ["run"] => Ok(ok(crate::result_run::status(&p)?)),
                ["events"] => sse(app, r, p.log),
                ["tree"] => {
                    let since = p
                        .board
                        .list()?
                        .iter()
                        .filter_map(|t| t["started_at"].as_f64())
                        .fold(0., f64::max);
                    let mut data = Files::new(&p.shared)?.tree(since)?;
                    if !remote {
                        data["root"] = json!(p.shared);
                    }
                    Ok(ok(data))
                }
                ["files"] => {
                    let rel = if rel.is_empty() { "shared" } else { rel };
                    if rel.split('/').any(|s| s.starts_with('.')) {
                        return Ok(fail(404, "Not found"));
                    }
                    Ok(ok(Files::new(&p.root)?.listing(rel)?))
                }
                ["file"] => {
                    let Ok(mut data) = Files::new(&p.shared)?.preview(rel) else {
                        return Ok(fail(404, "Not found"));
                    };
                    if data["kind"] == "html"
                        && let Some(a) = &app.auth
                    {
                        data["preview_token"] = json!(a.preview_token(id, rel)?);
                    }
                    Ok(ok(data))
                }
                ["archive"] => stream(
                    r,
                    Files::new(&p.shared)?.archive()?,
                    &format!("{id}.zip"),
                    false,
                    true,
                ),
                ["raw"] => {
                    let Ok(f) = Files::new(&p.shared)?.open(rel) else {
                        return Ok(fail(404, "Not found"));
                    };
                    stream(r, f, rel, false, r.q("download") == "1")
                }
                ["preview", segments @ ..] => {
                    let segments = if segments.first().is_some_and(|s| s.starts_with('@')) {
                        &segments[1..]
                    } else {
                        segments
                    };
                    let name = segments.join("/");
                    let Ok(f) = Files::new(&p.shared)?.open(&name) else {
                        return Ok(fail(404, "Not found"));
                    };
                    stream(r, f, &name, true, false)
                }
                _ => Ok(fail(404, "Not found")),
            }
        }
        _ => Ok(fail(404, "Not found")),
    }
}
pub(super) fn post(app: &State, r: &Http, path: &[&str]) -> Result<Response> {
    let runner = &app.runner;
    let data = &r.body;
    let cfg = runner.config();
    match path {
        ["api", "plugins", "install"] => {
            if app.auth.is_some() {
                return Ok(fail(
                    403,
                    "Установка плагинов доступна только с этого компьютера",
                ));
            }
            Ok(ok(crate::extensions::packages::install(
                &cfg,
                string(&data["source"]),
                None,
            )?))
        }
        [
            "api",
            "plugins",
            id,
            action @ ("enable" | "disable" | "remove" | "update"),
        ] => {
            if app.auth.is_some() {
                return Ok(fail(
                    403,
                    "Изменение плагинов доступно только с этого компьютера",
                ));
            }
            Ok(ok(crate::extensions::packages::action(&cfg, id, action)?))
        }
        ["api", "update", mode @ ("apply" | "rollback")] => {
            use crate::update::Action;
            let action = if *mode == "apply" {
                Action::Update
            } else {
                Action::Rollback
            };
            // Pin the exact release shown in the confirmation dialog. The latest
            // tag may move between the check and the download.
            let expected = data["expected"].as_str().filter(|tag| !tag.is_empty());
            let v = runner.updater.apply_version(&cfg, action, expected)?;
            Ok(ok(v))
        }
        ["api", "telegram", "pair"] => {
            if !crate::telegram::configured() {
                return Ok(fail(400, "ARTEL_TELEGRAM_TOKEN не задан"));
            }
            Ok(ok(json!({"code":crate::telegram::new_code(&cfg)?})))
        }
        ["api", "chat"] | ["api", "chat", "confirm"] => {
            let session = if app.auth.is_some() {
                sha(r.sid())
            } else {
                r.client().to_string()
            };
            if !runner.chat.allow(&session) {
                return Ok(fail(429, "Подождите минуту перед следующим сообщением"));
            }
            if path.len() == 3 {
                let res = runner.chat.confirm(
                    runner,
                    "dashboard",
                    &session,
                    string(&data["id"]),
                    "dashboard",
                )?;
                return Ok(reply(if flag(&res["gone"]) { 404 } else { 200 }, res));
            }
            Ok(ok(runner.chat.respond(
                runner,
                "dashboard",
                &session,
                string(&data["message"]),
                true,
            )?))
        }
        ["api", "reports", "settings"] => Ok(ok(crate::reports::settings(
            &runner.save(crate::reports::patch(data)?)?,
        ))),
        ["api", "reports", id, "send"] => Ok(ok(crate::reports::send(&cfg, id)?)),
        ["api", "doctor"] => Ok(ok(app.doctor.start(cfg, data, runner.shutdown.clone())?)),
        ["api", "providers", "install", name] => Ok(ok(app.installer.start(cfg, name)?)),
        ["api", "providers", "uninstall", name] => {
            if !runner.active().is_empty() || app.installer.state()[*name]["phase"] == "running" {
                return Ok(fail(409, "Дождитесь окончания работы"));
            }
            Ok(ok(crate::providers::uninstall(&cfg, name)?))
        }
        ["api", "providers", "routing"] => {
            let c = runner.save(crate::providers::route_patch(&cfg, data)?)?;
            routing::invalidate();
            Ok(ok(crate::providers::routing(&c)))
        }
        ["api", "providers", "timezone"] => {
            let c = runner.save(crate::timezone::patch(&data["timezone"])?)?;
            Ok(ok(crate::timezone::info(&c)))
        }
        ["api", "providers", "embeddings"] => {
            let c = runner.save(crate::providers::embedding_patch(data)?)?;
            crate::embeddings::reset();
            Ok(ok(crate::embeddings::status(&c)))
        }
        ["api", "providers", "embeddings", "test"] => Ok(ok(crate::providers::test_search(&cfg))),
        ["api", "providers", "unlimit", rt] => {
            routing::clear(&cfg, Some(rt))?;
            Ok(ok(json!({"ok":true})))
        }
        ["api", "providers", "codex", "login"] => Ok(ok(app.codex.start(&cfg, "codex")?)),
        ["api", "providers", "claude", "login"] => Ok(ok(app.claude.start(&cfg, "claude_code")?)),
        ["api", "providers", "claude", "code"] => {
            Ok(ok(app.claude.submit(string(&data["code"]))?))
        }
        ["api", "providers", "codex", "cancel"] => Ok(ok(app.codex.cancel())),
        ["api", "providers", "claude", "cancel"] => Ok(ok(app.claude.cancel())),
        ["api", "providers", "codex", "logout"] => Ok(ok(crate::providers::logout(&cfg, "codex")?)),
        ["api", "providers", "claude", "logout"] => {
            Ok(ok(crate::providers::logout(&cfg, "claude_code")?))
        }
        ["api", "projects"] => {
            let goal = string(&data["goal"]).trim();
            if goal.is_empty() {
                return Ok(fail(400, "Goal required"));
            }
            let id = runner.start(goal, data["name"].as_str().filter(|s| !s.trim().is_empty()))?;
            Ok(ok(json!({"slug":id})))
        }
        ["api", "projects", id, "open-folder"] => {
            if app.auth.is_some() {
                return Ok(fail(403, "В удалённом режиме скачайте архив"));
            }
            let p = runner.open(id)?;
            Ok(ok(
                json!({"opened":crate::result_run::open_folder(&p.shared)?,"path":p.shared}),
            ))
        }
        ["api", "projects", id, "run"] => {
            let p = runner.open(id)?;
            match string(&data["action"]) {
                "start" => {
                    let expected = if data["confirmed"] == true {
                        data["command"].as_str()
                    } else {
                        None
                    };
                    let v = runner.results.start(&p, expected)?;
                    Ok(reply(
                        if flag(&v["confirm"]) {
                            428
                        } else if flag(&v["busy"]) {
                            409
                        } else {
                            200
                        },
                        v,
                    ))
                }
                "stop" => {
                    runner.results.stop(&p)?;
                    Ok(ok(crate::result_run::status(&p)?))
                }
                _ => Ok(fail(400, "Доступные действия — start и stop")),
            }
        }
        ["api", "projects", id, "stop"] => Ok(ok(json!({"stopped":runner.stop(id,"web")?}))),
        ["api", "projects", id, "resume"] => {
            let state = runner.live(id)?;
            if state["live_elsewhere"].is_object() {
                return Ok(reply(
                    409,
                    json!({"error":"Проект уже выполняется","live_elsewhere":state["live_elsewhere"]}),
                ));
            }
            runner.resume(id, "web", false)?;
            Ok(ok(json!({"resumed":id})))
        }
        ["api", "projects", id, "tasks", task, "comment"] => Ok(ok(runner.comment(
            id,
            task,
            string(&data["body"]),
            "web",
        )?)),
        _ => Ok(fail(404, "Not found")),
    }
}
