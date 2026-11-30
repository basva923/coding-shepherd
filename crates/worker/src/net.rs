//! Outgoing TCP connections, through the configured HTTP proxy when one
//! applies to the target (see `shepherd_protocol::proxy`).
//!
//! A proxied connection is a `CONNECT` tunnel: once the proxy has answered
//! `200`, the stream behaves like a direct one, and TLS and everything above
//! it run end to end between this process and the target.

use shepherd_protocol::proxy::{self, connect_status};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// A proxy's answer to `CONNECT` is a status line and a few headers.
const MAX_PROXY_ANSWER: usize = 16 * 1024;

/// Open a connection to `host:port`. `tls` says whether TLS will be spoken
/// on it, which decides between the HTTPS and the HTTP proxy.
pub async fn connect(tls: bool, host: &str, port: u16) -> Result<TcpStream, String> {
    let work = async {
        let Some(server) = proxy::current().server_for(tls, host, port)? else {
            return TcpStream::connect((host, port)).await.map_err(|e| format!("cannot connect to {host}:{port}: {e}"));
        };
        let via = format!("proxy {}:{}", server.host, server.port);
        let mut stream = TcpStream::connect((server.host.as_str(), server.port)).await.map_err(|e| format!("cannot connect to the {via}: {e}"))?;
        stream.write_all(server.connect_request(host, port).as_bytes()).await.map_err(|e| format!("{via}: {e}"))?;
        // Read byte by byte up to the end of the header: anything after it
        // already belongs to the tunnelled connection.
        let mut head = Vec::with_capacity(256);
        loop {
            let mut byte = [0u8; 1];
            if stream.read(&mut byte).await.map_err(|e| format!("{via}: {e}"))? == 0 {
                return Err(format!("the {via} closed the connection"));
            }
            head.push(byte[0]);
            if let Some(answer) = connect_status(&head) {
                return answer.map(|()| stream).map_err(|e| format!("{e} (while reaching {host}:{port} through the {via})"));
            }
            if head.len() > MAX_PROXY_ANSWER {
                return Err(format!("the {via} sent an answer that is not HTTP"));
            }
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, work).await.map_err(|_| format!("connecting to {host}:{port} timed out"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use shepherd_protocol::proxy::ProxyConfig;
    use tokio::net::TcpListener;

    /// A proxy that accepts one `CONNECT`, records it, and — when it agrees —
    /// relays bytes to `upstream` (a port on this machine).
    async fn one_shot_proxy(status: &'static str, upstream: u16) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            let (mut client, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                let mut byte = [0u8; 1];
                client.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
            }
            client.write_all(format!("HTTP/1.1 {status}\r\nVia: test\r\n\r\n").as_bytes()).await.unwrap();
            if status.starts_with("200") {
                let mut target = TcpStream::connect(("127.0.0.1", upstream)).await.unwrap();
                let _ = tokio::io::copy_bidirectional(&mut client, &mut target).await;
            }
            String::from_utf8(head).unwrap()
        });
        (port, task)
    }

    #[tokio::test]
    async fn connections_are_tunnelled_through_the_proxy() {
        // The target: says hello and echoes four bytes back.
        let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target_port = target.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = target.accept().await.unwrap();
            socket.write_all(b"hello ").await.unwrap();
            let mut buf = [0u8; 4];
            socket.read_exact(&mut buf).await.unwrap();
            socket.write_all(&buf).await.unwrap();
        });

        // The name of the target only means something to the proxy: this
        // side never resolves it.
        let (proxy_port, proxy) = one_shot_proxy("200 Connection established", target_port).await;
        proxy::set(ProxyConfig { http: format!("http://user:pw@127.0.0.1:{proxy_port}"), ..Default::default() });
        let mut stream = connect(false, "shepherd.internal.test", 7700).await.unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut answer = [0u8; 10];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"hello ping");
        drop(stream);
        let request = proxy.await.unwrap();
        assert!(request.starts_with("CONNECT shepherd.internal.test:7700 HTTP/1.1\r\n"), "{request}");
        assert!(request.contains("Proxy-Authorization: Basic dXNlcjpwdw==\r\n"), "{request}");

        // A proxy that refuses says why.
        let (refusing_port, _refusing) = one_shot_proxy("403 Forbidden", 0).await;
        proxy::set(ProxyConfig { https: format!("http://127.0.0.1:{refusing_port}"), ..Default::default() });
        let error = connect(true, "shepherd.example.com", 443).await.unwrap_err();
        assert!(error.contains("403") && error.contains("shepherd.example.com:443"), "{error}");

        // No proxy for the target: a direct connection.
        proxy::set(ProxyConfig::default());
        let direct = TcpListener::bind("127.0.0.1:0").await.unwrap();
        assert!(connect(false, "127.0.0.1", direct.local_addr().unwrap().port()).await.is_ok());
    }
}
