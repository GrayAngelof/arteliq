//! Remote mode only. Session and preview secrets are scoped to one installation.
//! The legacy on-disk format is preserved, including session revocation on rotation.
use crate::{Json, Result, config::Config, util::*};
use anyhow::{Context, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde_json::json;
use sha2::Sha256;
use std::{
    collections::{HashMap, VecDeque},
    net::IpAddr,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};
use subtle::ConstantTimeEq;
type Hmac256 = Hmac<Sha256>;
static SLOTS: LazyLock<[Mutex<()>; 4]> = LazyLock::new(Default::default);
pub struct Auth {
    home: PathBuf,
    pub ttl: u64,
    attempts: Mutex<HashMap<IpAddr, VecDeque<f64>>>,
}
pub enum Login {
    Success(String),
    Wrong,
    Wait(u64),
}
fn derive(token: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let params =
        scrypt::Params::new(14, 8, 1, 32).map_err(|_| anyhow::anyhow!("scrypt parameters"))?;
    let mut bytes = [0; 32];
    scrypt::scrypt(token.as_bytes(), salt, &params, &mut bytes)
        .map_err(|_| anyhow::anyhow!("scrypt output size"))?;
    Ok(bytes)
}
fn sign(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut mac = Hmac256::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(msg);
    mac.finalize().into_bytes().into()
}
impl Auth {
    pub fn new(c: &Config) -> Self {
        let days = c["web"]["session_days"].as_f64().unwrap_or(30.);
        Self {
            home: c.home.clone(),
            ttl: (days * 86400.).clamp(1., 315360000.) as u64,
            attempts: Mutex::default(),
        }
    }
    fn load(&self) -> Result<Json> {
        let path = beneath(&self.home, "web_auth.json")?;
        if !path.exists() {
            return Ok(json!({}));
        }
        read_json(&path)
    }
    fn save(&self, v: &Json) -> Result<()> {
        let path = beneath(&self.home, "web_auth.json")?;
        #[cfg(unix)]
        if path.is_file() {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        write_json(&path, v)
    }
    pub fn has_token(&self) -> bool {
        self.load().is_ok_and(|v| v["token"].is_object())
    }
    pub fn initialize(&self, force: bool) -> Result<Option<String>> {
        let _lock = lock(&self.home.join(".auth.lock"))?;
        if !force && self.load()?["token"].is_object() {
            return Ok(None);
        }
        let token = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 24]>());
        let salt = rand::random::<[u8; 16]>();
        let hash = derive(&token, &salt)?;
        self.save(&json!({"token":{"algo":"scrypt","n":16384,"r":8,"p":1,"salt":hex::encode(salt),"hash":hex::encode(hash),"created":now()},"sessions":{}}))?;
        Ok(Some(token))
    }
    pub fn login(&self, token: &str, ip: IpAddr) -> Result<Login> {
        {
            let now = now();
            let mut fails = self
                .attempts
                .lock()
                .map_err(|_| anyhow::anyhow!("Auth lock poisoned"))?;
            if fails.len() >= 10000 && !fails.contains_key(&ip) {
                fails.retain(|_, v| v.back().is_some_and(|t| now - t < 600.));
                if fails.len() >= 10000 {
                    return Ok(Login::Wait(60));
                }
            }
            let hits = fails.entry(ip).or_default();
            hits.retain(|v| now - v < 600.);
            if hits.len() >= 5 {
                return Ok(Login::Wait((600. - (now - hits[0])).ceil().max(1.) as u64));
            }
            hits.push_back(now);
        }
        if token.is_empty() || token.len() > 4096 {
            return Ok(Login::Wrong);
        }
        let Some(_permit) = SLOTS.iter().find_map(|slot| slot.try_lock().ok()) else {
            return Ok(Login::Wait(5));
        };
        let rec = self.load()?["token"].clone();
        if rec["algo"] != "scrypt" || rec["n"] != 16384 || rec["r"] != 8 || rec["p"] != 1 {
            return Ok(Login::Wrong);
        }
        let salt = hex::decode(string(&rec["salt"]))?;
        let expected = hex::decode(string(&rec["hash"]))?;
        if salt.len() != 16
            || expected.len() != 32
            || !bool::from(derive(token, &salt)?.as_slice().ct_eq(&expected))
        {
            return Ok(Login::Wrong);
        }
        let _guard = lock(&self.home.join(".auth.lock"))?;
        let mut db = self.load()?;
        if db["token"] != rec {
            return Ok(Login::Wrong);
        }
        let sessions = db["sessions"]
            .as_object_mut()
            .context("Invalid web sessions")?;
        let now = now();
        sessions.retain(|_, s| s["expires"].as_f64().unwrap_or_default() > now);
        let sid = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
        sessions.insert(
            sha(&sid),
            json!({"created":now,"expires":now+self.ttl as f64}),
        );
        self.save(&db)?;
        if let Ok(mut m) = self.attempts.lock() {
            m.remove(&ip);
        }
        Ok(Login::Success(sid))
    }
    pub fn valid(&self, sid: &str) -> bool {
        !sid.is_empty()
            && self.load().is_ok_and(|m| {
                m["sessions"][sha(sid)]["expires"]
                    .as_f64()
                    .is_some_and(|exp| exp > now())
            })
    }
    pub fn logout(&self, sid: &str) -> Result<()> {
        if sid.is_empty() {
            return Ok(());
        }
        let _guard = lock(&self.home.join(".auth.lock"))?;
        let mut db = self.load()?;
        if let Some(s) = db["sessions"].as_object_mut()
            && s.remove(&sha(sid)).is_some()
        {
            self.save(&db)?;
        }
        Ok(())
    }
    fn preview_key(&self) -> Result<[u8; 32]> {
        let hash = hex::decode(string(&self.load()?["token"]["hash"]))?;
        ensure!(hash.len() == 32, "No remote token");
        Ok(sign(&hash, b"artel-preview-v1"))
    }
    pub fn preview_token(&self, slug: &str, rel: &str) -> Result<String> {
        ensure!(safe_relative(rel), "Invalid preview path");
        let exp = now() as u64 + 600;
        let dir = rel.rsplit_once('/').map_or("", |v| v.0);
        let sig = sign(
            &self.preview_key()?,
            format!("{slug}\n{dir}\n{exp}").as_bytes(),
        );
        Ok(format!("{exp}.{}", hex::encode(sig)))
    }
    pub fn preview_ok(&self, token: &str, slug: &str, rel: &str) -> bool {
        if !safe_relative(rel) || !component(slug) || token.len() > 78 {
            return false;
        }
        let Some((exp, signature)) = token.split_once('.') else {
            return false;
        };
        let (Ok(exp), Ok(sig), Ok(key)) = (
            exp.parse::<u64>(),
            hex::decode(signature),
            self.preview_key(),
        ) else {
            return false;
        };
        if (exp as f64) < now() || sig.len() != 32 {
            return false;
        }
        let mut s = rel;
        loop {
            s = s.rsplit_once('/').map_or("", |v| v.0);
            let want = sign(&key, format!("{slug}\n{s}\n{exp}").as_bytes());
            if bool::from(want.as_slice().ct_eq(&sig)) {
                return true;
            }
            if s.is_empty() {
                return false;
            }
        }
    }
}
pub fn safe_relative(rel: &str) -> bool {
    rel.len() <= 4096 && rel.split('/').all(component) && !rel.chars().any(char::is_control)
}
pub fn session(cookie: &str) -> &str {
    cookie
        .split(';')
        .find_map(|v| v.trim().strip_prefix("artel_session="))
        .unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rate_and_cookie() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let a = Auth::new(&cfg);
        let ip = "127.0.0.1".parse()?;
        for _ in 0..5 {
            assert!(matches!(a.login("", ip)?, Login::Wrong))
        }
        assert!(matches!(a.login("", ip)?, Login::Wait(_)));
        assert_eq!(session("name=x; artel_session=abc; x=y"), "abc");
        assert!(!a.valid(""));
        Ok(())
    }
    #[test]
    fn rotation_revokes_sessions_and_html_previews() -> Result<()> {
        let t = tempfile::tempdir()?;
        let cfg = Config::at(t.path().to_owned(), None)?;
        let a = Auth::new(&cfg);
        let b = Auth::new(&cfg);
        let token = a.initialize(false)?.unwrap();
        assert!(b.initialize(false)?.is_none());
        let ip = "::1".parse()?;
        let Login::Success(sid) = b.login(&token, ip)? else {
            panic!("Login failed")
        };
        assert!(a.valid(&sid));
        assert!(!a.valid("x"));
        let stored = std::fs::read_to_string(t.path().join("web_auth.json"))?;
        assert!(!stored.contains(&token) && !stored.contains(&sid));
        let link = a.preview_token("one", "app/index.html")?;
        assert!(b.preview_ok(&link, "one", "app/assets/data.json"));
        for invalid in [
            "other.html",
            "../app/one",
            "app/../x",
            "app\\x",
            "/app/a",
            "app//a",
            "app/\na",
        ] {
            assert!(!b.preview_ok(&link, "one", invalid));
        }
        assert!(!b.preview_ok(&link, "two", "app/index.html"));
        b.initialize(true)?;
        assert!(!a.valid(&sid));
        assert!(!a.preview_ok(&link, "one", "app/index.html"));
        Ok(())
    }
}
