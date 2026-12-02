use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use http::header::{AUTHORIZATION, CONTENT_TYPE, HOST};
use http::uri::PathAndQuery;
use http::{HeaderValue, Method, Request, Uri};
use http_body_util::Full;
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use serde::Serialize;
use tinyobserve_alerting::{Connector, Error, Notification, Notifier, State};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct WebhookNotifier {
    env: fn(&str) -> Option<String>,
    timeout: Duration,
    tls: TlsConnector,
}

impl WebhookNotifier {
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
        let Connector::Webhook(connector) = connector else {
            return Err("not a webhook connector".into());
        };
        let url: Uri = connector.url.parse()?;
        let authority = url.authority().ok_or("url has no host")?;
        let body = serde_json::to_vec(&Body::from(n))?;
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(url.path_and_query().map_or("/", PathAndQuery::as_str))
            .header(HOST, authority.as_str())
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from(body)))?;
        if let Some(token) = connector.token_env.as_deref().and_then(self.env) {
            let mut value = HeaderValue::from_bytes(format!("Bearer {token}").as_bytes())
                .map_err(|_| "token is not a valid header value")?;
            value.set_sensitive(true);
            request.headers_mut().insert(AUTHORIZATION, value);
        }

        let stream = TcpStream::connect((authority.host(), port(&url))).await?;
        if url.scheme_str() == Some("https") {
            let name = ServerName::try_from(authority.host().to_owned())?;
            let stream = self.tls.connect(name, stream).await?;
            post(stream, request).await
        } else {
            post(stream, request).await
        }
    }
}

/// The documented body. Field order is part of the contract.
#[derive(Serialize)]
struct Body<'a> {
    monitor: &'a str,
    labels: BTreeMap<String, Option<String>>,
    previous_state: State,
    state: State,
    changed_unix_nano: String,
}

impl<'a> From<&'a Notification> for Body<'a> {
    fn from(n: &'a Notification) -> Self {
        Self {
            monitor: &n.monitor,
            labels: n.group_labels(),
            previous_state: n.from,
            state: n.to,
            changed_unix_nano: n.created_unix_nano.to_string(),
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

fn port(url: &Uri) -> u16 {
    url.port_u16()
        .unwrap_or(if url.scheme_str() == Some("https") {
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

impl Notifier for WebhookNotifier {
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
    use tinyobserve_alerting::WebhookConnector;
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
        match name {
            "HOOK_TOKEN" => Some("secret".into()),
            "BAD_TOKEN" => Some("sec\nret".into()),
            _ => None,
        }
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
        String::from_utf8_lossy(&seen).into_owned()
    }

    fn connector(url: &str, token_env: Option<&str>) -> Connector {
        Connector::Webhook(WebhookConnector {
            name: "a".into(),
            url: url.into(),
            token_env: token_env.map(Into::into),
        })
    }

    fn notification(from: State, to: State, group: &str) -> Notification {
        Notification {
            id: 1,
            connector: "a".into(),
            monitor: "hot".into(),
            labels: String::new(),
            group: group.into(),
            from,
            to,
            created_unix_nano: 1_760_000_000_000_000_000,
            next_unix_nano: 0,
        }
    }

    const HOST_A: &str = r#"{"host":{"s":"a"}}"#;

    fn notifier() -> WebhookNotifier {
        WebhookNotifier::new(env).with_timeout(Duration::from_millis(300))
    }

    fn send(c: &Connector, n: &Notification) -> Result<(), Error> {
        block_on(notifier().send(c, n))
    }

    /// Delivers `n` to a local server and returns the raw request.
    fn delivered(path: &str, token: Option<&str>, n: &Notification) -> String {
        let (addr, thread) = serve(Some(200));
        send(&connector(&format!("http://{addr}{path}"), token), n).unwrap();
        thread.join().unwrap()
    }

    fn body(request: &str) -> &str {
        request.split_once("\r\n\r\n").unwrap().1
    }

    #[test]
    fn a_recovery_posts_the_documented_body() {
        let n = notification(State::Firing, State::Ok, HOST_A);
        let request = delivered("", None, &n);
        assert_eq!(
            body(&request),
            r#"{"monitor":"hot","labels":{"host":"a"},"previous_state":"firing","state":"ok","changed_unix_nano":"1760000000000000000"}"#
        );
    }

    #[test]
    fn a_firing_posts_the_documented_body() {
        let n = notification(State::Ok, State::Firing, HOST_A);
        let request = delivered("", None, &n);
        assert_eq!(
            body(&request),
            r#"{"monitor":"hot","labels":{"host":"a"},"previous_state":"ok","state":"firing","changed_unix_nano":"1760000000000000000"}"#
        );
    }

    #[test]
    fn no_data_is_spelled_with_an_underscore() {
        let n = notification(State::Firing, State::NoData, HOST_A);
        assert!(
            body(&delivered("", None, &n))
                .contains(r#""previous_state":"firing","state":"no_data""#)
        );
    }

    #[test]
    fn a_missing_label_is_null_and_an_ungrouped_alert_has_empty_labels() {
        let n = notification(
            State::Ok,
            State::Firing,
            r#"{"host":{"s":"a"},"zone":null}"#,
        );
        assert!(body(&delivered("", None, &n)).contains(r#""labels":{"host":"a","zone":null}"#));
        let n = notification(State::Ok, State::Firing, "{}");
        assert!(body(&delivered("", None, &n)).contains(r#""labels":{},"#));
    }

    #[test]
    fn the_path_and_query_are_kept_and_the_content_type_is_json() {
        let n = notification(State::Ok, State::Firing, HOST_A);
        let request = delivered("/hook?x=1", None, &n).to_lowercase();
        assert!(request.starts_with("post /hook?x=1 http/1.1"));
        assert!(request.contains("content-type: application/json"));
        let request = delivered("", None, &n).to_lowercase();
        assert!(request.starts_with("post / http/1.1"));
    }

    #[test]
    fn no_authorization_without_a_token_and_a_bearer_with_one() {
        let n = notification(State::Ok, State::Firing, HOST_A);
        assert!(
            !delivered("", None, &n)
                .to_lowercase()
                .contains("authorization")
        );
        let request = delivered("", Some("HOOK_TOKEN"), &n).to_lowercase();
        assert!(request.contains("authorization: bearer secret"));
    }

    #[test]
    fn a_server_error_fails_without_leaking_the_token_or_the_url() {
        let (addr, thread) = serve(Some(500));
        let url = format!("http://{addr}/private-path");
        let c = connector(&url, Some("HOOK_TOKEN"));
        let n = notification(State::Ok, State::Firing, HOST_A);
        let error = send(&c, &n).unwrap_err();
        thread.join().unwrap();
        let (display, debug) = (error.to_string(), format!("{error:?}"));
        assert!(display.contains("500"));
        for text in [display, debug, format!("{c:?}")] {
            assert!(!text.contains("secret"), "{text}");
        }
        assert!(!error.to_string().contains("private-path"));
    }

    #[test]
    fn a_token_that_is_not_a_header_value_fails_without_leaking_it() {
        let c = connector("http://127.0.0.1:1/", Some("BAD_TOKEN"));
        let n = notification(State::Ok, State::Firing, HOST_A);
        let error = send(&c, &n).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("token is not a valid header value")
        );
        for text in [error.to_string(), format!("{error:?}")] {
            assert!(!text.contains("sec"), "{text}");
        }
    }

    #[test]
    fn a_server_that_never_answers_times_out() {
        let (addr, thread) = serve(None);
        let c = connector(&format!("http://{addr}"), None);
        let n = notification(State::Ok, State::Firing, HOST_A);
        let error = send(&c, &n).unwrap_err();
        thread.join().unwrap();
        assert!(error.to_string().contains("timed out"));
    }

    fn trusting(cert: &CertifiedKey<KeyPair>) -> WebhookNotifier {
        let mut roots = RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        WebhookNotifier::new(env)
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
        let c = connector(&format!("https://{addr}/hook"), Some("HOOK_TOKEN"));
        let n = notification(State::Ok, State::Firing, HOST_A);
        block_on(trusting(&cert).send(&c, &n)).unwrap();
        let request = thread.join().unwrap();
        assert!(request.to_lowercase().starts_with("post /hook http/1.1"));
        assert!(
            request
                .to_lowercase()
                .contains("authorization: bearer secret")
        );
        assert!(body(&request).starts_with(r#"{"monitor":"hot""#));
    }

    #[test]
    fn an_untrusted_certificate_fails_and_sends_nothing() {
        let cert = self_signed("127.0.0.1");
        let (addr, thread) = serve_tls(Some(200), &cert);
        let c = connector(&format!("https://{addr}"), Some("HOOK_TOKEN"));
        let n = notification(State::Ok, State::Firing, HOST_A);
        let notifier = WebhookNotifier::new(env).with_timeout(Duration::from_secs(5));
        let error = block_on(notifier.send(&c, &n)).unwrap_err();
        assert!(error.to_string().contains("UnknownIssuer"), "{error}");
        assert!(thread.join().unwrap().is_empty());
    }

    #[test]
    fn https_defaults_to_port_443() {
        assert_eq!(port(&"https://hook.lan".parse().unwrap()), 443);
        assert_eq!(port(&"http://hook.lan".parse().unwrap()), 80);
        assert_eq!(port(&"https://h:8443".parse().unwrap()), 8443);
    }
}
