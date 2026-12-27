use super::*;
use crate::runner::Runner;
fn recoverable(cfg: &Config, dir: &Path) -> Result<Option<Store>> {
    let state = read_json(&beneath(dir, "state.json")?)?;
    let p = &state["pending"];
    if state["protocol"] != "native-1"
        || p["auto"] != true
        || num(&p["retry_at"]) > now()
        || !p["generation"].is_u64()
    {
        return Ok(None);
    }
    // A lock, not a PID or a timestamp, determines if the owner is still alive.
    let Some(_lock) = try_lock(&beneath(dir, "controller.lock")?)? else {
        return Ok(None);
    };
    let path = Path::new(string(&state["repo"]));
    ensure!(
        path.is_absolute() && path.is_dir(),
        "original repository unavailable"
    );
    let mut store = Store::open(cfg, path)?;
    ensure!(store.dir == dir, "unexpected experiment path");
    let plan = read_json(&generation_dir(&store, number(&p["generation"]))?.join("plan.json"))?;
    ensure!(plan["version"] == "native-1", "cannot resume a legacy plan");
    store.cfg = cfg.override_with(json!({"runtime":plan["runtime"],"provider":plan["provider"]}));
    ensure!(
        config_hash(&store.cfg) == plan["mode_hash"],
        "configuration changed"
    );
    Ok(Some(store))
}
pub fn background(runner: &Runner) -> Option<std::thread::JoinHandle<()>> {
    if runner.config()["evolve"]["auto_resume"] == false {
        return None;
    }
    let runner = runner.clone();
    std::thread::Builder::new()
        .name("arteliq-recovery".into())
        .spawn(move || {
            let mut backoff = BTreeMap::<PathBuf, f64>::new();
            while runner.shutdown.sleep(Duration::from_secs(15)).is_ok() {
                let cfg = runner.config();
                if cfg["evolve"]["auto_resume"] == false || !runner.active().is_empty() {
                    continue;
                }
                for dir in store::stores(&cfg).unwrap_or_default() {
                    if runner.shutdown.cancelled() {
                        break;
                    }
                    if backoff.get(&dir).is_some_and(|t| *t > now()) {
                        continue;
                    }
                    let Ok(Some(store)) = recoverable(&cfg, &dir) else {
                        continue;
                    };
                    let result = generation(&store, Options::default(), true, &runner.shutdown);
                    if let Err(e) = result {
                        backoff.insert(dir, now() + 120.);
                        let _ = store.record(
                            "recovery",
                            json!({"reason":events::redact(clip(&e.to_string(),300))}),
                        );
                    }
                }
            }
        })
        .ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_recover_pending_matching_native_plan_without_live_owner() -> Result<()> {
        let t = tempfile::tempdir()?;
        let s = store::fixture(t.path())?;
        let mut state = s.state()?;
        state["pending"] = json!({"generation":1,"auto":true});
        state["protocol"] = json!("old");
        s.save(&state)?;
        assert!(recoverable(&s.cfg, &s.dir)?.is_none());
        state["protocol"] = json!("native-1");
        s.save(&state)?;
        write_json(
            &generation_dir(&s, 1)?.join("plan.json"),
            &json!({"version":"native-1","runtime":"native","provider":"scripted","mode_hash":config_hash(&s.cfg)}),
        )?;
        let lease = s.claim()?;
        assert!(recoverable(&s.cfg, &s.dir)?.is_none());
        drop(lease);
        assert!(recoverable(&s.cfg, &s.dir)?.is_some());
        assert!(
            recoverable(
                &s.cfg.override_with(json!({"budgets":{"max_parallel":20}})),
                &s.dir
            )
            .is_err()
        );
        state["pending"]["auto"] = json!(false);
        s.save(&state)?;
        assert!(recoverable(&s.cfg, &s.dir)?.is_none());
        Ok(())
    }
}
