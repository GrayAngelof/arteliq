use super::*;
use crate::workspace;
use std::io::Write;
use tempfile::NamedTempFile;

pub fn digest(mut data: Json) -> String {
    data.sort_all_objects();
    sha(data.to_string())
}
pub fn tree(dir: &Path) -> Result<Json> {
    let mut files = BTreeMap::new();
    ensure!(
        dir.is_dir() && !dir.is_symlink(),
        "invalid benchmark folder"
    );
    for entry in walkdir::WalkDir::new(dir).follow_links(false) {
        let e = entry?;
        if e.file_type().is_dir() {
            continue;
        }
        ensure!(
            e.file_type().is_file(),
            "special files are not allowed in benchmarks"
        );
        let path = e
            .path()
            .strip_prefix(dir)?
            .to_str()
            .context("invalid benchmark filename")?
            .replace('\\', "/");
        ensure!(
            files.insert(path, workspace::digest(e.path())?).is_none(),
            "duplicate filename"
        );
    }
    Ok(json!(files))
}
pub fn summarize(rows: &[Json]) -> Json {
    let count = rows.len().max(1) as f64;
    let total = |k: &str| rows.iter().map(|r| num(&r[k])).sum::<f64>();
    let avg_time = rows
        .iter()
        .map(|r| {
            r["wall_s"]
                .as_f64()
                .unwrap_or_else(|| num(&r["duration_s"]))
        })
        .sum::<f64>()
        / count;
    let known = !rows.is_empty()
        && rows
            .iter()
            .all(|r| r["usd_known"] == true && r["cost_usd"].is_number());
    let mut out = json!({"tasks":rows.len(),"usd_known":known,"cost_usd":known.then(||round(total("cost_usd"),6)),"duration_mean_s":round(avg_time,6),
        "pass_rate":round(rows.iter().filter(|r|r["pass"]==true).count() as f64/count,6),
        "partial_mean":round(total("partial")/count,6)});
    for k in [
        "usage_missing",
        "tokens",
        "processed_tokens",
        "input_tokens",
        "output_tokens",
        "cached",
        "requests",
        "attempts",
        "rejections",
        "stalls",
        "audit_rounds",
    ] {
        out[k] = json!(
            rows.iter()
                .fold(0u64, |acc, r| acc.saturating_add(number(&r[k])))
        )
    }
    out
}
type Rows<'a> = BTreeMap<(&'a str, u64), &'a Json>;
fn index(suite: &Json) -> Result<Rows<'_>> {
    let rows = array(&suite["results"]);
    let repeat = suite
        .get("repeats")
        .map_or(Some(1), Json::as_u64)
        .context("invalid repeats")?;
    ensure!(
        !rows.is_empty() && repeat >= 1 && repeat <= rows.len() as u64,
        "empty or incomplete benchmark"
    );
    ensure!(
        suite["summary"]["tasks"] == rows.len(),
        "incorrect benchmark size"
    );
    let mut entries = BTreeMap::new();
    let mut ids = BTreeMap::new();
    let measured = suite.get("mode_hash").is_some();
    for row in rows {
        let id = string(&row["id"]);
        let n = match row.get("repeat") {
            None if repeat == 1 => 0,
            Some(v) => v.as_u64().context("invalid repeat")?,
            _ => bail!("missing repeat"),
        };
        ensure!(
            component(id)
                && !id.contains('#')
                && !id.trim().is_empty()
                && n < repeat
                && entries.insert((id, n), row).is_none(),
            "duplicate or invalid task/repeat {id}#{n}"
        );
        let hash = string(&row["task_hash"]);
        ensure!(
            ids.insert(id, hash).is_none_or(|prev| prev == hash),
            "different inputs in repetitions of {id}"
        );
        if measured {
            ensure!(
                !hash.is_empty()
                    && row["pass"].is_boolean()
                    && row["partial"]
                        .as_f64()
                        .is_some_and(|p| (0.0..=1.).contains(&p)),
                "invalid benchmark input or outcome"
            );
            ensure!(
                row["pass"] != true || row["partial"] == 1.0 || row["partial"] == 1,
                "inconsistent result"
            );
            if suite["protocol"] == "native-1" {
                ensure!(
                    row["usage_missing"].is_u64()
                        && row["tokens"].is_u64()
                        && row["wall_s"].as_f64().is_some_and(|v| v > 0.),
                    "invalid resource measurement for {id}"
                );
                ensure!(
                    row["usd_known"].is_boolean()
                        && (row["usd_known"] != true
                            || row["cost_usd"].as_f64().is_some_and(|v| v >= 0.)),
                    "inconsistent dollar estimate"
                );
                ensure!(
                    number(&row["input_tokens"]).checked_add(number(&row["output_tokens"]))
                        == row["tokens"].as_u64(),
                    "token total mismatch"
                );
                ensure!(
                    row["cached"]
                        .as_u64()
                        .and_then(|v| v.checked_add(number(&row["tokens"])))
                        == row["processed_tokens"].as_u64()
                        && row["processed_tokens"].is_u64(),
                    "incompatible cache count"
                );
                ensure!(
                    row["pass"] != true
                        || (row["exit"] == 0
                            && row["status"] == "done"
                            && !array(&row["checks"]).is_empty()
                            && array(&row["checks"]).iter().all(|c| c["exit"] == 0)),
                    "checks do not support a pass for {id}"
                );
            }
        }
    }
    ensure!(
        ids.len().checked_mul(repeat as usize) == Some(rows.len()),
        "missing benchmark repetitions"
    );
    if measured {
        ensure!(
            !string(&suite["mode_hash"]).is_empty(),
            "missing mode digest"
        );
        let expected = summarize(rows);
        if suite["protocol"] == "native-1" {
            ensure!(
                suite["summary"] == expected,
                "benchmark summary differs from measurements"
            )
        } else {
            for key in [
                "pass_rate",
                "partial_mean",
                "tokens",
                "usage_missing",
                "rejections",
                "stalls",
            ] {
                if let Some(v) = suite["summary"].get(key) {
                    ensure!(
                        (num(v) - num(&expected[key])).abs() <= 0.00051,
                        "legacy summary mismatch for {key}"
                    )
                }
            }
        }
    }
    Ok(entries)
}
pub fn check(suite: &Json) -> Result<()> {
    index(suite).map(drop)
}
pub fn subset(suite: &Json, ids: &[String]) -> Result<Json> {
    check(suite)?;
    let selected: BTreeSet<_> = ids.iter().map(String::as_str).collect();
    let mut out = suite.clone();
    let rows = out["results"].as_array_mut().context("missing rows")?;
    rows.retain(|r| selected.contains(string(&r["id"])));
    ensure!(
        rows.len() == ids.len() * suite["repeats"].as_u64().unwrap_or(1) as usize,
        "invalid benchmark subset"
    );
    out["summary"] = summarize(rows);
    check(&out)?;
    Ok(out)
}
/// The first complete resource measurement is retained across champion changes.
/// Atomic no-clobber publication also covers two benchmark processes finishing together.
pub fn anchor(home: &Path, suite: &mut Json) -> Result<()> {
    check(suite)?;
    if suite["mode_hash"].is_null()
        || number(&suite["summary"]["usage_missing"]) > 0
        || suite["synthetic"] == true
    {
        return Ok(());
    }
    let dir = beneath(home, "references")?;
    private_dir(&dir)?;
    let (mode, rt, commit) = (
        suite["mode_hash"].clone(),
        suite["runtime"].clone(),
        suite["commit"].clone(),
    );
    for row in suite["results"].as_array_mut().context("missing results")? {
        let key = digest(json!([
            mode,
            rt,
            row["id"],
            row["task_hash"],
            row["repeat"]
        ]));
        let path = beneath(&dir, format!("{key}.json"))?;
        if !path.try_exists()? {
            let mut v = json!({"commit":commit});
            for k in [
                "tokens",
                "processed_tokens",
                "wall_s",
                "duration_s",
                "cost_usd",
                "usd_known",
                "usage_missing",
                "cached",
            ] {
                v[k] = row[k].clone()
            }
            let mut f = NamedTempFile::new_in(&dir)?;
            serde_json::to_writer(&mut f, &v)?;
            f.flush()?;
            f.as_file().sync_all()?;
            if let Err(e) = f.persist_noclobber(&path)
                && e.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(e.error.into());
            }
        }
        row["reference"] = read_json(&path)?;
    }
    Ok(())
}
fn label(id: &str, n: u64, repeats: u64) -> String {
    if repeats > 1 {
        format!("{id}#{}", n + 1)
    } else {
        id.to_owned()
    }
}
pub fn compare(a: &Json, b: &Json) -> Result<Json> {
    let before = index(a)?;
    let after = index(b)?;
    ensure!(
        before.keys().eq(after.keys()),
        "benchmark task/repeat mismatch"
    );
    for k in ["protocol", "runtime", "mode_hash", "config", "synthetic"] {
        ensure!(a[k] == b[k], "benchmark {k} mismatch")
    }
    let mut pairs = vec![];
    let mut task = json!({});
    let (mut improved, mut regressed) = (vec![], vec![]);
    for ((id, n), row) in after {
        let old = before[&(id, n)];
        ensure!(
            old["task_hash"] == row["task_hash"],
            "inputs changed for {id}"
        );
        let key = label(id, n, number(&b["repeats"]));
        let p = num(&row["partial"]) - num(&old["partial"]);
        if (old["pass"] == true && row["pass"] != true) || p < 0. {
            regressed.push(key.clone())
        }
        if (old["pass"] != true && row["pass"] == true) || p > 0. {
            improved.push(key.clone())
        }
        let mut change = json!({"pass":[old["pass"],row["pass"]],"partial":round(p,6)});
        for k in [
            "cost_usd",
            "duration_s",
            "wall_s",
            "rejections",
            "tokens",
            "cached",
        ] {
            if let (Some(prev), Some(curr)) = (old[k].as_f64(), row[k].as_f64()) {
                change[k] = json!(round(curr - prev, 6))
            }
        }
        task[&key] = change;
        if ["tokens", "cost_usd", "wall_s", "duration_s"]
            .iter()
            .any(|k| old.get(*k).is_some() || row.get(*k).is_some())
        {
            let one = |r: &Json| summarize(std::slice::from_ref(r));
            let current = one(row);
            pairs.push(json!([key, one(old), current]));
            if old["reference"].is_object() {
                pairs.push(json!([
                    format!("{key} (fixed reference)"),
                    one(&old["reference"]),
                    current
                ]))
            }
        }
    }
    let (base, candidate) = (&a["summary"], &b["summary"]);
    let mut delta = json!({});
    for (k, v) in base.as_object().context("missing summary")? {
        if let (Some(prev), Some(curr)) = (v.as_f64(), candidate[k].as_f64()) {
            delta[k] = json!(round(curr - prev, 6))
        }
    }
    Ok(
        json!({"base":base,"candidate":candidate,"delta":delta,"per_task":task,"resource_pairs":pairs,"improved":improved,"regressed":regressed,"synthetic":a["synthetic"]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evolve::policy::Policy;
    fn row(id: &str, tokens: u64) -> Json {
        json!({"id":id,"repeat":0,"task_hash":sha(id),"status":"done","pass":true,"exit":0,"partial":1.,"checks":[{"exit":0}],"usage_missing":0,"tokens":tokens,"input_tokens":tokens-1,"output_tokens":1,"cached":300,"processed_tokens":tokens+300,"usd_known":false,"cost_usd":null,"wall_s":2.5})
    }
    fn suite(rows: Vec<Json>) -> Json {
        json!({"protocol":"native-1","mode_hash":"mode","runtime":"codex","summary":summarize(&rows),"results":rows,"repeats":1})
    }
    fn decide(a: &Json, b: &Json, adopt: bool) -> Result<Json> {
        Ok(Policy::default().decide(&compare(a, b)?, &json!({"ok":true}), adopt))
    }
    #[test]
    fn validate_inputs_and_fail_on_mismatched_or_forged_reports() -> Result<()> {
        let a = suite(vec![row("one", 90), row("two", 70)]);
        let b = suite(vec![row("two", 70), row("one", 90)]);
        assert_eq!(compare(&a, &b)?["delta"]["tokens"], 0.);
        for (ptr, value) in [
            ("/summary/tokens", json!(99)),
            ("/results/0/id", json!("one")),
            ("/results/0/repeat", json!(1)),
            ("/results/0/task_hash", json!("changed")),
            ("/results/0/checks/0/exit", json!(1)),
            ("/results/0/tokens", json!(0)),
            ("/runtime", json!("native")),
            ("/mode_hash", json!("confounded")),
            ("/repeats", json!(2)),
        ] {
            let mut bad = b.clone();
            *bad.pointer_mut(ptr).unwrap() = value;
            assert!(compare(&a, &bad).is_err(), "{ptr}");
        }
        assert!(check(&suite(vec![])).is_err());
        assert!(subset(&a, &["z".into()]).is_err());
        Ok(())
    }
    #[test]
    fn repetitions_are_paired_by_id_and_index_and_never_averaged_away() -> Result<()> {
        let mut second = row("t", 100);
        second["repeat"] = json!(1);
        let mut a = suite(vec![row("t", 100), second.clone()]);
        a["repeats"] = json!(2);
        second["pass"] = json!(false);
        second["partial"] = json!(0.5);
        let mut b = suite(vec![second, row("t", 80)]);
        b["repeats"] = json!(2);
        assert_eq!(compare(&a, &b)?["regressed"], json!(["t#2"]));
        assert_eq!(decide(&a, &b, true)?["accepted"], false);
        Ok(())
    }
    #[test]
    fn token_and_context_and_duration_limits_apply_per_task_without_a_dollar_quote() -> Result<()> {
        let baseline = suite(vec![row("a", 100), row("b", 500)]);
        let better = suite(vec![row("a", 80), row("b", 400)]);
        assert!(better["summary"]["cost_usd"].is_null());
        let decision = decide(&baseline, &better, false)?;
        assert_eq!(decision["accepted"], true);
        assert!(string(&decision["reason"]).contains("tokens -20.0%"));
        let bad = suite(vec![row("a", 170), row("b", 200)]);
        assert_eq!(decide(&baseline, &bad, true)?["accepted"], false);
        for (key, val) in [
            ("wall_s", json!(5.)),
            ("usage_missing", json!(1)),
            ("cached", json!(600)),
        ] {
            let mut high = row("a", 60);
            high[key] = val;
            high["processed_tokens"] = json!(number(&high["cached"]) + 60);
            assert_eq!(
                decide(&baseline, &suite(vec![high, row("b", 120)]), true)?["accepted"],
                false,
                "{key}"
            );
        }
        Ok(())
    }
    #[test]
    fn first_complete_measurement_is_an_independent_reference() -> Result<()> {
        let t = tempfile::tempdir()?;
        let mut first = suite(vec![row("a", 100)]);
        let mut later = suite(vec![row("a", 140)]);
        for x in [&mut first, &mut later] {
            anchor(t.path(), x)?
        }
        assert_eq!(later["results"][0]["reference"]["tokens"], 100);
        assert_eq!(
            decide(&later, &suite(vec![row("a", 160)]), true)?["accepted"],
            false
        );
        Ok(())
    }
    #[test]
    fn quality_cannot_be_claimed_by_a_deterministic_fixture() -> Result<()> {
        let mut a = suite(vec![row("one", 100)]);
        a["synthetic"] = json!(true);
        assert_eq!(decide(&a, &a, true)?["accepted"], false);
        Ok(())
    }
    #[test]
    fn cost_limits_and_unavailable_data_never_turn_into_spurious_savings() {
        let p = Policy::default();
        let before = json!({"usd_known":true,"cost_usd":1,"tokens":5});
        assert!(
            p.resources(
                &before,
                &json!({"usd_known":true,"cost_usd":1.4,"tokens":5}),
                true
            )
            .is_err()
        );
        assert_eq!(
            p.resources(
                &before,
                &json!({"usd_known":false,"cost_usd":null,"tokens":5}),
                true
            )
            .unwrap(),
            ("tokens", 0.)
        );
        assert!(
            p.resources(
                &before,
                &json!({"usd_known":true,"cost_usd":1.4,"tokens":0}),
                false
            )
            .is_err()
        );
        assert!(p.resources(&json!({}), &json!({}), false).is_err());
        assert!(
            Policy {
                max_time_increase: f64::NAN,
                ..Policy::default()
            }
            .validate()
            .is_err()
        )
    }
}
