//! Per-project admission, interim counters and final settlement. Cache reads are
//! reported separately and cannot be charged a second time on resume.
use crate::{Json, Result, process::Stop, project::Project, util::*};
use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached: u64,
    pub cost_usd: f64,
}
impl Usage {
    pub fn counted(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }
    pub fn codex(v: &Json) -> Option<Self> {
        let cached = match v.get("cached_input_tokens") {
            Some(n) => n.as_u64()?,
            None => 0,
        };
        Some(Self {
            input_tokens: v["input_tokens"].as_u64()?.checked_sub(cached)?,
            output_tokens: v["output_tokens"].as_u64()?,
            cached,
            cost_usd: 0.0,
        })
    }
    pub fn anthropic(v: &Json) -> Option<Self> {
        Some(Self {
            input_tokens: v["input_tokens"]
                .as_u64()?
                .checked_add(number(&v["cache_creation_input_tokens"]))?,
            output_tokens: v["output_tokens"].as_u64()?,
            cached: number(&v["cache_read_input_tokens"]),
            cost_usd: 0.0,
        })
    }
    pub fn openai(v: &Json) -> Option<Self> {
        let cached = v["prompt_tokens_details"]["cached_tokens"]
            .as_u64()
            .or_else(|| v["prompt_cache_hit_tokens"].as_u64())
            .unwrap_or_default();
        Some(Self {
            input_tokens: v["prompt_tokens"].as_u64()?.checked_sub(cached)?,
            output_tokens: v["completion_tokens"].as_u64()?,
            cached,
            cost_usd: 0.0,
        })
    }
    pub fn delta(self, prev: Self) -> Option<Self> {
        Some(Self {
            input_tokens: self.input_tokens.checked_sub(prev.input_tokens)?,
            output_tokens: self.output_tokens.checked_sub(prev.output_tokens)?,
            cached: self.cached.checked_sub(prev.cached)?,
            cost_usd: (self.cost_usd - prev.cost_usd).max(0.0),
        })
    }
    pub fn add(&mut self, u: Self) {
        self.input_tokens = self.input_tokens.saturating_add(u.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(u.output_tokens);
        self.cached = self.cached.saturating_add(u.cached);
        self.cost_usd += u.cost_usd;
    }
}
#[derive(Clone, Default, Debug)]
pub struct Budget {
    state: Arc<State>,
}
#[derive(Debug, Default)]
struct State {
    pending: Mutex<HashMap<String, u64>>,
    changed: Condvar,
}
#[derive(Debug)]
pub struct Permit<'a> {
    guard: &'a Budget,
    project: &'a Project,
    id: String,
    settled: bool,
}
impl Budget {
    pub fn remaining(p: &Project) -> Result<Option<u64>> {
        let m = p.meta()?;
        let hours = p.config["budgets"]["max_hours"]
            .as_f64()
            .unwrap_or_default();
        ensure!(
            hours <= 0.0 || now() - m["created_at"].as_f64().unwrap_or_default() < hours * 3600.0,
            "time budget {hours}h exhausted"
        );
        if let Some(dollars) = p.config["budgets"]["max_cost_usd"].as_f64() {
            ensure!(
                dollars.is_finite()
                    && dollars > 0.0
                    && m["usage"]["cost_usd"].as_f64().unwrap_or(0.) < dollars,
                "reported cost budget exhausted"
            );
        }
        let limit = p.config.budget("max_total_tokens");
        if limit == 0 {
            return Ok(None);
        }
        let usage = &m["usage"];
        let spent = number(&usage["input_tokens"]).saturating_add(number(&usage["output_tokens"]));
        let remaining = limit.saturating_sub(spent);
        ensure!(
            remaining >= Self::reserve(p),
            "token budget {limit} exhausted, {remaining} left"
        );
        Ok(Some(remaining))
    }
    fn reserve(p: &Project) -> u64 {
        p.config
            .budget("min_call_tokens")
            .min(p.config.budget("max_total_tokens") / 10)
            .max(1)
    }
    pub fn admit<'a>(&'a self, p: &'a Project, stop: &Stop) -> Result<Permit<'a>> {
        let id = uid();
        let mut slots = self
            .state
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Budget mutex poisoned"))?;
        loop {
            stop.check()?;
            let Some(left) = Self::remaining(p)? else {
                break;
            };
            let reserve = Self::reserve(p);
            let held = slots
                .values()
                .fold(0u64, |acc, &v| acc.saturating_add(reserve.max(v)));
            if left.saturating_sub(held) >= reserve {
                break;
            }
            slots = self
                .state
                .changed
                .wait_timeout(slots, Duration::from_millis(100))
                .map_err(|_| anyhow::anyhow!("Budget wait failed"))?
                .0;
        }
        slots.insert(id.clone(), 0);
        Ok(Permit {
            guard: self,
            project: p,
            id,
            settled: false,
        })
    }
}
impl Permit<'_> {
    pub fn checkpoint(&self, usage: Usage) -> Result<bool> {
        let mut slots = self
            .guard
            .state
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Budget mutex poisoned"))?;
        let value = slots.get_mut(&self.id).context("No outstanding request")?;
        *value = (*value).max(usage.counted());
        Ok(match Budget::remaining(self.project) {
            Ok(Some(left)) => slots.values().copied().fold(0, u64::saturating_add) >= left,
            Ok(None) => false,
            Err(_) => true,
        })
    }
    pub fn settle(mut self, usage: Usage) -> Result<()> {
        let mut slots = self
            .guard
            .state
            .pending
            .lock()
            .map_err(|_| anyhow::anyhow!("Budget mutex poisoned"))?;
        self.project.charge(&json!(usage))?;
        slots.remove(&self.id);
        self.settled = true;
        self.guard.state.changed.notify_all();
        Ok(())
    }
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        if !self.settled
            && let Ok(mut slots) = self.guard.state.pending.lock()
        {
            slots.remove(&self.id);
            self.guard.state.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, project::Create};
    #[test]
    fn accounting_distinguishes_hits_and_writes() {
        let u =
            Usage::codex(&json!({"input_tokens":120,"cached_input_tokens":110,"output_tokens":2}))
                .unwrap();
        assert_eq!(u.counted(), 12);
        assert_eq!(u.cached, 110);
        assert_eq!(
            Usage::openai(
                &json!({"prompt_tokens":120,"prompt_cache_hit_tokens":110,"completion_tokens":2})
            ),
            Some(u)
        );
        assert_eq!(
            Usage::anthropic(
                &json!({"input_tokens":8,"cache_creation_input_tokens":2,"cache_read_input_tokens":110,"output_tokens":2})
            ),
            Some(u)
        );
        assert!(u.delta(Usage { cached: 140, ..u }).is_none());
        assert_eq!(u.delta(u), Some(Usage::default()));
        for v in [
            json!({"input_tokens":1,"cached_input_tokens":2,"output_tokens":0}),
            json!({"input_tokens":-1,"output_tokens":0}),
            json!({"input_tokens":true,"output_tokens":1}),
            json!({}),
        ] {
            assert!(Usage::codex(&v).is_none());
        }
    }
    #[test]
    fn resumed_spend_adds_only_the_increment_in_each_counter() {
        let mut total = Usage {
            input_tokens: 10,
            output_tokens: 4,
            cached: 45,
            cost_usd: 0.75,
        };
        let resumed = Usage {
            input_tokens: 27,
            output_tokens: 13,
            cached: 130,
            cost_usd: 1.25,
        };
        let charge = resumed.delta(total).expect("monotone session counters");
        assert_eq!(
            charge,
            Usage {
                input_tokens: 17,
                output_tokens: 9,
                cached: 85,
                cost_usd: 0.5,
            }
        );
        assert_eq!(charge.counted(), 26);
        total.add(charge);
        assert_eq!(total, resumed);
        total.add(resumed.delta(total).unwrap());
        assert_eq!(total, resumed, "repeated counter reports must be free");
        let corrected = Usage {
            cost_usd: 1.0,
            ..resumed
        };
        assert_eq!(corrected.delta(total), Some(Usage::default()));
        assert!(
            Usage {
                input_tokens: 26,
                ..resumed
            }
            .delta(total)
            .is_none()
        );
        assert!(
            Usage {
                output_tokens: 12,
                ..resumed
            }
            .delta(total)
            .is_none()
        );
    }
    #[test]
    fn outstanding_slots_block_admission_and_settle_once() -> Result<()> {
        let d = tempfile::tempdir()?;
        let cfg = Config::at(d.path().to_owned(), None)?
            .override_with(json!({"budgets":{"max_total_tokens":100}}));
        let p = Project::create(&cfg, "budget", Create::default())?;
        let b = Budget::default();
        let stop = Stop::default();
        let first = b.admit(&p, &stop)?;
        let u = Usage {
            input_tokens: 95,
            cached: 500,
            ..Default::default()
        };
        assert!(!first.checkpoint(u)?);
        std::thread::scope(|s| {
            let waiting = s.spawn(|| b.admit(&p, &stop).is_err());
            std::thread::sleep(Duration::from_millis(35));
            assert!(!waiting.is_finished());
            first.settle(u).unwrap();
            assert!(waiting.join().unwrap());
        });
        assert_eq!(p.meta()?["usage"]["input_tokens"], 95);
        assert_eq!(p.meta()?["usage"]["requests"], 1);
        assert!(Budget::remaining(&p).is_err());
        Ok(())
    }
    #[test]
    fn cancelled_slot_is_released() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?
            .override_with(json!({"budgets":{"max_total_tokens":1}}));
        let p = Project::create(&cfg, "one", Create::default())?;
        let b = Budget::default();
        let stop = Stop::default();
        {
            let slot = b.admit(&p, &stop)?;
            assert!(slot.checkpoint(Usage {
                output_tokens: 1,
                ..Default::default()
            })?);
        }
        let _another = b.admit(&p, &stop)?;
        Ok(())
    }
}
