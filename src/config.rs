use crate::{Json, Result, util::*};
use anyhow::{Context, ensure};
use serde_json::json;
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
};
#[derive(Debug, Clone)]
pub struct Config {
    pub home: PathBuf,
    pub source: Option<PathBuf>,
    pub data: Arc<Json>,
}
impl std::ops::Deref for Config {
    type Target = Json;
    fn deref(&self) -> &Json {
        &self.data
    }
}
impl Config {
    pub fn home() -> Result<PathBuf> {
        let path = match env::var_os("ARTEL_HOME") {
            Some(p) => PathBuf::from(p),
            None => home_dir()?.join(".artel"),
        };
        private_dir(&path)?;
        Ok(path.canonicalize()?)
    }
    pub fn load(path: Option<&Path>) -> Result<Self> {
        Self::at(Self::home()?, path)
    }
    pub fn at(home: PathBuf, path: Option<&Path>) -> Result<Self> {
        private_dir(&home)?;
        let mut data: Json = serde_json::from_str(include_str!("../data/defaults.json"))?;
        let default = home.join("artel.yaml");
        for file in [Some(default.as_path()), path].into_iter().flatten() {
            if file == default && !file.exists() {
                continue;
            }
            let over: Json = yaml_serde::from_slice(
                &fs::read(file).with_context(|| format!("Read {}", file.display()))?,
            )
            .with_context(|| format!("Invalid configuration: {}", file.display()))?;
            if over.is_null() {
                continue;
            }
            ensure!(over.is_object(), "Expected a mapping: {}", file.display());
            merge(&mut data, over);
        }
        Ok(Self {
            home: home.canonicalize()?,
            source: path.map(Path::canonicalize).transpose()?,
            data: Arc::new(data),
        })
    }
    pub fn override_with(&self, patch: Json) -> Self {
        let mut data = (*self.data).clone();
        merge(&mut data, patch);
        Self {
            home: self.home.clone(),
            source: self.source.clone(),
            data: Arc::new(data),
        }
    }
    pub fn budget(&self, key: &str) -> u64 {
        number(&self["budgets"][key])
    }
    pub fn value(&self, key: &str) -> &str {
        string(&self[key])
    }
    pub fn projects(&self) -> PathBuf {
        self.home.join("projects")
    }
    pub fn conda_dirs(&self) -> Vec<PathBuf> {
        let conda = self.home.join("tools/conda");
        let root = conda.join("envs/artel");
        let mut dirs = vec![root.join("bin"), conda.join("bin")];
        if cfg!(windows) {
            dirs.extend([root.join("Library/bin"), root.join("Scripts"), root]);
        }
        dirs
    }
    pub fn port(&self) -> u16 {
        env::var("ARTEL_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .or_else(|| {
                u16::try_from(number(&self["web"]["port"]))
                    .ok()
                    .filter(|p| *p > 0)
            })
            .or_else(|| {
                std::fs::read_to_string(self.home.join("arteliq.port"))
                    .ok()?
                    .trim()
                    .parse()
                    .ok()
            })
            .unwrap_or(8765)
    }
}
/// Write only the requested home settings. Session-only overrides and defaults
/// are not copied into the owner's file. Role overrides are a replacement map.
pub fn apply(data: &mut Json, patch: &Json) {
    if patch.get("runtime_by_role").is_some()
        && let Some(m) = data.as_object_mut()
    {
        m.remove("runtime_by_role");
    }
    merge(data, patch.clone());
    if patch["ui"].get("timezone").is_some_and(Json::is_null)
        && let Some(ui) = data["ui"].as_object_mut()
    {
        ui.remove("timezone");
    }
}
impl Config {
    pub fn save(&self, patch: Json) -> Result<Self> {
        ensure!(patch.is_object(), "Invalid configuration patch");
        let _guard = lock(&self.home.join(".settings.lock"))?;
        let file = beneath(&self.home, "artel.yaml")?;
        let mut current: Json = if file.is_file() {
            yaml_serde::from_slice(&std::fs::read(&file)?)?
        } else {
            json!({})
        };
        if current.is_null() {
            current = json!({});
        }
        ensure!(current.is_object(), "Invalid artel.yaml");
        apply(&mut current, &patch);
        atomic(&file, yaml_serde::to_string(&current)?)?;
        let mut next = self.clone();
        apply(Arc::make_mut(&mut next.data), &patch);
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_yaml_and_overrides() -> Result<()> {
        let t = tempfile::tempdir()?;
        let extra = t.path().join("additional.yml");
        fs::write(
            t.path().join("artel.yaml"),
            "roles: {adaptive: true}\nbudgets: {max_parallel: 2}\n",
        )?;
        fs::write(&extra, "budgets: {max_hours: 4}\n")?;
        let c = Config::at(t.path().to_owned(), Some(&extra))?;
        assert!(flag(&c["roles"]["adaptive"]));
        assert_eq!(c.budget("max_total_tokens"), 0);
        assert_eq!(c.budget("max_hours"), 4);
        assert_eq!(c.budget("max_parallel"), 2);
        assert_eq!(c["gates"]["policy"], "enforce");
        assert_eq!(
            c.override_with(serde_json::json!({"budgets":{"max_parallel": 8}}))
                .budget("max_parallel"),
            8
        );
        Ok(())
    }
}
