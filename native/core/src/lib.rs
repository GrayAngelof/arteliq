//! Stateful decisions for the agent loop. No interpreter in the default build.
//! Port of artel.agent.LoopDetector, derived from Qwen Code's loopDetectionService
//! (Copyright Qwen Team, Apache-2.0). Offsets count Unicode scalars, not UTF-8 bytes.
use std::collections::{HashMap, VecDeque};

const CHUNK: usize = 50;
const HISTORY: usize = 20_000;
const TEXT_REPEATS: usize = 10;
const CALL_REPEATS: usize = 5;
type Decision = Option<&'static str>;

#[derive(Default)]
#[cfg_attr(feature = "pyo3", pyo3::pyclass)]
pub struct Detector {
    tool: Option<String>,
    count: usize,
    outcomes: VecDeque<i64>,
    text: Vec<char>,
    seen: HashMap<[char; CHUNK], Vec<usize>>,
    warned: bool,
}

impl Detector {
    pub fn tool(&mut self, key: &str) -> Decision {
        if self.tool.as_deref() != Some(key) {
            self.tool = Some(key.to_owned());
            self.count = 0;
        }
        self.count = self.count.saturating_add(1);
        match self.count.cmp(&CALL_REPEATS) {
            std::cmp::Ordering::Less => None,
            std::cmp::Ordering::Equal => Some("warn"),
            std::cmp::Ordering::Greater => Some("stop"),
        }
    }
    pub fn outcome(&mut self, key: i64, edited: bool, single: bool) -> Decision {
        if edited {
            self.outcomes.clear();
            return None;
        }
        if !single && self.outcomes.back().is_some_and(|last| *last != key) {
            self.count = 1
        }
        if self.outcomes.len() == 12 {
            self.outcomes.pop_front();
        }
        self.outcomes.push_back(key);
        let history = self.outcomes.make_contiguous();
        for period in (if single { 1 } else { 2 })..=3 {
            let repeats = if period == 1 { CALL_REPEATS } else { 3 };
            if history.len() < period * repeats {
                continue;
            }
            let block = &history[history.len() - period..];
            if period > 1 && block.iter().all(|&k| k == block[0]) {
                continue;
            }
            let matched = history
                .rchunks_exact(period)
                .take_while(|other| *other == block)
                .count();
            if matched > repeats {
                return Some("stop");
            }
            if matched == repeats {
                return Some("warn");
            }
        }
        None
    }
    pub fn text(&mut self, fragment: &str) -> Decision {
        let mut start = self.text.len().saturating_sub(CHUNK - 1);
        self.text.extend(fragment.chars());
        if self.text.len() > HISTORY {
            self.text.drain(..self.text.len() - HISTORY / 2);
            self.seen.clear();
            start = 0;
        }
        for (offset, chunk) in self.text[start..].windows(CHUNK).enumerate() {
            let first = chunk[0];
            let Some(&second) = chunk.iter().find(|&&c| c != first) else {
                continue;
            };
            if !chunk.iter().any(|&c| c != first && c != second) {
                continue;
            }
            let index = start + offset;
            let positions = self
                .seen
                .entry(chunk.try_into().expect("fixed window"))
                .or_default();
            positions.push(index);
            let n = positions.len();
            if n >= TEXT_REPEATS
                && (index - positions[n - TEXT_REPEATS]) * 2 <= CHUNK * 3 * (TEXT_REPEATS - 1)
            {
                self.text.clear();
                self.seen.clear();
                return Some(if std::mem::replace(&mut self.warned, true) {
                    "stop"
                } else {
                    "warn"
                });
            }
        }
        None
    }
}

#[cfg(feature = "pyo3")]
mod bindings {
    use super::*;
    use pyo3::prelude::*;
    #[pymethods]
    impl Detector {
        #[new]
        fn new() -> Self {
            Self::default()
        }
        fn observe_tool(&mut self, key: &str) -> Decision {
            self.tool(key)
        }
        fn observe_result(&mut self, key: i64, edited: bool, single: bool) -> Decision {
            self.outcome(key, edited, single)
        }
        fn observe_text(&mut self, text: &str) -> Decision {
            self.text(text)
        }
    }
    #[pymodule]
    fn arteliq_core(module: &Bound<'_, PyModule>) -> PyResult<()> {
        module.add_class::<Detector>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn periodic() {
        for period in 1..=3 {
            let mut d = Detector::default();
            let count = if period == 1 { 5 } else { 3 * period };
            for i in 0..count - 1 {
                assert_eq!(d.outcome(i % period, false, true), None)
            }
            assert_eq!(d.outcome(period - 1, false, true), Some("warn"));
            for i in 0..period - 1 {
                d.outcome(i, false, true);
            }
            assert_eq!(d.outcome(period - 1, false, true), Some("stop"));
            assert_eq!(d.outcome(0, true, true), None);
        }
    }
    #[test]
    fn mixed_unicode() {
        let mut d = Detector::default();
        assert_eq!(d.text(&"—".repeat(25_000)), None);
        let text = "Повторяем этот вызов ещё раз 🦀. ".repeat(18);
        assert_eq!(d.text(&text), Some("warn"));
        assert_eq!(d.text(&text), Some("stop"));
    }
    #[test]
    fn call_reset() {
        let mut d = Detector::default();
        for _ in 0..4 {
            assert_eq!(d.tool("read"), None)
        }
        assert_eq!(d.tool("read"), Some("warn"));
        assert_eq!(d.tool("read"), Some("stop"));
        assert_eq!(d.tool("edit"), None);
    }
}
