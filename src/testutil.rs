//! Loopback-only deterministic services for transport contract tests.
use crate::{Json, Result};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{Duration, Instant},
};
pub fn serve(responses: Vec<Json>) -> Result<(String, thread::JoinHandle<Vec<Json>>)> {
    let sock = TcpListener::bind(("127.0.0.1", 0))?;
    sock.set_nonblocking(true)?;
    let endpoint = format!("http://{}", sock.local_addr()?);
    let handle = thread::spawn(move || {
        let mut calls = vec![];
        for body in responses {
            let start = Instant::now();
            let (mut conn, _) = loop {
                if let Ok(v) = sock.accept() {
                    break v;
                }
                if start.elapsed() > Duration::from_secs(8) {
                    return calls;
                }
                thread::sleep(Duration::from_millis(10));
            };
            conn.set_nonblocking(false).unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
            let mut input = BufReader::new(&conn);
            let mut length = 0;
            loop {
                let mut field = String::new();
                if input.read_line(&mut field).unwrap() == 0 || field == "\r\n" {
                    break;
                }
                if let Some(n) = field.to_lowercase().strip_prefix("content-length: ") {
                    length = n.trim().parse().unwrap();
                }
            }
            let mut data = vec![0; length];
            input.read_exact(&mut data).unwrap();
            calls.push(serde_json::from_slice(&data).unwrap_or_default());
            let reply = body.to_string();
            write!(conn,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",reply.len(),reply).unwrap();
        }
        calls
    });
    Ok((endpoint, handle))
}
