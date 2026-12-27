//! A server's project registry. Claims are made before returning to the HTTP
//! client. A stopped project stays registered until all its workers have exited.
use crate::{
    Json, Result, analytics,
    config::Config,
    manager,
    process::Stop,
    project::{self, Create, Ownership, Project},
    util::*,
};
use anyhow::{Context, ensure};
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Condvar, Mutex, RwLock},
    thread,
    time::Duration,
};
#[derive(Clone)]
pub struct Runner {
    config: Arc<RwLock<Config>>,
    jobs: Arc<Registry>,
    pub shutdown: Stop,
    pub updater: crate::update::Updater,
    pub chat: crate::chat::Chat,
    pub results: crate::result_run::Results,
}
#[derive(Default)]
struct Registry {
    active: Mutex<HashMap<String, Stop>>,
    finished: Condvar,
}
struct Job {
    jobs: Arc<Registry>,
    id: String,
    guard: Option<Ownership>,
}
impl Drop for Job {
    fn drop(&mut self) {
        if let Ok(mut map) = self.jobs.active.lock() {
            drop(self.guard.take());
            map.remove(&self.id);
            self.jobs.finished.notify_all();
        }
    }
}
impl Runner {
    pub fn new(cfg: Config, shutdown: Stop) -> Self {
        Self {
            config: Arc::new(RwLock::new(cfg)),
            jobs: Arc::default(),
            updater: Default::default(),
            chat: Default::default(),
            results: Default::default(),
            shutdown,
        }
    }
    pub fn config(&self) -> Config {
        self.config
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn configure(&self, patch: Json) {
        let mut current = self.config.write().unwrap_or_else(|e| e.into_inner());
        *current = current.override_with(patch);
    }
    pub fn save(&self, patch: Json) -> Result<Config> {
        let mut current = self.config.write().unwrap_or_else(|e| e.into_inner());
        *current = current.save(patch)?;
        Ok(current.clone())
    }
    pub fn active(&self) -> HashSet<String> {
        self.jobs
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }
    pub fn open(&self, id: &str) -> Result<Project> {
        Project::open(&self.config(), id)
    }
    pub fn live(&self, id: &str) -> Result<Json> {
        ensure!(component(id), "Invalid project ID");
        let owner = project::owner(&beneath(&self.config().projects(), id)?)?;
        let here = self.active().contains(id);
        let elsewhere = owner
            .as_ref()
            .filter(|v| !here && v["pid"] != std::process::id());
        Ok(json!({"live":here||owner.is_some(),"live_elsewhere":elsewhere}))
    }
    pub fn portfolio(&self) -> Result<Vec<Json>> {
        let mut rows = analytics::portfolio(&self.config(), &self.active())?;
        for r in &mut rows {
            if let Ok(live) = self.live(string(&r["slug"])) {
                merge(r, live);
            }
        }
        Ok(rows)
    }
    pub fn start(&self, goal: &str, name: Option<&str>) -> Result<String> {
        ensure!(!self.shutdown.cancelled(), "Dashboard is stopping");
        let p = Project::create(
            &self.config(),
            goal,
            Create {
                name,
                ..Default::default()
            },
        )?;
        let slug = p.slug.clone();
        self.spawn(p, None)?;
        Ok(slug)
    }
    pub fn resume(&self, id: &str, via: &str, after_answer: bool) -> Result<bool> {
        if self.active().contains(id) {
            return Ok(false);
        }
        let p = self.open(id)?;
        if after_answer {
            if !matches!(string(&p.meta()?["status"]), "waiting_human" | "running") {
                return Ok(false);
            }
            if p.board
                .work(&["blocked"])?
                .iter()
                .any(|t| flag(&t["needs_human"]))
            {
                return Ok(false);
            }
            if analytics::events(&p)?
                .iter()
                .rev()
                .find(|e| string(&e["kind"]).starts_with("owner/"))
                .is_some_and(|e| e["kind"] == "owner/stop")
            {
                return Ok(false);
            }
        }
        self.spawn(p, Some((via, after_answer)))
    }
    fn spawn(&self, p: Project, from: Option<(&str, bool)>) -> Result<bool> {
        let mut active = self
            .jobs
            .active
            .lock()
            .ok()
            .context("Runner registry unavailable")?;
        ensure!(!self.shutdown.cancelled(), "Dashboard is stopping");
        let id = p.slug.clone();
        if active.contains_key(&id) {
            return Ok(false);
        }
        let guard = match p.claim(if from.is_some() { "resume" } else { "run" }) {
            Ok(g) => g,
            Err(_) if from.is_some_and(|v| v.1) && project::owner(&p.root)?.is_some() => {
                return Ok(false);
            }
            Err(e) => return Err(e),
        };
        if let Some((via, after)) = from {
            if !after {
                manager::continue_after_human(&p)?;
            }
            p.log
                .emit("owner/resume", json!({"via":via,"after_answer":after}))?;
        }
        let job = Job {
            jobs: self.jobs.clone(),
            id: id.clone(),
            guard: Some(guard),
        };
        let stop = Stop::default();
        active.insert(id.clone(), stop.clone());
        drop(active);
        thread::Builder::new()
            .name(format!("project-{id}"))
            .spawn(move || {
                let _lease = job;
                if let Err(e) = manager::run_owned(&p, &stop) {
                    let _ = p.log.emit("manager/fatal", json!({"error":e.to_string()}));
                }
            })?;
        Ok(true)
    }
    pub fn stop(&self, id: &str, via: &str) -> Result<bool> {
        let jobs = self
            .jobs
            .active
            .lock()
            .ok()
            .context("Runner registry unavailable")?;
        let Some(stop) = jobs.get(id) else {
            return Ok(false);
        };
        if !stop.cancelled() {
            stop.cancel();
            self.open(id)?.log.emit("owner/stop", json!({"via":via}))?;
        }
        Ok(true)
    }
    pub fn comment(&self, id: &str, task: &str, body: &str, via: &str) -> Result<Json> {
        let p = self.open(id)?;
        let before = p.board.get(task)?;
        let t = manager::human_comment(&p, task, body)?;
        if before["status"] == "blocked" && flag(&before["needs_human"]) {
            self.resume(id, via, true)?;
        }
        Ok(t)
    }
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let Ok(active) = self.jobs.active.lock() else {
            return false;
        };
        self.jobs
            .finished
            .wait_timeout_while(active, timeout, |jobs| !jobs.is_empty())
            .is_ok_and(|(m, _)| m.is_empty())
    }
    pub fn begin_restart(&self) -> bool {
        if self.updater.restart().is_none() {
            return false;
        }
        let Ok(active) = self.jobs.active.lock() else {
            return false;
        };
        if !active.is_empty() {
            return false;
        }
        self.shutdown.cancel();
        true
    }
    pub fn close(&self) {
        self.shutdown.cancel();
        self.results.close();
        if let Ok(active) = self.jobs.active.lock() {
            for stop in active.values() {
                stop.cancel();
            }
        }
        self.wait_idle(Duration::from_secs(20));
        let _ = crate::extensions::hooks::send(
            &self.config(),
            None,
            "session_shutdown",
            json!({"reason":"runner_close"}),
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn two_dashboards_never_own_one_project() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let c = Config::at(dir.path().to_owned(), None)?.override_with(
            json!({"provider":"scripted","runtime":"native","scripted":{"delay_s":0.4}}),
        );
        let r = Runner::new(c.clone(), Stop::default());
        let other = Runner::new(c, Stop::default());
        let id = r.start("Wait", None)?;
        assert!(flag(&other.live(&id)?["live"]));
        assert!(other.resume(&id, "web", false).is_err());
        assert!(!other.stop(&id, "web")?);
        assert!(r.stop(&id, "web")?);
        let _ = r.stop(&id, "web")?;
        assert!(r.wait_idle(Duration::from_secs(5)));
        assert_eq!(r.open(&id)?.log.read(0, 100, &["owner/stop"])?.len(), 1);
        assert!(!flag(&other.live(&id)?["live"]));
        assert_eq!(r.open(&id)?.meta()?["status"], "stopped");
        Ok(())
    }
}
