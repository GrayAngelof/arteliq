//! Confirm connectivity ourselves. Text printed by a failing check is not
//! evidence that the machine is offline or that a check can be weakened.
use super::*;
use std::net::{TcpStream, ToSocketAddrs};
use url::Url;
fn endpoint(p: &Project, runtime: &str) -> (String, u16) {
    let spec = routing::endpoint(&p.config, p.config.value("provider"));
    let base = match runtime {
        "codex" => "https://chatgpt.com",
        "claude_code" => "https://api.anthropic.com",
        _ => spec["base_url"]
            .as_str()
            .unwrap_or("https://api.anthropic.com"),
    };
    if !routing::local(base) {
        for var in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            if let Ok(addr) = std::env::var(var) {
                let full = if addr.contains("://") {
                    addr
                } else {
                    format!("http://{addr}")
                };
                if let Ok(proxy) = Url::parse(&full)
                    && let Some(host) = proxy.host_str()
                {
                    let port = proxy.port().unwrap_or(match proxy.scheme() {
                        "https" => 443,
                        "http" => 8080,
                        _ => 1080,
                    });
                    return (host.trim_matches(['[', ']']).into(), port);
                }
            }
        }
    }
    let Ok(u) = Url::parse(base) else {
        return (String::new(), 0);
    };
    (
        u.host_str().unwrap_or("").trim_matches(['[', ']']).into(),
        u.port_or_known_default().unwrap_or(443),
    )
}
fn reachable(host: &str, port: u16) -> bool {
    host.is_empty()
        || (host, port).to_socket_addrs().is_ok_and(|mut addrs| {
            addrs.any(|a| TcpStream::connect_timeout(&a, Duration::from_secs(3)).is_ok())
        })
}
impl Manager<'_> {
    pub(super) fn outage(&mut self, out: &Outcome, role: &str, id: Option<&str>) -> Result<bool> {
        let p = self.p;
        let why = reason(out);
        let kind = routing::classify(&why);
        if !matches!(kind, "limit" | "network") && out.status != "limited" {
            return Ok(false);
        }
        if role == "worker"
            && let Some(id) = id
        {
            p.board
                .update(id, json!({"status":"ready","backoff_until":0}))?;
        }
        if self.pause.is_some() || self.stop.cancelled() {
            return Ok(true);
        }
        if kind == "network" {
            let (host, port) = endpoint(p, &out.runtime);
            self.wait_connection(&host, port, &why)?;
        } else {
            let route = routing::Route::select(p, role, None).ok();
            if let Some(r) = route.as_ref()
                && r.runtime != out.runtime
                && r.limited_until.is_none()
            {
                self.note(
                    "provider_switch",
                    json!({"task_id":id,"to":r.runtime,"job":role,"reason":why}),
                )?;
                return Ok(true);
            }
            let until = route
                .and_then(|r| r.limited_until)
                .or_else(|| routing::retry_at(&why))
                .unwrap_or(now() + 900.);
            self.note(
                "provider_limit",
                json!({"task_id":id,"until":until,"job":role,"reason":why}),
            )?;
            if role == "worker"
                && let Some(id) = id
            {
                p.board.update(id, json!({"backoff_until":until}))?;
            } else {
                while now() < until && self.budget()? {
                    self.stop
                        .sleep(Duration::from_secs_f64((until - now()).clamp(0., 2.)))?;
                    if !routing::limits(&p.config)[&out.runtime].is_number() {
                        break;
                    }
                }
            }
        }
        Ok(true)
    }
    fn wait_connection(&mut self, host: &str, port: u16, why: &str) -> Result<()> {
        let p = self.p;
        let since = now();
        let setting = |k: &str, f: f64| p.config[k].as_f64().unwrap_or(f).clamp(0.02, 86400.);
        let mut delay = setting("network_probe_s", 10.);
        let mut escalated = false;
        loop {
            let next = now() + delay;
            let info = json!({"since":since,"reason":clip(why,300),"next_probe":next,"escalated":escalated});
            p.set(json!({"network_wait":info}))?;
            self.note(
                if delay == setting("network_probe_s", 10.) {
                    "network_wait"
                } else {
                    "network_probe_failed"
                },
                info,
            )?;
            while now() < next {
                if !self.budget()? {
                    return Ok(());
                }
                self.stop
                    .sleep(Duration::from_secs_f64((next - now()).clamp(0., 1.)))?;
            }
            if reachable(host, port) {
                p.set(json!({"network_wait":null}))?;
                self.note(
                    "network_back",
                    json!({"probe":format!("{host}:{port}"),"waited_s":now()-since}),
                )?;
                break;
            }
            if !escalated && now() - since >= setting("network_wait_escalate_s", 300.) {
                escalated = true;
                self.note(
                    "network_wait_escalated",
                    json!({"reason":why,"waited_s":now()-since}),
                )?;
            }
            delay = (delay * 2.).min(setting("network_probe_max_s", 120.));
        }
        Ok(())
    }
}
