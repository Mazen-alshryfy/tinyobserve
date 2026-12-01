use std::fmt::Write;
use std::sync::Arc;
use std::time::Duration;

use http::header::{AUTHORIZATION, HOST};
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use tinyobserve_alerting::{Connector, Error, Notification, Notifier};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct NtfyNotifier {
    env: fn(&str) -> Option<String>,
    timeout: Duration,
    tls: TlsConnector,
}

impl NtfyNotifier {
    pub fn new(env: fn(&str) -> Option<String>) -> Self {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Self {
            env,
            timeout: TIMEOUT,
            tls: tls_connector(roots),
        }
    }

    #[cfg(test)]
    fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    #[cfg(test)]
    fn with_roots(mut self, roots: RootCertStore) -> Self {
        self.tls = tls_connector(roots);
        self
    }

    async fn exchange(
        &self,
        connector: &Connector,
        n: &Notification,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let Connector::Ntfy(connector) = connector else {
            return Err("not an ntfy connector".into());
        };
        let server: Uri = connector.server.parse()?;
        let authority = server.authority().ok_or("server has no host")?;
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
            .header("Title", HeaderValue::from_bytes(title.as_bytes())?)
            .header("Priority", if n.is_firing() { "high" } else { "default" })
            .header(
                "Tags",
                if n.is_firing() {
                    "rotating_light"
                } else {
                    "white_check_mark"
                },
            )
            .body(Full::new(Bytes::from(title)))?;
        if let Some(token) = connector.token_env.as_deref().and_then(self.env) {
            let value = HeaderValue::from_bytes(format!("Bearer {token}").as_bytes())
                .map_err(|_| "token is not a valid header value")?;
            request.headers_mut().insert(AUTHORIZATION, value);
        }

        let stream = TcpStream::connect((authority.host(), port(&server))).await?;
        if server.scheme_str() == Some("https") {
            let name = ServerName::try_from(authority.host().to_owned())?;
            let stream = self.tls.connect(name, stream).await?;
            post(stream, request).await
        } else {
            post(stream, request).await
        }
    }
}

async fn post(
    io: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    request: Request<Full<Bytes>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(io)).await?;
    let _driver = AbortOnDrop(tokio::spawn(async move {
        let _ = connection.await;
    }));
    let response = sender.send_request(request).await?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("server answered {}", response.status()).into())
    }
}

fn tls_connector(roots: RootCertStore) -> TlsConnector {
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    TlsConnector::from(Arc::new(config))
}

fn port(server: &Uri) -> u16 {
    server
        .port_u16()
        .unwrap_or(if server.scheme_str() == Some("https") {
            443
        } else {
            80
        })
}

struct AbortOnDrop(JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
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
            Ok(Err(err)) => Err(Error::Send(err)),
            Err(_) => Err(Error::Send("timed out".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    use rcgen::{CertifiedKey, KeyPair};
    use tinyobserve_alerting::{NtfyConnector, State};
    use tokio_rustls::rustls::crypto::ring;
    use tokio_rustls::rustls::pki_types::PrivateKeyDer;
    use tokio_rustls::rustls::{ServerConfig, ServerConnection, StreamOwned};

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
        serve_with(status, None)
    }

    fn serve_tls(
        status: Option<u16>,
        cert: &CertifiedKey<KeyPair>,
    ) -> (String, JoinHandle<String>) {
        let key = PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();
        let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key)
            .unwrap();
        serve_with(status, Some(Arc::new(config)))
    }

    fn serve_with(
        status: Option<u16>,
        tls: Option<Arc<ServerConfig>>,
    ) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let thread = std::thread::spawn(move || {
            let (tcp, _) = listener.accept().unwrap();
            match tls {
                Some(config) => {
                    let conn = ServerConnection::new(config).unwrap();
                    answer(StreamOwned::new(conn, tcp), status)
                }
                None => answer(tcp, status),
            }
        });
        (addr, thread)
    }

    fn answer(mut stream: impl Read + Write, status: Option<u16>) -> String {
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        while let Ok(n) = stream.read(&mut buf) {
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
        if !seen.is_empty() {
            match status {
                Some(code) => {
                    let reply = format!(
                        "HTTP/1.1 {code} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    );
                    stream.write_all(reply.as_bytes()).unwrap();
                    stream.flush().unwrap();
                }
                None => while stream.read(&mut buf).is_ok_and(|n| n > 0) {},
            }
        }
        String::from_utf8_lossy(&seen).to_lowercase()
    }

    fn connector(server: &str, topic: &str, token_env: Option<&str>) -> Connector {
        Connector::Ntfy(NtfyConnector {
            name: "a".into(),
            server: server.into(),
            topic: topic.into(),
            token_env: token_env.map(Into::into),
        })
    }

    fn notification(to: State) -> Notification {
        Notification {
            id: 1,
            connector: "a".into(),
            monitor: "hot".into(),
            labels: "host=a".into(),
            group: r#"{"host":{"s":"a"}}"#.into(),
            from: State::Ok,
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

    fn trusting(cert: &CertifiedKey<KeyPair>) -> NtfyNotifier {
        let mut roots = RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        NtfyNotifier::new(env)
            .with_roots(roots)
            .with_timeout(Duration::from_secs(5))
    }

    fn self_signed(name: &str) -> CertifiedKey<KeyPair> {
        rcgen::generate_simple_self_signed(vec![name.into()]).unwrap()
    }

    #[test]
    fn https_delivers_over_tls_with_a_verified_certificate() {
        let cert = self_signed("127.0.0.1");
        let (addr, thread) = serve_tls(Some(200), &cert);
        let c = connector(&format!("https://{addr}"), "alerts", Some("NTFY_TOKEN"));
        block_on(trusting(&cert).send(&c, &notification(State::Firing))).unwrap();
        let request = thread.join().unwrap();
        assert!(request.starts_with("post /alerts http/1.1"));
        assert!(request.contains("priority: high"));
        assert!(request.contains("title: hot firing: host=a"));
        assert!(request.contains("tags: rotating_light"));
        assert!(request.contains("authorization: bearer secret"));
        assert!(request.contains(&format!("host: {addr}")));
    }

    #[test]
    fn an_untrusted_certificate_fails_and_names_the_error() {
        let cert = self_signed("127.0.0.1");
        let (addr, thread) = serve_tls(Some(200), &cert);
        let c = connector(&format!("https://{addr}"), "alerts", None);
        let notifier = NtfyNotifier::new(env).with_timeout(Duration::from_secs(5));
        let error = block_on(notifier.send(&c, &notification(State::Firing))).unwrap_err();
        assert!(matches!(&error, Error::Send(_)) && error.to_string().contains("UnknownIssuer"));
        let mut cause = std::error::Error::source(&error);
        let mut has_io = false;
        while let Some(err) = cause {
            has_io |= err.is::<std::io::Error>();
            cause = err.source();
        }
        assert!(has_io);
        assert!(!error.to_string().contains("timed out"));
        assert!(thread.join().unwrap().is_empty());
    }

    #[test]
    fn a_certificate_for_another_name_fails() {
        let cert = self_signed("localhost");
        let (addr, thread) = serve_tls(Some(200), &cert);
        let c = connector(&format!("https://{addr}"), "alerts", None);
        let error = block_on(trusting(&cert).send(&c, &notification(State::Firing))).unwrap_err();
        thread.join().unwrap();
        assert!(
            matches!(&error, Error::Send(_)) && error.to_string().contains("not valid for name")
        );
    }

    #[test]
    fn https_defaults_to_port_443() {
        assert_eq!(port(&"https://ntfy.sh".parse().unwrap()), 443);
        assert_eq!(port(&"http://ntfy.lan".parse().unwrap()), 80);
        assert_eq!(port(&"https://h:8443".parse().unwrap()), 8443);
    }
}
