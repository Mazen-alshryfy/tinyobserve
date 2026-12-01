use std::fmt::{Display, Write};
use std::time::Duration;

use http::header::{AUTHORIZATION, HOST};
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tinyobserve_alerting::{Connector, Error, Notification, Notifier};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct NtfyNotifier {
    env: fn(&str) -> Option<String>,
    timeout: Duration,
}

impl NtfyNotifier {
    pub fn new(env: fn(&str) -> Option<String>) -> Self {
        Self {
            env,
            timeout: TIMEOUT,
        }
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn exchange(&self, connector: &Connector, n: &Notification) -> Result<(), String> {
        let server: Uri = connector.server.parse().map_err(fail)?;
        if server.scheme_str() == Some("https") {
            return Err("https is not supported yet, point the Connector at a plain http endpoint or a local TLS proxy"
                .into());
        }
        let authority = server.authority().ok_or("server has no host")?;
        let port = authority.port_u16().unwrap_or(80);
        let path = format!(
            "{}/{}",
            server.path().trim_end_matches('/'),
            percent_encode(&connector.topic)
        );
        let title = n.title();
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header(HOST, authority.as_str())
            .header(
                "Title",
                HeaderValue::from_bytes(title.as_bytes()).map_err(fail)?,
            )
            .header("Priority", if n.is_firing() { "high" } else { "default" })
            .header(
                "Tags",
                if n.is_firing() {
                    "rotating_light"
                } else {
                    "white_check_mark"
                },
            )
            .body(Full::new(Bytes::from(title)))
            .map_err(fail)?;
        if let Some(token) = connector.token_env.as_deref().and_then(self.env) {
            let value = HeaderValue::from_bytes(format!("Bearer {token}").as_bytes())
                .map_err(|_| "token is not a valid header value")?;
            request.headers_mut().insert(AUTHORIZATION, value);
        }

        let stream = TcpStream::connect((authority.host(), port))
            .await
            .map_err(fail)?;
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(fail)?;
        let _driver = AbortOnDrop(tokio::spawn(async move {
            let _ = connection.await;
        }));
        let response = sender.send_request(request).await.map_err(fail)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("server answered {}", response.status()))
        }
    }
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn fail(error: impl Display) -> String {
    error.to_string()
}

fn percent_encode(segment: &str) -> String {
    let mut out = String::new();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

impl Notifier for NtfyNotifier {
    async fn send(&self, connector: &Connector, notification: &Notification) -> Result<(), Error> {
        match tokio::time::timeout(self.timeout, self.exchange(connector, notification)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(text)) => Err(Error::Send(text)),
            Err(_) => Err(Error::Send("timed out".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use tinyobserve_alerting::State;

    use super::*;

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn env(name: &str) -> Option<String> {
        (name == "NTFY_TOKEN").then(|| "secret".into())
    }

    /// Answers one request with `status` (or never, when `None`) and returns the request text.
    fn serve(status: Option<u16>) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            loop {
                let n = stream.read(&mut buf).unwrap();
                seen.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&seen).to_lowercase();
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                    if body.len() >= len {
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
            match status {
                Some(code) => {
                    let reply = format!(
                        "HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    stream.write_all(reply.as_bytes()).unwrap();
                }
                None => while stream.read(&mut buf).is_ok_and(|n| n > 0) {},
            }
            String::from_utf8_lossy(&seen).to_lowercase()
        });
        (addr, thread)
    }

    fn connector(server: &str, topic: &str, token_env: Option<&str>) -> Connector {
        Connector {
            name: "a".into(),
            server: server.into(),
            topic: topic.into(),
            token_env: token_env.map(Into::into),
        }
    }

    fn notification(to: State) -> Notification {
        Notification {
            id: 1,
            connector: "a".into(),
            monitor: "hot".into(),
            labels: "host=a".into(),
            to,
            created_unix_nano: 0,
            next_unix_nano: 0,
        }
    }

    fn send(c: &Connector, to: State) -> Result<(), Error> {
        let notifier = NtfyNotifier::new(env).with_timeout(Duration::from_millis(300));
        block_on(notifier.send(c, &notification(to)))
    }

    fn delivered(base: &str, topic: &str, token: Option<&str>, to: State) -> String {
        let (addr, thread) = serve(Some(200));
        send(
            &connector(&format!("http://{addr}{base}"), topic, token),
            to,
        )
        .unwrap();
        thread.join().unwrap()
    }

    #[test]
    fn a_firing_notification_is_posted_with_high_priority() {
        let request = delivered("", "alerts", None, State::Firing);
        assert!(request.starts_with("post /alerts http/1.1"));
        assert!(request.contains("priority: high"));
        assert!(request.contains("title: hot firing: host=a"));
        assert!(request.contains("tags: rotating_light"));
        assert!(request.ends_with("hot firing: host=a"));
        assert!(!request.contains("authorization"));
    }

    #[test]
    fn a_recovery_has_default_priority_and_its_own_tag() {
        let request = delivered("", "alerts", None, State::Ok);
        assert!(request.contains("priority: default"));
        assert!(request.contains("tags: white_check_mark"));
        assert!(request.contains("title: hot recovered: host=a"));
    }

    #[test]
    fn the_token_is_sent_as_a_bearer() {
        let request = delivered("", "alerts", Some("NTFY_TOKEN"), State::Firing);
        assert!(request.contains("authorization: bearer secret"));
    }

    #[test]
    fn a_base_path_and_an_odd_topic_are_kept_and_encoded() {
        let request = delivered("/base/", "my alerts", None, State::Firing);
        assert!(request.starts_with("post /base/my%20alerts http/1.1"));
    }

    #[test]
    fn a_server_error_fails_without_leaking_the_token() {
        let (addr, thread) = serve(Some(500));
        let c = connector(&format!("http://{addr}"), "alerts", Some("NTFY_TOKEN"));
        let error = send(&c, State::Firing).unwrap_err().to_string();
        thread.join().unwrap();
        assert!(error.contains("500"));
        assert!(!error.contains("secret"));
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        let (addr, thread) = serve(None);
        let c = connector(&format!("http://{addr}"), "alerts", None);
        let error = send(&c, State::Firing).unwrap_err();
        thread.join().unwrap();
        assert!(error.to_string().contains("timed out"));
    }

    #[test]
    fn https_is_refused_for_now() {
        let c = connector("https://ntfy.example", "alerts", None);
        let error = send(&c, State::Firing).unwrap_err();
        assert!(error.to_string().contains("https is not supported yet"));
    }
}
