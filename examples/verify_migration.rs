//! Compare a private copy of an existing installation against its exported snapshot.
//! No project content or identifying information is displayed.
use anyhow::{Context, ensure};
use arteliq::{
    Json, Result,
    config::Config,
    project::{self, Project},
    util::*,
};
use serde_json::json;
fn main() -> Result<()> {
    let file = std::env::args_os()
        .nth(1)
        .context("Pass the path to an exported snapshot")?;
    let cfg = Config::load(None)?;
    let expected = read_json(std::path::Path::new(&file))?;
    let mut totals = [0, 0, 0, 0, 0];
    for entry in project::list(&cfg)? {
        let id = string(&entry["slug"]);
        let p = Project::open(&cfg, id)?;
        let board = p.board.snapshot()?;
        let log = p.log.all()?;
        let mut workers = json!({});
        for per in p.personas()? {
            workers[&per.name] = p.worker_files(&per.name)?;
        }
        let data = json!({"meta":p.meta()?,"board":board,"events":log,"workers":workers});
        for field in ["meta", "board", "events", "workers"] {
            ensure!(
                data[field] == expected[id][field],
                "Mismatch in {field} for project #{}",
                totals[0] + 1
            )
        }
        if expected[id]["metrics"].is_object() {
            let report = arteliq::acceptance::project(&p)?;
            for (name, value) in expected[id]["metrics"].as_object().unwrap() {
                ensure!(
                    &report[name] == value,
                    "Mismatch in metrics.{name} for project #{}",
                    totals[0] + 1
                );
            }
            ensure!(report == expected[id]["metrics"], "Unexpected metric");
            for scenario in ["S", "L"] {
                let checks = arteliq::acceptance::check(
                    &report,
                    &arteliq::acceptance::scenario(scenario)?["thresholds"],
                );
                ensure!(
                    checks == expected[id]["checks"][scenario],
                    "Scenario mismatch {scenario} for project #{}",
                    totals[0] + 1
                );
            }
        }
        if expected[id]["stats"].is_object() {
            let stats = arteliq::analytics::stats(&p, false)?;
            let want = &expected[id]["stats"];
            for (name, value) in want.as_object().unwrap() {
                if name == "updated_at" {
                    ensure!(
                        (stats[name].as_f64().unwrap_or_default()
                            - value.as_f64().unwrap_or_default())
                        .abs()
                            < 0.00001,
                        "Timestamp mismatch"
                    );
                } else {
                    ensure!(
                        &stats[name] == value,
                        "Mismatch in stats.{name} for project #{}",
                        totals[0] + 1
                    );
                }
            }
            ensure!(
                arteliq::analytics::timelines(&log) == expected[id]["timelines"],
                "Timeline mismatch for project #{}",
                totals[0] + 1
            );
        }
        totals[0] += 1;
        totals[1] += array(&board["tasks"]).len();
        totals[2] += log.len();
        totals[3] += workers.as_object().unwrap().len();
        totals[4] += p.board.runs()?.len();
    }
    ensure!(
        totals[0]
            == expected
                .as_object()
                .map_or(0, serde_json::Map::<String, Json>::len)
            && totals[0] > 0,
        "Incomplete migration"
    );
    println!(
        "{}",
        json!({"projects":totals[0],"tasks":totals[1],"events":totals[2],"personas":totals[3],"attempts":totals[4],"all_fields_match":true})
    );
    Ok(())
}
