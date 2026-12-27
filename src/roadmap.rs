//! Plan, stable priority queue and research register. Edits preserve unrelated YAML
//! comments. A concurrent manual edit causes a conflict rather than being overwritten.
use crate::{Json, Result, util::*};
use anyhow::{Context, ensure};
use jiff::civil::Date;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};
mod render;

pub struct Roadmap {
    pub repo: PathBuf,
    pub data: Json,
    original: String,
}
fn yaml(repo: &Path, file: &str) -> Result<Json> {
    let path = beneath(repo, file)?;
    if !path.try_exists()? {
        return Ok(Json::Null);
    }
    yaml_serde::from_str(&fs::read_to_string(&path)?).with_context(|| format!("invalid {file}"))
}
fn title_id(it: &Json) -> &str {
    string(&it["id"])
}
fn check(data: &Json) -> Result<()> {
    ensure!(
        data["items"].is_array() || data["items"].is_null(),
        "expected a list of roadmap items"
    );
    let mut ids = HashSet::new();
    for it in array(&data["pillars"]).iter().chain(array(&data["items"])) {
        let id = title_id(it);
        ensure!(
            !id.trim().is_empty() && ids.insert(id),
            "missing or duplicate roadmap id: {id:?}"
        );
    }
    Ok(())
}
impl Roadmap {
    pub fn load(repo: &Path) -> Result<Self> {
        let path = beneath(repo, "roadmap.yaml")?;
        let original =
            fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?;
        let data = yaml_serde::from_str(&original)?;
        check(&data)?;
        Ok(Self {
            repo: repo.to_owned(),
            data,
            original,
        })
    }
    pub fn items(&self) -> &[Json] {
        array(&self.data["items"])
    }
    pub fn pillars(&self) -> &[Json] {
        array(&self.data["pillars"])
    }
    fn entries(&self) -> impl Iterator<Item = &Json> {
        self.pillars().iter().chain(self.items())
    }
    pub fn get(&self, id: &str) -> Result<&Json> {
        self.entries()
            .find(|it| title_id(it) == id)
            .with_context(|| format!("unknown item {id}"))
    }
    pub fn ready(&self, item: &Json) -> bool {
        (item["after"].is_null() || item["after"].is_array())
            && array(&item["after"])
                .iter()
                .all(|id| self.get(string(id)).is_ok_and(|it| it["status"] == "done"))
    }
    pub fn next(&self, n: usize, wave: Option<u64>, mode: &str, skip: &[String]) -> Vec<Json> {
        let mut items: Vec<_> = self
            .items()
            .iter()
            .filter(|it| {
                it["mode"] == mode
                    && matches!(string(&it["status"]), "planned" | "partial")
                    && wave.is_none_or(|w| it["wave"] == w)
                    && !skip.iter().any(|s| s == title_id(it))
                    && self.ready(it)
            })
            .collect();
        items.sort_by_key(|it| (it["priority"] != "core", it["wave"].as_u64().unwrap_or(99)));
        items.into_iter().take(n).cloned().collect()
    }
    pub fn summary(&self) -> Json {
        let counts = |key: &str| {
            let mut m = BTreeMap::new();
            for it in self.items() {
                *m.entry(string(&it[key])).or_insert(0) += 1;
            }
            json!(m)
        };
        json!({"pillars":self.pillars().len(),"items":self.items().len(),"by_status":counts("status"),"by_mode":counts("mode")})
    }
    pub fn compact(&self) -> String {
        self.entries()
            .map(|i| {
                format!(
                    "- {} [{} {}] {} ({})",
                    title_id(i),
                    i["mode"].as_str().unwrap_or("pillar"),
                    string(&i["status"]),
                    string(&i["title"]),
                    string(&i["source"]["harness"])
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn save(&mut self, raw: String, expected: Json) -> Result<()> {
        let data: Json = yaml_serde::from_str(&raw)?;
        check(&data)?;
        ensure!(
            data == expected,
            "roadmap edit would change unrelated fields"
        );
        let path = beneath(&self.repo, "roadmap.yaml")?;
        let _guard = lock(&path)?;
        ensure!(
            fs::read_to_string(&path)? == self.original,
            "roadmap.yaml changed during the edit"
        );
        atomic(&path, raw.as_bytes())?;
        self.original = raw;
        self.data = data;
        Ok(())
    }
    pub fn status(&mut self, id: &str, status: &str, note: &str) -> Result<()> {
        ensure!(
            matches!(
                status,
                "planned" | "partial" | "done" | "blocked" | "in_progress"
            ),
            "unknown item status"
        );
        let mut data = self.data.clone();
        let (key, pos) = ["items", "pillars"]
            .iter()
            .find_map(|k| {
                array(&data[*k])
                    .iter()
                    .position(|it| title_id(it) == id)
                    .map(|n| (*k, n))
            })
            .context("unknown item")?;
        let it = &mut data[key][pos];
        it["status"] = json!(status);
        it.as_object_mut()
            .context("bad roadmap item")?
            .shift_remove("result");
        if !note.is_empty() {
            it["result"] = json!(note)
        }
        let mut lines: Vec<String> = self.original.lines().map(String::from).collect();
        let start = lines
            .iter()
            .position(|s| {
                let t = s.trim_start();
                if t.starts_with("- {") {
                    return yaml_serde::from_str::<Json>(t).is_ok_and(|v| v[0]["id"] == id);
                }
                t.strip_prefix("- id:")
                    .is_some_and(|x| x.trim().trim_matches(['\'', '"']) == id)
            })
            .context("item must start a YAML block with - id:")?;
        let indent = " ".repeat(lines[start].len() - lines[start].trim_start().len());
        if lines[start].trim_start().starts_with("- {") {
            lines[start] = format!("{indent}- {it}");
        } else {
            let indent = format!("{indent}  ");
            let mut end = start + 1;
            while end < lines.len() && (lines[end].is_empty() || lines[end].starts_with(&indent)) {
                end += 1
            }
            let mut block = vec![format!("{indent}status: {status}")];
            if !note.is_empty() {
                block.push(format!("{indent}result: {}", json!(note)))
            }
            let mut drop_continuation = false;
            for s in &lines[start + 1..end] {
                if let Some(field) = s.strip_prefix(&indent) {
                    if field.starts_with("status:") || field.starts_with("result:") {
                        drop_continuation = true;
                        continue;
                    }
                    if drop_continuation && field.starts_with(' ') {
                        continue;
                    }
                }
                drop_continuation = false;
                block.push(s.clone());
            }
            lines.splice(start + 1..end, block);
        }
        self.save(lines.join("\n") + "\n", data)
    }
    pub fn append(&mut self, rows: Vec<Json>, header: &str) -> Result<Vec<String>> {
        let mut known = self
            .entries()
            .map(|i| title_id(i).to_owned())
            .collect::<HashSet<_>>();
        let items: Vec<_> = rows
            .into_iter()
            .filter(|it| known.insert(title_id(it).to_owned()))
            .collect();
        if items.is_empty() {
            return Ok(vec![]);
        }
        let ids = items.iter().map(|i| title_id(i).to_owned()).collect();
        let mut data = self.data.clone();
        let mut raw = self.original.trim_end().to_owned();
        if self.items().is_empty() {
            data["items"] = json!([]);
            if let Some(prefix) = raw.strip_suffix("items: []") {
                raw = format!("{prefix}items:")
            } else if !raw.ends_with("items:") {
                raw.push_str("\nitems:")
            }
        }
        if !header.is_empty() {
            raw.push_str(&format!("\n\n  # {}", header.replace(['\r', '\n'], " ")))
        }
        for line in yaml_serde::to_string(&items)?.lines() {
            raw.push_str("\n  ");
            raw.push_str(line)
        }
        raw.push('\n');
        data["items"]
            .as_array_mut()
            .context("missing items")?
            .extend(items);
        self.save(raw, data)?;
        Ok(ids)
    }
    pub fn record(&self, row: Json) -> Result<()> {
        let repo = string(&row["repo"]);
        ensure!(!repo.is_empty(), "missing repository");
        let path = beneath(&self.repo, "studied.yaml")?;
        let mut entries = array(&yaml(&self.repo, "studied.yaml")?).to_vec();
        entries.retain(|it| !string(&it["repo"]).eq_ignore_ascii_case(repo));
        entries.push(row);
        atomic(
            &path,
            format!(
                "# Repositories examined by arteliq absorb and arteliq evolve --cycle.\n{}",
                yaml_serde::to_string(&entries)?
            ),
        )
    }
    pub fn study(&self, n: usize) -> Result<Vec<Json>> {
        let day = jiff::Timestamp::now()
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .date();
        let mut seen: HashSet<_> = array(&yaml(&self.repo, "studied.yaml")?)
            .iter()
            .map(|h| string(&h["repo"]).to_lowercase())
            .collect();
        let major = yaml(&self.repo, "harnesses.yaml")?;
        let mut ranked: Vec<_> = array(&major["harnesses"])
            .iter()
            .filter(|h| {
                h["studied"] != "code" && h["origin"] != "derivative" && !h["repo"].is_null()
            })
            .map(|h| (significance(h, day)["total"].as_f64().unwrap_or(0.), h))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut picked = vec![];
        for (score, h) in ranked {
            if picked.len() >= n {
                return Ok(picked);
            }
            if seen.insert(string(&h["repo"]).to_lowercase()) {
                picked.push(json!({"repo":h["repo"],"category":h["class"],"relevance":score.round_ties_even() as u64,"description":h["origin_note"],"status":"alive"}))
            }
        }
        if picked.len() < n {
            seen.extend(
                self.entries()
                    .map(|i| string(&i["source"]["repo"]).to_lowercase()),
            );
            let registry: Vec<Json> = serde_json::from_str(include_str!("../data/harnesses.json"))?;
            let mut more: Vec<_> = registry
                .into_iter()
                .filter(|h| {
                    h["status"] == "alive"
                        && matches!(
                            string(&h["category"]),
                            "harness"
                                | "orchestrator"
                                | "memory-skills"
                                | "framework"
                                | "sandbox"
                                | "eval"
                                | "protocol"
                        )
                        && string(&h["repo"]).contains('/')
                })
                .collect();
            more.sort_by(|a, b| {
                number(&b["relevance"])
                    .cmp(&number(&a["relevance"]))
                    .then_with(|| string(&b["last_commit"]).cmp(string(&a["last_commit"])))
            });
            picked.extend(
                more.into_iter()
                    .filter(|h| seen.insert(string(&h["repo"]).to_lowercase()))
                    .take(n - picked.len()),
            );
        }
        Ok(picked)
    }
}
pub fn significance(h: &Json, day: Date) -> Json {
    let m = &h["metrics"];
    let log = |key: &str, cap: f64| {
        (number(&m[key]).max(1) as f64).log10().min(cap.log10()) / cap.log10()
    };
    let day_score = string(&m["pushed"])
        .get(..10)
        .and_then(|s| s.parse::<Date>().ok())
        .map_or(0., |d| {
            match day.since(d).expect("valid civil dates").get_days() {
                ..=30 => 10.,
                31..=120 => 5.,
                _ => 0.,
            }
        });
    let origin = match string(&h["origin"]) {
        "originator" => 35.,
        "school" => 18.,
        _ => 0.,
    };
    let mut parts = json!({});
    let mut total = 0.;
    let round = |v: f64| (v * 10.).round_ties_even() / 10.;
    for (k, v) in [
        ("adoption", 35. * log("stars", 400_000.)),
        ("community", 10. * log("forks", 60_000.)),
        ("curation", 10. * number(&m["lists"]).min(8) as f64 / 8.),
        ("activity", day_score),
        ("origin", origin),
    ] {
        parts[k] = json!(round(v));
        total += v;
    }
    let total = round(total);
    let (tier, label) = if total >= 85. {
        ("core", "Ядро")
    } else if total >= 70. {
        ("major", "Значимые")
    } else {
        ("niche", "Нишевые и производные")
    };
    let openness = match string(&m["license"]).to_lowercase().as_str() {
        "mit" | "apache-2.0" | "bsd-3-clause" | "bsd-2-clause" | "isc" => "open",
        "" | "none" | "proprietary" => "closed",
        _ => "restricted",
    };
    json!({"total":total,"parts":parts,"tier":tier,"tier_label":label,"openness":openness})
}

#[cfg(test)]
mod tests {
    use super::*;
    const INPUT: &str = r#"# keep this line
pillars:
  - {id: P, status: done}
waves:
  10: "UI <script>"
items:
  - id: X
    mode: evolve
    title: "do | X"
    status: partial
    wave: 1
    after: [P]
  - {id: B, wave: 10, mode: evolve, priority: core, status: planned}
  - {id: C, wave: 0, mode: evolve, after: [B], status: planned}
"#;
    #[test]
    fn planning_preserves_comments_detects_stale_edits_and_supports_flow_style() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let p = tmp.path().join("roadmap.yaml");
        fs::write(&p, INPUT)?;
        let mut rm = Roadmap::load(tmp.path())?;
        let mut stale = Roadmap::load(tmp.path())?;
        assert_eq!(rm.next(2, None, "evolve", &[])[0]["id"], "B");
        assert_eq!(rm.next(2, Some(1), "evolve", &[])[0]["id"], "X");
        rm.status("B", "done", "<a>\nnotes")?;
        assert!(stale.status("X", "done", "").is_err());
        assert_eq!(rm.next(1, None, "evolve", &[])[0]["id"], "C");
        rm.status("X", "in_progress", "в работе")?;
        assert_eq!(
            rm.append(
                vec![json!({"id":"X"}), json!({"id":"Z","status":"planned"})],
                "demo\nitems: []"
            )?,
            ["Z"]
        );
        assert_eq!(rm.summary()["by_status"]["planned"], 2);
        assert!(fs::read_to_string(p)?.starts_with("# keep this line"));
        assert!(rm.html()?.contains("UI &lt;script&gt;"));
        assert!(rm.markdown()?.contains("do \\| X"));
        rm.render(true, false)?;
        rm.render(true, true)?;
        Ok(())
    }
    #[test]
    fn significance_and_study_exclude_already_processed_sources() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        fs::write(tmp.path().join("roadmap.yaml"), "items: []\n")?;
        let h = json!({"origin":"originator","repo":"demo/source","metrics":{"stars":500000,"forks":60000,"lists":8,"pushed":"2026-10-05","license":"MIT"}});
        assert_eq!(significance(&h, "2026-10-07".parse()?)["total"], 100.);
        fs::write(
            tmp.path().join("harnesses.yaml"),
            json!({"harnesses":[h]}).to_string(),
        )?;
        let mut rm = Roadmap::load(tmp.path())?;
        rm.append(vec![json!({"id":"R"})], "")?;
        assert_eq!(rm.study(1)?[0]["repo"], "demo/source");
        rm.record(json!({"repo":"Demo/Source"}))?;
        let list = rm.study(2)?;
        assert_eq!(list.len(), 2);
        assert_ne!(list[0]["repo"], "demo/source");
        Ok(())
    }
}
