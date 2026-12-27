//! Reproducible acceptance measures over the whole journal. The independent
//! verification phase has its own usage and never improves the primary score.
use crate::{
    Json, Result,
    agent::{Engine, Invocation},
    process::Stop,
    project::Project,
    prompts, routing,
    tools::Context,
    util::*,
};
use anyhow::{bail, ensure};
use serde_json::json;
use std::collections::{BTreeMap, HashSet};

const TOKEN_NOTE: &str = "токены — как их сообщает рантайм: вход (с записью в кэш) + выход, чтения кэша отдельно (cached_tokens); если у части запусков рантайм не сообщил расход (usage_missing_runs), итог занижен";
fn verifier(e: &Json) -> bool {
    e["purpose"] == "verify" || e["kind"] == "acceptance/verdict"
}
pub(crate) fn round(value: f64, n: usize) -> f64 {
    format!("{value:.n$}").parse().unwrap_or(value)
}
pub(crate) fn ratio(num: u64, den: u64) -> Option<f64> {
    (den > 0).then(|| round(num as f64 / den as f64, 3))
}
pub(crate) fn per(num: u64, den: u64) -> Option<u64> {
    (den > 0).then(|| (num as f64 / den as f64).round_ties_even() as u64)
}
fn runtime(e: &Json) -> &str {
    e["runtime"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("native")
}
pub fn measure(events: &[Json], tasks: &[Json], meta: &Json) -> Json {
    let mut duration = 0.;
    let mut started = None;
    let mut last = None;
    let mut seen = false;
    let mut ended = Json::Null;
    let (mut steps, mut asks, mut interventions) = (0_u64, 0_u64, 0_u64);
    let (mut tokens, mut cached, mut missing) = (0_u64, 0_u64, 0_u64);
    let mut verified = false;
    let mut limited = false;
    let mut waits = 0;
    let mut by_runtime = BTreeMap::<&str, u64>::new();
    let mut verdict = Json::Null;
    for e in events {
        let kind = string(&e["kind"]);
        if kind == "project/status" {
            ended = e["status"].clone();
        }
        if kind == "provider/limited" {
            waits += 1;
            limited = true;
        }
        if kind == "acceptance/verdict" {
            verdict = e.clone();
            if let Some(row) = verdict.as_object_mut() {
                for key in ["kind", "ts", "seq"] {
                    row.remove(key);
                }
            }
        }
        if verifier(e) {
            verified |= kind == "agent/end";
            continue;
        }
        if let Some(ts) = e["ts"].as_f64() {
            if kind == "project/status" {
                if e["status"] == "running" {
                    started.get_or_insert(ts);
                    seen = true
                } else if let Some(s) = started.take() {
                    duration += ts - s;
                }
            }
            if started.is_some() {
                last = Some(ts);
            }
        }
        match kind {
            "agent/start" => steps += 1,
            "manager/escalated" if string(&e["task_id"]).is_empty() => asks += 1,
            "board/task_updated" if flag(&e["fields"]["needs_human"]) => asks += 1,
            "board/comment" if e["author"] == "human" => interventions += 1,
            "owner/confirm_intent" => {}
            "owner/resume" if flag(&e["after_answer"]) => {}
            n if n.starts_with("owner/") => {
                interventions += 1;
                if n == "owner/stop" {
                    limited = false;
                }
            }
            "agent/end" => {
                if e["status"] == "terminal" {
                    limited = false;
                }
                let u = &e["usage"];
                let n = number(&u["input_tokens"]).saturating_add(number(&u["output_tokens"]));
                tokens = tokens.saturating_add(n);
                let bucket = by_runtime.entry(runtime(e)).or_default();
                *bucket = bucket.saturating_add(n);
                cached = cached.saturating_add(number(&u["cached"]));
                missing += u64::from(flag(&e["usage_missing"]));
            }
            _ => {}
        }
    }
    if let (Some(s), Some(t)) = (started, last) {
        duration += t - s;
    }
    let stopped = match ended.as_str() {
        None | Some("running") => None,
        Some("waiting_human" | "error" | "stopped") => Some(limited),
        _ => Some(false),
    };
    let (mut done, mut closed) = (0, 0);
    for t in tasks.iter().filter(|t| t["kind"] != "goal") {
        match string(&t["status"]) {
            "done" => {
                done += 1;
                closed += 1;
            }
            "cancelled" | "blocked" => closed += 1,
            _ => {}
        }
    }
    let share = |suffix: &str| {
        let parts = routing::TIERS
            .iter()
            .map(|tier| number(&meta["tiers"][format!("{tier}_{suffix}")]))
            .fold(0_u64, u64::saturating_add);
        ratio(number(&meta["tiers"][format!("expensive_{suffix}")]), parts)
    };
    json!({"duration_h":seen.then(||round(duration/3600.,2)),"ended":ended,"stopped_by_limit":stopped,"limit_waits":waits,
        "expensive_token_share":share("tokens"),"expensive_call_share":share("calls"),"tokens_total":tokens,"cached_tokens":cached,
        "usage_missing_runs":missing,"tokens_incomplete":missing>0,"token_note":TOKEN_NOTE,"tasks_done":done,"tokens_per_accepted":per(tokens,done),
        "success_rate":ratio(done,closed),"steps":steps,"owner_asks":asks,"owner_interventions":interventions,
        "autonomy_share":(steps>0).then(||round(1.-asks as f64/steps as f64,3)),"tokens_by_runtime":by_runtime,"cost_usd":if by_runtime.contains_key("codex") && meta["usage"]["cost_usd"].as_f64().is_none_or(|v|v==0.){Json::Null}else{meta["usage"]["cost_usd"].clone()},
        "cost_note":verified.then_some("includes verification"),"decision_log_coverage":null,"verdict":verdict})
}
pub fn check(m: &Json, thresholds: &Json) -> Json {
    let mut out = json!({});
    for (key, limit) in thresholds.as_object().into_iter().flatten() {
        let (name, below) = match key.as_str() {
            "expensive_token_share_max" => ("expensive_token_share", true),
            "expensive_call_share_max" => ("expensive_call_share", true),
            "autonomy_min" => ("autonomy_share", false),
            "owner_interventions_max" => ("owner_interventions", true),
            "hours_min" => ("duration_h", false),
            "no_limit_stop" => ("stopped_by_limit", true),
            _ => continue,
        };
        let value = &m[name];
        let ok = if key == "no_limit_stop" {
            value.as_bool().map(|v| !flag(limit) || !v)
        } else {
            value
                .as_f64()
                .zip(limit.as_f64())
                .map(|(v, l)| if below { v <= l } else { v >= l })
        };
        out[key] = json!({"value":value,"limit":limit,"ok":ok});
    }
    out
}
pub fn scenario(name: &str) -> Result<Json> {
    let data = match name {
        "S" => include_str!("../data/acceptance/S.yaml"),
        "L" => include_str!("../data/acceptance/L.yaml"),
        _ => bail!("Сценарий приёмки {name} не найден"),
    };
    Ok(serde_yaml_ng::from_str(data)?)
}
pub fn project(p: &Project) -> Result<Json> {
    Ok(measure(&p.log.all()?, &p.board.list()?, &p.meta()?))
}
pub fn report(p: &Project, target: Option<&str>) -> Result<Json> {
    let m = project(p)?;
    let checks = target
        .map(scenario)
        .transpose()?
        .map(|s| check(&m, &s["thresholds"]));
    Ok(json!({"metrics":m,"check":checks}))
}
pub fn worker_runtimes(events: &[Json]) -> HashSet<&str> {
    events
        .iter()
        .filter(|e| {
            e["kind"] == "agent/end"
                && matches!(string(&e["role"]), "worker" | "tester")
                && !verifier(e)
        })
        .map(runtime)
        .collect()
}
pub fn verify(p: &Project, stop: &Stop) -> Result<Json> {
    let _guard = p.claim("verify")?;
    let events = p.log.all()?;
    let used = worker_runtimes(&events);
    let mut options = strings(&p.config["acceptance"]["verifier_runtimes"]);
    if options.is_empty() {
        options = routing::ORDER.iter().map(|s| s.to_string()).collect();
    }
    let candidate = options.iter().find(|r| {
        routing::ORDER.contains(&r.as_str())
            && !used.contains(r.as_str())
            && routing::connected(&p.config, r, p.config.value("provider"))
    });
    let Some(candidate) = candidate else {
        return Ok(
            json!({"independent":false,"error":"Нет независимого исполнителя. Подключите второй провайдер."}),
        );
    };
    let mut q = p.clone();
    q.config = p
        .config
        .override_with(json!({"failover":false,"runtime_by_role":{"auditor":candidate}}));
    let selected = routing::Route::select(&q, "auditor", None)?;
    ensure!(
        selected.runtime == *candidate && !used.contains(selected.runtime.as_str()),
        "Independent verification unavailable"
    );
    let ctx = Context::new(&q, "auditor", &q.shared, &q.shared, stop)?;
    let mut r = Invocation::new(
        ctx,
        "verify",
        format!(
            "{}\nThis is an independent verification. Check deliverables against the goal yourself. Do not add tasks. Report only confirmed gaps in `missing`.",
            prompts::AUDITOR
        ),
        prompts::audit(&q)?,
    );
    r.max_turns = 10;
    let out = Engine::default().run(r)?;
    let rt = &out.runtime;
    let independent = rt == candidate && !used.contains(rt.as_str());
    if out.name() != "audit_verdict" || !independent {
        return Ok(
            json!({"error":format!("{} {}",out.status,out.error),"runtime":rt,"independent":independent}),
        );
    }
    let v = out.payload();
    let result = json!({"runtime":rt,"independent":independent,"complete":v["complete"],"summary":v["summary"],"missing":array(&v["missing"])});
    let mut row = result.clone();
    row["usage"] = json!(out.usage);
    p.log.emit("acceptance/verdict", row)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_data_is_not_success() -> Result<()> {
        let m = measure(&[], &[], &json!({}));
        for name in ["S", "L"] {
            let checks = check(&m, &scenario(name)?["thresholds"]);
            for k in [
                "expensive_call_share_max",
                "expensive_token_share_max",
                "autonomy_min",
                "no_limit_stop",
            ] {
                assert!(checks[k]["ok"].is_null());
            }
        }
        assert!(scenario("../private").is_err());
        assert!(m["duration_h"].is_null());
        assert!(m["tokens_per_accepted"].is_null());
        Ok(())
    }
    #[test]
    fn late_verification_and_pauses_are_not_billed_twice() -> Result<()> {
        let events = vec![
            json!({"ts":1,"kind":"project/status","status":"running"}),
            json!({"ts":1,"kind":"agent/start"}),
            json!({"ts":6,"kind":"agent/end","runtime":"codex","role":"worker","usage":{"input_tokens":10,"output_tokens":2,"cached":48}}),
            json!({"ts":1801,"kind":"project/status","status":"stopped"}),
            json!({"ts":9001,"kind":"project/status","status":"running"}),
            json!({"ts":10000,"kind":"provider/limited"}),
            json!({"ts":10801,"kind":"agent/end","usage_missing":true,"role":"tester"}),
            json!({"ts":10801,"kind":"project/status","status":"waiting_human"}),
            json!({"ts":14400,"kind":"agent/end","purpose":"verify","status":"terminal","usage":{"input_tokens":10000}}),
            json!({"ts":14402,"kind":"acceptance/verdict","seq":10,"complete":false}),
        ];
        let m = measure(
            &events,
            &[json!({"kind":"work","status":"done"})],
            &json!({"tiers":{"cheap_calls":94,"expensive_calls":6,"expensive_tokens":5,"medium_tokens":95}}),
        );
        for (key, want) in [
            ("duration_h", json!(1.)),
            ("stopped_by_limit", json!(true)),
            ("tokens_total", json!(12)),
            ("cached_tokens", json!(48)),
            ("tokens_incomplete", json!(true)),
            ("usage_missing_runs", json!(1)),
            ("verdict", json!({"complete":false})),
        ] {
            assert_eq!(m[key], want, "{key}");
        }
        assert_eq!(worker_runtimes(&events), HashSet::from(["codex", "native"]));
        let c = check(&m, &scenario("S")?["thresholds"]);
        assert_eq!(c["expensive_token_share_max"]["ok"], true);
        assert_eq!(c["expensive_call_share_max"]["ok"], false);
        assert_eq!(c["no_limit_stop"]["ok"], false);
        Ok(())
    }
    #[test]
    fn asks_and_human_interventions_are_distinct() {
        let events = [
            json!({"kind":"agent/start"}),
            json!({"kind":"agent/start"}),
            json!({"kind":"board/task_updated","fields":{"needs_human":1}}),
            json!({"kind":"manager/escalated","task_id":"t1"}),
            json!({"kind":"board/comment","author":"human"}),
            json!({"kind":"owner/confirm_intent"}),
            json!({"kind":"owner/resume","after_answer":true}),
        ];
        let m = measure(&events, &[], &json!({}));
        assert_eq!(m["owner_asks"], 1);
        assert_eq!(m["owner_interventions"], 1);
        assert_eq!(m["autonomy_share"], 0.5);
    }
    #[test]
    fn independent_audit_requires_an_unused_runtime() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = crate::config::Config::at(dir.path().to_owned(), None)?.override_with(
            json!({"provider":"scripted","acceptance":{"verifier_runtimes":["native"]}}),
        );
        let p = Project::create(&c, "Verify", Default::default())?;
        let pre = p.board.snapshot()?;
        let status = p.meta()?["status"].clone();
        assert_eq!(verify(&p, &Stop::default())?["independent"], true);
        assert_eq!(pre, p.board.snapshot()?);
        assert_eq!(status, p.meta()?["status"]);
        p.log
            .emit("agent/end", json!({"role":"worker","runtime":"native"}))?;
        assert_eq!(verify(&p, &Stop::default())?["independent"], false);
        assert_eq!(p.log.read(0, usize::MAX, &["acceptance/verdict"])?.len(), 1);
        Ok(())
    }
}
