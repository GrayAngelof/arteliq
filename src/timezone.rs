//! IANA timezone data is embedded for consistently formatted times on all hosts.
use crate::{Json, Result, config::Config, util::*};
use anyhow::ensure;
use chrono::{Local, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::json;
pub fn zone(cfg: &Config) -> Option<Tz> {
    string(&cfg["ui"]["timezone"]).trim().parse().ok()
}
fn system() -> Option<Tz> {
    if let Ok(env) = std::env::var("TZ")
        && let Ok(v) = env.trim_start_matches(':').parse()
    {
        return Some(v);
    }
    if let Ok(real) = std::fs::canonicalize("/etc/localtime")
        && let Some((_, tail)) = real.to_string_lossy().split_once("zoneinfo/")
        && let Ok(zone) = tail.parse()
    {
        return Some(zone);
    }
    std::fs::read_to_string("/etc/timezone")
        .ok()?
        .trim()
        .parse()
        .ok()
}
pub fn info(c: &Config) -> Json {
    let configured = zone(c);
    let effective = configured
        .or_else(system)
        .map(|z| z.name().to_string())
        .unwrap_or_else(|| Local::now().format("%Z").to_string());
    json!({"configured":configured.map_or("",|v|v.name()),"effective":effective})
}
pub fn fmt(c: &Config, ts: f64, pattern: &str) -> String {
    let Some(date) = Utc.timestamp_opt(ts as i64, 0).single() else {
        return String::new();
    };
    if let Some(z) = zone(c).or_else(system) {
        date.with_timezone(&z).format(pattern).to_string()
    } else {
        date.with_timezone(&Local).format(pattern).to_string()
    }
}
pub fn patch(name: &Json) -> Result<Json> {
    ensure!(name.is_null() || name.is_string(), "Invalid time zone");
    let s = string(name).trim();
    ensure!(
        s.is_empty() || s.parse::<Tz>().is_ok(),
        "Неизвестный часовой пояс"
    );
    Ok(json!({"ui":{"timezone":(!s.is_empty()).then_some(s)}}))
}
