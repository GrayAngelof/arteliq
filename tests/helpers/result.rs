//! A real standalone deliverable. No external runtime.
fn main(){
    use std::io::{Read,Write};
    let server=std::net::TcpListener::bind(("127.0.0.1",std::env::var("PORT").unwrap().parse::<u16>().unwrap())).unwrap();
    for mut socket in server.incoming().flatten(){
        let mut buf=[0;2048];if socket.read(&mut buf).unwrap_or(0)>0{
            let _=socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nArteliq");
        }
    }
}
