//! The HTTP side of the online license flow (P4-21). One narrow trait, `Transport`, so the request and
//! approval logic (`online.rs`) is tested with a fake and never needs a network. The real one,
//! `ReqwestTransport`, is HTTPS only, has connect and total timeouts, follows no redirects, and stops reading a
//! reply at `MAX_RESPONSE_BYTES`. P4-30 added the tests of those limits (a silent HTTPS server must end in
//! `Timeout`, an oversized reply or request is refused, plain http and odd URLs are refused) and the outgoing
//! size limit.

use std::time::Duration;

use super::website::is_https;

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// A reply is a small JSON object plus at most one key (about 4 KB).
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024;
/// What the app sends is a machine code, a restaurant name and a contact (a few hundred bytes); anything near
/// this limit is a bug, not a request.
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpReply {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Could not reach the server (no internet, DNS, refused, TLS failure).
    Offline(String),
    Timeout,
    /// The reply was bigger than `MAX_RESPONSE_BYTES`.
    TooBig,
    /// Anything else, including a non-HTTPS URL.
    Other(String),
}

impl TransportError {
    pub fn code(&self) -> &'static str {
        match self {
            TransportError::Offline(_) => "offline",
            TransportError::Timeout => "timeout",
            TransportError::TooBig => "too_big",
            TransportError::Other(_) => "network",
        }
    }
}

#[allow(async_fn_in_trait)]
pub trait Transport {
    /// `POST` `body` (JSON text) to `url` and return the status and the (size-limited) reply body.
    async fn post_json(&self, url: &str, body: String) -> Result<HttpReply, TransportError>;
}

/// Add `chunk` to `buf` unless that passes the limit.
pub(crate) fn accumulate(buf: &mut Vec<u8>, chunk: &[u8]) -> Result<(), TransportError> {
    if buf.len() + chunk.len() > MAX_RESPONSE_BYTES {
        return Err(TransportError::TooBig);
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

/// `true` when the server announced a body bigger than we accept (checked before reading any of it).
pub(crate) fn declared_too_big(content_length: Option<u64>) -> bool {
    content_length.map_or(false, |n| n > MAX_RESPONSE_BYTES as u64)
}

pub struct ReqwestTransport {
    client: reqwest::Client,
}

impl ReqwestTransport {
    pub fn new() -> Result<Self, TransportError> {
        Self::with_timeouts(CONNECT_TIMEOUT, REQUEST_TIMEOUT)
    }

    /// The same client with other time limits (the tests use short ones). `total` covers the whole exchange:
    /// connecting, the TLS handshake, sending, and reading the reply.
    pub(crate) fn with_timeouts(connect: Duration, total: Duration) -> Result<Self, TransportError> {
        let client = reqwest::Client::builder()
            .https_only(true)
            .connect_timeout(connect)
            .timeout(total)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("NATRA/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| TransportError::Other(e.to_string()))?;
        Ok(Self { client })
    }
}

fn map_error(e: reqwest::Error) -> TransportError {
    if e.is_timeout() {
        TransportError::Timeout
    } else if e.is_connect() {
        TransportError::Offline(e.to_string())
    } else {
        TransportError::Other(e.to_string())
    }
}

impl Transport for ReqwestTransport {
    async fn post_json(&self, url: &str, body: String) -> Result<HttpReply, TransportError> {
        if !is_https(url) {
            return Err(TransportError::Other("https only".into()));
        }
        if body.len() > MAX_REQUEST_BYTES {
            return Err(TransportError::Other("request too big".into()));
        }
        let mut response = self
            .client
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::ACCEPT, "application/json")
            .body(body)
            .send()
            .await
            .map_err(map_error)?;
        if declared_too_big(response.content_length()) {
            return Err(TransportError::TooBig);
        }
        let status = response.status().as_u16();
        let mut buf = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(map_error)? {
            accumulate(&mut buf, &chunk)?;
        }
        Ok(HttpReply { status, body: buf })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulate_stops_at_the_limit() {
        let mut buf = Vec::new();
        assert!(accumulate(&mut buf, &vec![0u8; MAX_RESPONSE_BYTES - 1]).is_ok());
        assert!(accumulate(&mut buf, &[1]).is_ok());
        assert_eq!(buf.len(), MAX_RESPONSE_BYTES);
        assert_eq!(accumulate(&mut buf, &[1]), Err(TransportError::TooBig));
        assert_eq!(buf.len(), MAX_RESPONSE_BYTES, "a refused chunk is not added");
    }

    #[test]
    fn error_codes_are_stable() {
        assert_eq!(TransportError::Offline("x".into()).code(), "offline");
        assert_eq!(TransportError::Timeout.code(), "timeout");
        assert_eq!(TransportError::TooBig.code(), "too_big");
        assert_eq!(TransportError::Other("x".into()).code(), "network");
    }

    #[tokio::test]
    async fn plain_http_is_refused_before_anything_is_sent() {
        let transport = ReqwestTransport::new().expect("client builds");
        let err = transport.post_json("http://127.0.0.1:9/never", "{}".into()).await.unwrap_err();
        assert_eq!(err, TransportError::Other("https only".into()));
    }

    #[test]
    fn the_time_limits_are_short_and_ordered() {
        assert!(CONNECT_TIMEOUT <= REQUEST_TIMEOUT);
        assert!(CONNECT_TIMEOUT >= Duration::from_secs(1));
        assert!(REQUEST_TIMEOUT <= Duration::from_secs(30), "a stuck screen must give up in well under a minute");
    }

    #[test]
    fn a_reply_that_announces_too_much_is_refused_before_reading() {
        assert!(!declared_too_big(None));
        assert!(!declared_too_big(Some(0)));
        assert!(!declared_too_big(Some(MAX_RESPONSE_BYTES as u64)));
        assert!(declared_too_big(Some(MAX_RESPONSE_BYTES as u64 + 1)));
        assert!(declared_too_big(Some(u64::MAX)));
    }

    #[test]
    fn many_small_chunks_still_stop_at_the_limit() {
        // A server that does not announce a length and just keeps sending.
        let mut buf = Vec::new();
        let chunk = [7u8; 4096];
        let mut result = Ok(());
        for _ in 0..100 {
            result = accumulate(&mut buf, &chunk);
            if result.is_err() {
                break;
            }
        }
        assert_eq!(result, Err(TransportError::TooBig));
        assert!(buf.len() <= MAX_RESPONSE_BYTES);
    }

    #[tokio::test]
    async fn a_request_that_is_too_big_is_refused_before_anything_is_sent() {
        let transport = ReqwestTransport::new().expect("client builds");
        let body = "x".repeat(MAX_REQUEST_BYTES + 1);
        let err = transport.post_json("https://127.0.0.1:9/never", body).await.unwrap_err();
        assert_eq!(err, TransportError::Other("request too big".into()));
    }

    #[tokio::test]
    async fn odd_urls_are_refused_before_anything_is_sent() {
        let transport = ReqwestTransport::new().expect("client builds");
        for url in ["HTTP://127.0.0.1:9/x", "ftp://x", "https://", "", "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}"] {
            let err = transport.post_json(url, "{}".into()).await.unwrap_err();
            assert_eq!(err, TransportError::Other("https only".into()), "{url:?}");
        }
    }

    /// A server that accepts the connection and then says nothing (a stuck TLS handshake). The call must end
    /// in `Timeout` by itself instead of hanging the activation screen.
    #[tokio::test]
    async fn a_silent_server_ends_in_a_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("local port");
        let port = listener.local_addr().unwrap().port();
        let holder = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                if let Ok((socket, _)) = listener.accept().await {
                    held.push(socket); // keep it open, never answer
                }
            }
        });
        let transport = ReqwestTransport::with_timeouts(Duration::from_millis(500), Duration::from_millis(700)).expect("client builds");
        let started = std::time::Instant::now();
        let err = transport.post_json(&format!("https://127.0.0.1:{port}/api/license/status"), "{}".into()).await.unwrap_err();
        holder.abort();
        assert_eq!(err, TransportError::Timeout, "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
