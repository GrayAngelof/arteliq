//! Never hide a task regression behind a cheaper aggregate. The same limits
//! apply to every task/repetition, its initial reference and the whole suite.
use super::*;
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub cost_tolerance: f64,
    pub max_token_increase: f64,
    pub max_time_increase: f64,
    pub max_cost_increase: f64,
    pub adopt_cost_increase: f64,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            cost_tolerance: 0.15,
            max_token_increase: 0.50,
            max_time_increase: 0.50,
            max_cost_increase: 0.50,
            adopt_cost_increase: 0.25,
        }
    }
}
impl Policy {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            [
                self.cost_tolerance,
                self.max_token_increase,
                self.max_time_increase,
                self.max_cost_increase,
                self.adopt_cost_increase
            ]
            .iter()
            .all(|v| v.is_finite() && *v >= 0.),
            "invalid resource limits"
        );
        Ok(())
    }
    pub fn resources(&self, b: &Json, c: &Json, adopt: bool) -> Result<(&'static str, f64)> {
        self.validate()?;
        ensure!(
            number(&b["usage_missing"]) == 0 && number(&c["usage_missing"]) == 0,
            "incomplete usage; remeasure before selection"
        );
        let mut primary = None;
        for (k, limit) in [
            ("duration_mean_s", self.max_time_increase),
            ("processed_tokens", self.max_token_increase),
            ("tokens", self.max_token_increase),
            (
                "cost_usd",
                if adopt {
                    self.adopt_cost_increase
                } else {
                    self.max_cost_increase
                },
            ),
        ] {
            if k == "cost_usd" && (b["usd_known"] != true || c["usd_known"] != true) {
                continue;
            }
            if b[k].is_null() && c[k].is_null() {
                continue;
            }
            let before = b[k].as_f64().context(format!("invalid {k}"))?;
            let after = c[k].as_f64().context(format!("invalid {k}"))?;
            if before == 0. && after == 0. {
                continue;
            }
            ensure!(
                before > 0. && after >= 0. && (after > 0. || k == "cost_usd"),
                "missing or incompatible {k}"
            );
            let ratio = after / before - 1.;
            ensure!(
                ratio <= limit + 1e-12,
                "{k} {:+.1}% exceeds +{:.1}% allowance",
                ratio * 100.,
                limit * 100.
            );
            primary = Some((k, ratio));
        }
        primary.context("no comparable resource measurements")
    }
    pub(super) fn compare_resources(&self, cmp: &Json, adopt: bool) -> Result<(&'static str, f64)> {
        for pair in array(&cmp["resource_pairs"]) {
            self.resources(&pair[1], &pair[2], adopt)
                .with_context(|| string(&pair[0]).to_owned())?;
        }
        self.resources(&cmp["base"], &cmp["candidate"], adopt)
    }
    fn consider(&self, cmp: &Json, tests: &Json, adopt: bool) -> Result<(f64, String)> {
        ensure!(
            tests["ok"] == true,
            "checks failed: {}",
            string(&tests["summary"])
        );
        ensure!(
            cmp["synthetic"] != true,
            "scripted measurements cannot promote a revision"
        );
        let failed = strings(&cmp["regressed"]);
        ensure!(failed.is_empty(), "regressed tasks: {}", failed.join(", "));
        let (unit, ratio) = self.compare_resources(cmp, adopt)?;
        let d = &cmp["delta"];
        let (pass, partial) = (
            d["pass_rate"].as_f64().context("missing pass rate")?,
            d["partial_mean"].as_f64().context("missing partial rate")?,
        );
        ensure!(pass >= 0. && partial >= 0., "quality declined");
        let (reject, stall) = (num(&d["rejections"]), num(&d["stalls"]));
        let mut score = pass * 10. + partial - 0.5 * ratio.max(0.) - 0.05 * reject - 0.1 * stall;
        let why = if adopt {
            "planned change, no regression"
        } else if pass > 0. || partial > 0. {
            "quality improved"
        } else if ratio <= -self.cost_tolerance + 1e-12 && ratio < 0. {
            score += 0.5;
            "resource use reduced"
        } else if (reject < 0. || stall < 0.) && ratio <= 0.05000001 {
            score += 0.2;
            "fewer rejections or stalls"
        } else {
            bail!("no measurable gain ({unit} {:+.1}%)", ratio * 100.)
        };
        Ok((score, format!("{why} ({unit} {:+.1}%)", ratio * 100.)))
    }
    pub fn decide(&self, cmp: &Json, tests: &Json, adopt: bool) -> Json {
        match self.consider(cmp, tests, adopt) {
            Ok((score, reason)) => json!({"accepted":true,"score":round(score,6),"reason":reason}),
            Err(e) => json!({"accepted":false,"score":-1,"reason":format!("{e:#}")}),
        }
    }
}
