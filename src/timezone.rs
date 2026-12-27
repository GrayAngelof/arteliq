//! Keep an embedded fallback for hosts with no system timezone database.
use crate::{Json, Result, config::Config, util::*};
use anyhow::ensure;
use jiff::{Timestamp, fmt::strtime, tz::TimeZone};
use serde_json::json;
fn lookup(name: &str) -> Option<TimeZone> {
    if name.is_empty()
        || name.len() > 128
        || name.split('/').any(|s| {
            s.is_empty()
                || matches!(s, "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        })
    {
        return None;
    }
    TimeZone::get(name).ok()
}
pub fn zone(cfg: &Config) -> Option<TimeZone> {
    lookup(string(&cfg["ui"]["timezone"]).trim())
}
pub fn info(c: &Config) -> Json {
    let configured = zone(c);
    let effective = configured.clone().unwrap_or_else(TimeZone::system);
    let name = effective
        .iana_name()
        .map(str::to_owned)
        .unwrap_or_else(|| effective.to_offset(Timestamp::now()).to_string());
    json!({"configured":configured.as_ref().and_then(TimeZone::iana_name).unwrap_or_default(),"effective":name})
}
pub fn fmt(c: &Config, ts: f64, pattern: &str) -> String {
    if !ts.is_finite() {
        return String::new();
    }
    let Ok(date) = Timestamp::from_second(ts as i64) else {
        return String::new();
    };
    let local = date.to_zoned_datetime(zone(c).unwrap_or_else(TimeZone::system));
    strtime::format(pattern, &local).unwrap_or_default()
}
pub fn patch(name: &Json) -> Result<Json> {
    ensure!(name.is_null() || name.is_string(), "Invalid time zone");
    let s = string(name).trim();
    ensure!(
        s.is_empty() || lookup(s).is_some(),
        "Неизвестный часовой пояс"
    );
    Ok(json!({"ui":{"timezone":(!s.is_empty()).then_some(s)}}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_zones_and_dst() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let cfg = Config::at(temp.path().to_path_buf(), None)?
            .override_with(patch(&json!("Europe/Berlin"))?);
        assert_eq!(
            fmt(&cfg, 1767225600., "%Y-%m-%d %H:%M %Z"),
            "2026-01-01 01:00 CET"
        );
        assert_eq!(
            fmt(&cfg, 1782864000., "%Y-%m-%d %H:%M %Z"),
            "2026-07-01 02:00 CEST"
        );
        assert!(fmt(&cfg, f64::INFINITY, "%H").is_empty());
        assert!(patch(&json!("Etc/GMT+1")).is_ok());
        assert!(patch(&json!("../../etc/timezone")).is_err());
        assert!(patch(&json!(false)).is_err());
        assert!(patch(&Json::Null)?["ui"]["timezone"].is_null());
        Ok(())
    }
}
