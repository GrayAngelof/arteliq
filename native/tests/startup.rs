use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    thread,
    time::Duration,
};

struct Home(PathBuf);
impl Home {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("arteliq-{name}-{}", std::process::id()));
        fs::create_dir(&p).unwrap();
        let browser = p.join("google-chrome");
        fs::write(
            &browser,
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$ARTEL_HOME/opened\"\n",
        )
        .unwrap();
        fs::set_permissions(browser, fs::Permissions::from_mode(0o700)).unwrap();
        Self(p)
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_arteliq"));
        c.env("ARTEL_HOME", &self.0)
            .env("ARTELIQ_PYTHON", self.0.join("missing"))
            .env_remove("ARTELIQ_PYTHON_ONLY")
            .env("PATH", &self.0);
        c
    }
}
impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn status_without_python() {
    let h = Home::new("status");
    let project = h.0.join("projects/пример");
    fs::create_dir_all(&project).unwrap();
    let name = "я".repeat(66);
    fs::write(
        project.join("project.json"),
        format!(r#"{{"name":"{name}","status":"done"}}"#),
    )
    .unwrap();
    let out = h.cmd().arg("status").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!("{:<42} {:<14} {}\n", "пример", "done", "я".repeat(60))
    );
}
#[test]
fn print_without_contacting_a_server() {
    let h = Home::new("print");
    let out = h
        .cmd()
        .args(["app", "--port=8790", "--print"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, b"http://127.0.0.1:8790/\n");
    assert!(!h.0.join("app-profile").exists());
}
fn probe(name: &str, response: &'static str, ok: bool) {
    let h = Home::new(name);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let job = thread::spawn(move || {
        let (mut s, _) = listener.accept().unwrap();
        let mut request = [0; 1024];
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut n = 0;
        while !request[..n].ends_with(b"\r\n\r\n") {
            let count = s.read(&mut request[n..]).unwrap();
            assert_ne!(count, 0);
            n += count;
        }
        assert!(request[..n].starts_with(b"GET /manifest.webmanifest "));
        s.write_all(response.as_bytes()).unwrap();
    });
    let out = h.cmd().args(["app", "--port", &port]).output().unwrap();
    job.join().unwrap();
    assert_eq!(
        out.status.success(),
        ok,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let opened = h.0.join("opened");
    if ok {
        let expected = format!(
            "--app=http://127.0.0.1:{port}/\n--user-data-dir={}/app-profile\n",
            h.0.display()
        );
        for _ in 0..100 {
            if fs::read_to_string(&opened).ok().as_ref() == Some(&expected) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(fs::read_to_string(opened).unwrap(), expected);
        assert_eq!(
            h.0.join("app-profile")
                .metadata()
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    } else {
        assert!(!h.0.join("app-profile").exists());
    }
}
#[test]
fn warm_without_python() {
    probe(
        "warm",
        "HTTP/1.0 200 OK\r\n\r\n{\"name\":\"Arteliq\"}",
        true,
    )
}
#[test]
fn unrelated_server() {
    probe(
        "foreign",
        "HTTP/1.0 200 OK\r\n\r\n{\"name\":\"Other\"}",
        false,
    )
}
#[test]
fn redirect_not_followed() {
    probe(
        "redirect",
        "HTTP/1.0 302 Found\r\n\r\n{\"name\":\"Arteliq\"}",
        false,
    )
}
#[test]
fn fallback_preserves_args_and_exit() {
    let h = Home::new("fallback");
    let script = h.0.join("python");
    fs::write(&script, "#!/bin/sh\nprintf '%s\\n' \"$@\"\nexit 23\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let out = h
        .cmd()
        .env("ARTELIQ_PYTHON", script)
        .args(["comment", "a b;$X"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(23));
    assert_eq!(out.stdout, b"-I\n-m\nartel.cli\ncomment\na b;$X\n");
}

#[test]
fn configured_port_and_cli_override() {
    let h = Home::new("port");
    for (args, port) in [
        (vec!["app", "--print"], 8790),
        (vec!["app", "--port=8791", "--print"], 8791),
    ] {
        let out = h
            .cmd()
            .env("ARTEL_PORT", "8790")
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, format!("http://127.0.0.1:{port}/\n").as_bytes());
    }
}

#[test]
fn version_is_available_without_python() {
    let h = Home::new("version");
    let out = h.cmd().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        out.stdout,
        concat!("arteliq ", env!("CARGO_PKG_VERSION"), "\n").as_bytes()
    );
}
