//! Embedded dashboard. Slow filesystem and provider operations never run on
//! the async I/O threads. Nothing binds outside loopback in local mode.
pub mod auth;
pub mod files;
mod http;
mod routes;
pub mod view;
use crate::{Result, config::Config, process::Stop, runner::Runner, util::*};
use anyhow::{Context, ensure};
use axum::Router;
use std::{
    net::{IpAddr, SocketAddr, TcpListener},
    sync::Arc,
    time::Duration,
};

struct App {
    instance: String,
    runner: Runner,
    auth: Option<auth::Auth>,
    doctor: crate::doctor::Jobs,
    installer: crate::providers::Installer,
    codex: crate::providers::Login,
    claude: crate::providers::Login,
}
type State = Arc<App>;
pub struct Server {
    app: State,
    listener: TcpListener,
    address: SocketAddr,
    pub token: Option<String>,
}
pub(crate) fn instance_file(c: &Config, port: u16) -> Result<std::path::PathBuf> {
    beneath(&c.home, format!(".web-{port}.instance"))
}
fn loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}
impl Server {
    pub fn bind(
        cfg: Config,
        host: Option<&str>,
        port: u16,
        remote: bool,
        shutdown: Stop,
    ) -> Result<Self> {
        let host = host.unwrap_or_else(|| {
            if remote {
                cfg["web"]["host"].as_str().unwrap_or("0.0.0.0")
            } else {
                "127.0.0.1"
            }
        });
        ensure!(
            remote || loopback(host),
            "Use --remote to listen beyond localhost"
        );
        let listener = TcpListener::bind((host.trim_matches(['[', ']']), port))
            .with_context(|| format!("Cannot listen on {host}:{port}"))?;
        let address = listener.local_addr()?;
        ensure!(
            remote || address.ip().is_loopback(),
            "Local dashboard requires a loopback interface"
        );
        listener.set_nonblocking(true)?;
        let auth = remote.then(|| auth::Auth::new(&cfg));
        let token = auth
            .as_ref()
            .map(|a| a.initialize(false))
            .transpose()?
            .flatten();
        // This public random identifier coordinates local launchers. It
        // carries no access rights and reveals neither a directory nor a token.
        let instance = uid();
        atomic(&instance_file(&cfg, address.port())?, instance.as_bytes())?;
        let app = Arc::new(App {
            instance,
            runner: Runner::new(cfg, shutdown),
            doctor: Default::default(),
            installer: Default::default(),
            codex: Default::default(),
            claude: Default::default(),
            auth,
        });
        Ok(Self {
            app,
            listener,
            address,
            token,
        })
    }
    pub fn address(&self) -> SocketAddr {
        self.address
    }
    pub fn serve(self) -> Result<()> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(2)
            .max_blocking_threads(64)
            .thread_name("arteliq-http")
            .build()?;
        let runner = self.app.runner.clone();
        crate::telegram::background(&runner);
        let recovery = crate::evolve::engine::background(&runner);
        let stop = runner.shutdown.clone();
        let app = self.app.clone();
        let checking = runner.clone();
        let address = self.address;
        let router = Router::new().fallback(http::serve).with_state(self.app);
        let result = runtime.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(self.listener)?;
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                while !stop.cancelled() && !checking.begin_restart() {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
        });
        app.codex.cancel();
        app.claude.cancel();
        runner.close();
        if let Some(worker) = recovery {
            let _ = worker.join();
        }
        runtime.shutdown_timeout(Duration::from_secs(5));
        result?;
        if let Some(exe) = runner.updater.restart() {
            let cfg = runner.config();
            let mut cmd = std::process::Command::new(exe);
            cmd.env("ARTEL_HOME", &cfg.home).args([
                "web",
                "--port",
                &address.port().to_string(),
                "--host",
                &address.ip().to_string(),
            ]);
            if let Some(path) = &cfg.source {
                cmd.arg("--config").arg(path);
            }
            if app.auth.is_some() {
                cmd.arg("--remote");
            }
            if let Some(provider) = cfg["provider"].as_str() {
                cmd.arg("--provider").arg(provider);
            }
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                return Err(cmd.exec().into());
            }
            #[cfg(not(unix))]
            {
                let _replacement = cmd.spawn()?;
            }
        }
        Ok(())
    }
}
pub fn serve(
    cfg: Config,
    host: Option<&str>,
    port: Option<u16>,
    remote: bool,
    stop: Stop,
) -> Result<()> {
    let port = port.unwrap_or_else(|| cfg.port());
    let remote = remote || flag(&cfg["web"]["remote"]);
    let server = Server::bind(cfg, host, port, remote, stop)?;
    println!("Arteliq http://{}/", server.address());
    if let Some(token) = &server.token {
        println!("Токен удалённого доступа показывается один раз.\n{token}");
    }
    if remote {
        eprintln!("Удалённый доступ включён. Для подключения через сеть используйте HTTPS.");
    }
    server.serve()
}
