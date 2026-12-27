//! Append-only JSON lines shared between independent CLI processes and the dashboard.
use crate::{Json, Result, util::*};
use anyhow::ensure;
use regex::Regex;
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::LazyLock,
};
static SECRETS: LazyLock<Vec<(Regex, &'static str)>> = LazyLock::new(|| {
    [
    (r"-----BEGIN[^-\n]*PRIVATE KEY-----[\s\S]*?(?:-----END[^-\n]*-----|$)", "<закрытый ключ>"),
    (r"\bsk-(?:ant-|proj-)?[A-Za-z0-9_-]{12,}", "<ключ>"),
    (r"\b(?:github_pat_[A-Za-z0-9_]{20,}|gh[pousr]_[A-Za-z0-9]{20,})", "<токен GitHub>"),
    (r"\bxox[abpr]-[A-Za-z0-9-]{10,}", "<токен Slack>"),
    (r"\bAIza[0-9A-Za-z_-]{35}", "<ключ Google>"),
    (r"\bhf_[A-Za-z0-9]{30,}", "<токен Hugging Face>"),
    (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", "<ключ AWS>"),
    (r"\b\d{6,12}:[A-Za-z0-9_-]{30,}\b", "<токен Telegram>"),
    (r"(?i)\b(bearer|basic)(\s{1,16})[A-Za-z0-9._~+/=-]{8,}", "$1$2<скрыто>"),
    (r#"(?i)((?:key|token|secret|passw(?:or)?d|passwd|credentials?)["']?\s{0,8}[:=]\s{0,8})(?:"[^"\n]*"?|'[^'\n]*'?|[^\s,;}\]"']+)"#,"$1<скрыто>"),
    (r#"(?i)\b(passw(?:or)?d|passwd|secret)(\s{1,16})(?:"[^"\n]*"|'[^'\n]*')"#,"$1$2<скрыто>"),
    (r"://[^\s/:@]{1,64}:[^\s/@]{1,128}@","://<creds>@"),
    (r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}","<jwt>"),
    (r"(?i)\b[\w.+-]+@[\w-]+\.[\w.-]+","<e-mail>"),
].into_iter().map(|(p,repl)|(Regex::new(p).expect("literal regex"),repl)).collect()
});
pub fn redact(text: &str) -> String {
    let mut s = text.to_owned();
    for (re, repl) in &*SECRETS {
        if let std::borrow::Cow::Owned(clean) = re.replace_all(&s, *repl) {
            s = clean;
        }
    }
    s
}
pub fn clean(v: &mut Json) {
    match v {
        Json::Array(a) => a.iter_mut().for_each(clean),
        Json::Object(m) => {
            for (k, x) in m {
                let key = k.to_ascii_lowercase().replace('-', "_");
                if x.is_string()
                    && (matches!(
                        key.as_str(),
                        "authorization"
                            | "password"
                            | "secret"
                            | "token"
                            | "api_key"
                            | "access_token"
                            | "x_artel_token"
                            | "cookie"
                            | "refresh_token"
                    ) || key.ends_with("_api_key"))
                {
                    *x = json!("<скрыто>")
                } else {
                    clean(x)
                }
            }
        }
        Json::String(s) => *s = redact(s),
        _ => {}
    }
}

#[derive(Debug, Clone)]
pub struct Log {
    pub path: PathBuf,
}
impl Log {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
    /// Scan from the tail. An interrupted final append must not erase prior events or poison a new line.
    fn last(file: &mut File) -> Result<(u64, bool)> {
        let len = file.metadata()?.len();
        let mut size = 4096u64;
        loop {
            let offset = len.saturating_sub(size);
            file.seek(SeekFrom::Start(offset))?;
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)?;
            let needs_break = buf.last().is_some_and(|&c| c != b'\n');
            if let Some(n) = buf
                .split(|&c| c == b'\n')
                .skip(usize::from(offset > 0))
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .find_map(|bytes| serde_json::from_slice::<Json>(bytes).ok()?["seq"].as_u64())
            {
                return Ok((n, needs_break));
            }
            if offset == 0 {
                return Ok((0, needs_break));
            }
            size = size.saturating_mul(2);
        }
    }
    pub fn seq(&self) -> Result<u64> {
        match File::open(&self.path) {
            Ok(mut f) => Ok(Self::last(&mut f)?.0),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }
    pub fn emit(&self, kind: &str, mut payload: Json) -> Result<Json> {
        ensure!(payload.is_object(), "Expected event fields");
        clean(&mut payload);
        let _lock = lock(&self.path.with_extension("lock"))?;
        let mut f = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        let (seq, newline) = Self::last(&mut f)?;
        payload["seq"] = json!(
            seq.checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("Event sequence exhausted"))?
        );
        payload["ts"] = json!(now());
        payload["kind"] = json!(kind);
        let mut bytes = Vec::new();
        if newline {
            bytes.push(b'\n');
        }
        serde_json::to_writer(&mut bytes, &payload)?;
        bytes.push(b'\n');
        f.write_all(&bytes)?;
        Ok(payload)
    }
    pub fn read(&self, after: u64, limit: usize, kinds: &[&str]) -> Result<Vec<Json>> {
        let file = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.into()),
        };
        let mut rows = Vec::new();
        if limit == 0 {
            return Ok(rows);
        }
        for raw in BufReader::new(file).split(b'\n') {
            let Ok(v) = serde_json::from_slice::<Json>(&raw?) else {
                continue;
            };
            if number(&v["seq"]) > after
                && (kinds.is_empty() || kinds.contains(&string(&v["kind"])))
            {
                rows.push(v);
                if rows.len() == limit {
                    break;
                }
            }
        }
        Ok(rows)
    }
    pub fn all(&self) -> Result<Vec<Json>> {
        self.read(0, usize::MAX, &[])
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn append_after_bad_tail() -> Result<()> {
        let t = tempfile::tempdir()?;
        let log = Log::new(t.path().join("events.jsonl"));
        std::fs::write(&log.path, "{\"seq\":10}\n{\"seq\":1")?;
        let event=log.emit("test",json!({"seq":12,"kind":"spoof","nested":[{"password":"canary","input_tokens":4}],"body":"x AUTH_TOKEN=canary x"}))?;
        assert_eq!(event["seq"], 11);
        assert_eq!(event["kind"], "test");
        assert!(!event.to_string().contains("canary"));
        assert_eq!(event["nested"][0]["input_tokens"], 4);
        log.emit("test", json!({"large":"x".repeat(9000)}))?;
        assert_eq!(log.seq()?, 12);
        assert_eq!(log.read(10, 12, &["test"])?.len(), 2);
        Ok(())
    }
    #[test]
    fn independent_handles() -> Result<()> {
        let t = tempfile::tempdir()?;
        let log = Log::new(t.path().join("events.jsonl"));
        std::thread::scope(|s| {
            for _ in 0..6 {
                let log = log.clone();
                s.spawn(move || {
                    for _ in 0..20 {
                        log.emit("row", json!({})).unwrap();
                    }
                });
            }
        });
        let rows = log.all()?;
        assert_eq!(rows.len(), 120);
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(r["seq"], i + 1);
        }
        Ok(())
    }
    #[test]
    fn masks_credentials() {
        for v in [
            "Bearer 1234canary",
            "password = 'canary'",
            "tag@canary.test",
            "https://id:canary@host",
            "sk-canary12345678901234",
            "X-Artel-Token: canary",
        ] {
            assert!(!redact(v).contains("canary"));
        }
    }
}
