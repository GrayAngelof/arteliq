//! Coverage totals come directly from LLVM. The risk report estimates per-
//! function coverage from executable line entries, independent of path prefixes.
use super::architecture::Function;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::Value;
use std::{collections::BTreeMap, fs, path::Path, process::Command};
const LIMITS: &str = "quality/limits.json";
fn limit(data: &[u8]) -> Result<f64> {
    let v: Value = serde_json::from_slice(data)?;
    let n = v["minimum_line_coverage"]
        .as_f64()
        .context("Missing minimum_line_coverage")?;
    ensure!((0.0..=100.).contains(&n), "Invalid coverage limit");
    Ok(n)
}
fn floor(base: Option<&str>) -> Result<f64> {
    let n = limit(&fs::read(LIMITS)?)?;
    if let Some(base) = base {
        let previous = Command::new("git")
            .args(["show", &format!("{base}:{LIMITS}")])
            .output()?;
        if previous.status.success() {
            ensure!(n >= limit(&previous.stdout)?, "Coverage threshold lowered")
        }
    }
    Ok(n)
}
fn risk(complexity: usize, share: f64) -> f64 {
    let c = complexity as f64;
    c * c * (1. - share).powi(3) + c
}
#[derive(Serialize)]
struct Risk<'a> {
    function: &'a Function,
    covered: usize,
    total: usize,
    crap: f64,
}
fn lines(segments: &Value) -> Result<BTreeMap<usize, bool>> {
    let mut data = BTreeMap::new();
    for segment in segments
        .as_array()
        .context("Export detailed JSON, including segments")?
    {
        if segment[3] != true || segment[4] != true || segment[5] == true {
            continue;
        }
        let line = usize::try_from(segment[0].as_u64().context("Missing source line")?)?;
        let hit = segment[2].as_u64().context("Missing hit count")? > 0;
        *data.entry(line).or_insert(false) |= hit;
    }
    Ok(data)
}
pub(super) fn check(
    dir: &Path,
    input: &Path,
    functions: &[Function],
    base: Option<&str>,
) -> Result<()> {
    let floor = floor(base)?;
    let v: Value = serde_json::from_slice(&fs::read(input)?)?;
    let data = &v["data"][0];
    let totals = &data["totals"]["lines"];
    let percent = totals["percent"]
        .as_f64()
        .context("Missing LLVM line coverage")?;
    let mut scores = vec![];
    for file in data["files"].as_array().context("Missing files")? {
        let path = Path::new(file["filename"].as_str().context("Missing path")?);
        let by_line = lines(&file["segments"])?;
        for f in functions
            .iter()
            .filter(|f| path.ends_with(&f.path) && f.path.starts_with("src/"))
        {
            let total = by_line.range(f.first..=f.last).count();
            if total == 0 {
                continue;
            }
            let covered = by_line
                .range(f.first..=f.last)
                .filter(|(_, hit)| **hit)
                .count();
            let crap = (100. * risk(f.complexity, covered as f64 / total as f64)).round() / 100.;
            scores.push(Risk {
                function: f,
                covered,
                total,
                crap,
            })
        }
    }
    ensure!(!scores.is_empty(), "No measured Rust functions");
    scores.sort_by(|a, b| b.crap.total_cmp(&a.crap));
    fs::write(dir.join("risk.json"), serde_json::to_vec_pretty(&scores)?)?;
    let flagged = scores.iter().filter(|s| s.crap >= 10.).count();
    eprintln!(
        "Native lines {percent:.2}% ({}/{}), minimum {floor:.1}%. {flagged}/{} functions at CRAP >= 10.",
        totals["covered"],
        totals["count"],
        scores.len()
    );
    for item in scores.iter().take(8) {
        let f = item.function;
        eprintln!(
            "  {}:{} {}  {:.2} ({} of {} lines)",
            f.path, f.first, f.name, item.crap, item.covered, item.total
        );
    }
    ensure!(percent >= floor, "Coverage below project minimum");
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_segments_do_not_inflate_line_count() -> Result<()> {
        let data = lines(&serde_json::json!([
            [1, 2, 1, true, true, false],
            [1, 4, 0, true, true, false],
            [2, 1, 0, false, false, false],
            [3, 5, 0, true, true, false]
        ]))?;
        assert_eq!(data, BTreeMap::from([(1, true), (3, false)]));
        assert_eq!(risk(3, 0.), 12.);
        assert_eq!(risk(3, 1.), 3.);
        assert!(limit(br#"{"minimum_line_coverage":120}"#).is_err());
        Ok(())
    }
}
