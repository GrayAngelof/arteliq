//! Independent reference calculations. cargo run --example verify_fixtures
//! recomputes both hidden JSON files without trusting candidate output.
use anyhow::ensure;
use arteliq::{Json, Result, util::*};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
fn sales(path: &Path) -> Result<Json> {
    let mut total = 0i64;
    let (mut revenue, mut products) = (BTreeMap::new(), BTreeMap::new());
    for line in csv::Reader::from_path(path)?.records() {
        let row = line?;
        let (whole, cents) = row[4].split_once('.').unwrap_or((&row[4], "0"));
        let price = whole.parse::<i64>()? * 100 + format!("{cents:0<2}").parse::<i64>()?;
        let amount = row[3].parse::<i64>()? * price;
        total += amount;
        *revenue.entry(row[1].to_owned()).or_insert(0i64) += amount;
        *products.entry(row[2].to_owned()).or_insert(0i64) += amount;
    }
    let best = products.into_iter().max_by_key(|pair| pair.1).unwrap().0;
    let groups = revenue
        .into_iter()
        .map(|(k, v)| (k, v as f64 / 100.))
        .collect::<BTreeMap<_, _>>();
    Ok(json!({"total_revenue":total as f64/100.,"by_region":groups,"top_product":best}))
}
fn access(path: &Path) -> Result<Json> {
    let text = fs::read_to_string(path)?;
    let rx = fancy_regex::Regex::new(
        r#"^(\S+) \S+ \S+ \[[^\]]+\] "(\S+) (\S+) [^"]*" (\d{3}) (\d+) "[^"]*" "[^"]*"$"#,
    )?;
    let (mut ips, mut sizes) = (BTreeSet::new(), vec![]);
    let (mut status, mut paths) = (BTreeMap::new(), BTreeMap::new());
    let mut malformed = 0u64;
    for line in text.lines() {
        let Some(m) = rx.captures(line)? else {
            malformed += 1;
            continue;
        };
        ips.insert(m.get(1).unwrap().as_str());
        let key = m.get(3).unwrap().as_str().split('?').next().unwrap();
        *paths.entry(key).or_insert(0u64) += 1;
        *status.entry(m.get(4).unwrap().as_str()).or_insert(0u64) += 1;
        sizes.push(m[5].parse::<u64>()?);
    }
    sizes.sort_unstable();
    let mut top = paths.into_iter().collect::<Vec<_>>();
    top.sort_by_key(|(key, count)| (std::cmp::Reverse(*count), *key));
    top.truncate(5);
    Ok(
        json!({"total":sizes.len(),"malformed":malformed,"status_counts":status,"top_paths":top,"unique_ips":ips.len(),"p95_bytes":sizes[(95*sizes.len()).div_ceil(100)-1]}),
    )
}
fn verify(write: bool) -> Result<()> {
    let tasks = Path::new(env!("CARGO_MANIFEST_DIR")).join("evals/tasks");
    for (name, data) in [
        (
            "csv-report",
            sales(&tasks.join("csv-report/seed/sales.csv"))?,
        ),
        (
            "log-stats",
            access(&tasks.join("log-stats/seed/access.log"))?,
        ),
    ] {
        let p = tasks.join(name).join("hidden/expected.json");
        if write {
            write_json(&p, &data)?;
        }
        ensure!(data == read_json(&p)?, "stale reference: {name}");
        println!("{name} {data}");
    }
    Ok(())
}
fn main() -> Result<()> {
    verify(std::env::args().nth(1).as_deref() == Some("--write"))
}
#[test]
fn hidden_truth_matches_source_data() -> Result<()> {
    verify(false)
}
