use std::{
    marker::{PhantomData, Unpin},
    task::{self, Poll},
};

use http::{HeaderMap, HeaderValue, Uri};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tower::{BoxError, Service};

use super::Tunneling;
use crate::ext::UriExt;

/// Tunnel Proxy via HTTP CONNECT
///
/// This is a connector that can be used by the `Client`. It wraps
/// another connector, and after getting an underlying connection, it creates
/// an HTTP CONNECT tunnel over it.
#[derive(Debug)]
pub struct TunnelConnector<C> {
    headers: Headers,
    inner: C,
    proxy_dst: Uri,
}

#[derive(Clone, Debug)]
enum Headers {
    Empty,
    Auth(HeaderValue),
    Extra(HeaderMap),
}

#[derive(Debug)]
pub enum TunnelError {
    ConnectFailed(BoxError),
    Io(std::io::Error),
    Parse(httparse::Error),
    MissingHost,
    ProxyAuthRequired,
    TunnelUnexpectedEof,
    ResponseHeadersTooLarge,
    TunnelUnsuccessful,
}

impl<C> TunnelConnector<C> {
    /// Create a new tunnel connector.
    ///
    /// This wraps an underlying connector, and stores the address of a
    /// tunneling proxy server.
    ///
    /// A `TunnelConnector` can then be called with any destination. The `proxy_dst` passed to
    /// `call` will not be used to create the underlying connection, but will
    /// be used in an HTTP CONNECT request sent to the proxy destination.
    pub fn new(proxy_dst: Uri, connector: C) -> Self {
        Self {
            headers: Headers::Empty,
            inner: connector,
            proxy_dst,
        }
    }

    /// Add `proxy-authorization` header value to the CONNECT request.
    pub fn with_auth(mut self, mut auth: HeaderValue) -> Self {
        // just in case the user forgot
        auth.set_sensitive(true);
        match self.headers {
            Headers::Empty => {
                self.headers = Headers::Auth(auth);
            }
            Headers::Auth(ref mut existing) => {
                *existing = auth;
            }
            Headers::Extra(ref mut extra) => {
                extra.insert(http::header::PROXY_AUTHORIZATION, auth);
            }
        }

        self
    }

    /// Add extra headers to be sent with the CONNECT request.
    ///
    /// If existing headers have been set, these will be merged.
    pub fn with_headers(mut self, mut headers: HeaderMap) -> Self {
        match self.headers {
            Headers::Empty => {
                self.headers = Headers::Extra(headers);
            }
            Headers::Auth(auth) => {
                headers
                    .entry(http::header::PROXY_AUTHORIZATION)
                    .or_insert(auth);
                self.headers = Headers::Extra(headers);
            }
            Headers::Extra(ref mut extra) => {
                extra.extend(headers);
            }
        }

        self
    }
}

impl<C> Service<Uri> for TunnelConnector<C>
where
    C: Service<Uri>,
    C::Future: Send + 'static,
    C::Response: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    C::Error: Into<BoxError>,
{
    type Response = C::Response;
    type Error = TunnelError;
    type Future = Tunneling<C::Future, C::Response, Self::Error>;

    #[inline]
    fn poll_ready(&mut self, cx: &mut task::Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner
            .poll_ready(cx)
            .map_err(Into::into)
            .map_err(TunnelError::ConnectFailed)
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let connecting = self.inner.call(self.proxy_dst.clone());
        let headers = self.headers.clone();

        Tunneling {
            fut: Box::pin(async move {
                let conn = connecting
                    .await
                    .map_err(Into::into)
                    .map_err(TunnelError::ConnectFailed)?;
                tunnel(
                    conn,
                    dst.host().ok_or(TunnelError::MissingHost)?,
                    dst.port_or_default(),
                    &headers,
                )
                .await
            }),
            _marker: PhantomData,
        }
    }
}

async fn tunnel<T>(mut conn: T, host: &str, port: u16, headers: &Headers) -> Result<T, TunnelError>
where
    T: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf = format!(
        "\
         CONNECT {host}:{port} HTTP/1.1\r\n\
         Host: {host}:{port}\r\n\
         "
    )
    .into_bytes();

    match headers {
        Headers::Auth(auth) => {
            buf.extend_from_slice(b"Proxy-Authorization: ");
            buf.extend_from_slice(auth.as_bytes());
            buf.extend_from_slice(b"\r\n");
        }
        Headers::Extra(extra) => {
            for (name, value) in extra {
                buf.extend_from_slice(name.as_str().as_bytes());
                buf.extend_from_slice(b": ");
                buf.extend_from_slice(value.as_bytes());
                buf.extend_from_slice(b"\r\n");
            }
        }
        Headers::Empty => (),
    }

    // headers end
    buf.extend_from_slice(b"\r\n");

    conn.write_all(&buf).await.map_err(TunnelError::Io)?;
    conn.flush().await.map_err(TunnelError::Io)?;

    // A fixed byte budget bounds even a single unterminated status/header line.
    // Never reserve/grow based on proxy-controlled data.
    const MAX_CONNECT_HEADER_BYTES: usize = 16 * 1024;
    let mut buf = [0u8; MAX_CONNECT_HEADER_BYTES];
    let mut filled = 0;

    loop {
        if filled == buf.len() {
            return Err(TunnelError::ResponseHeadersTooLarge);
        }
        let read = conn.read(&mut buf[filled..]).await.map_err(TunnelError::Io)?;
        if read == 0 {
            return Err(TunnelError::TunnelUnexpectedEof);
        }
        filled += read;

        let mut headers = [httparse::EMPTY_HEADER; 64];
        let mut res = httparse::Response::new(&mut headers);
        match res.parse(&buf[..filled]).map_err(TunnelError::Parse)? {
            httparse::Status::Partial => continue,
            httparse::Status::Complete(_) => match res.code {
                Some(200) => return Ok(conn),
                Some(407) => return Err(TunnelError::ProxyAuthRequired),
                Some(_) | None => return Err(TunnelError::TunnelUnsuccessful),
            },
        }
    }
}

impl std::fmt::Display for TunnelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tunnel error: ")?;

        f.write_str(match self {
            TunnelError::MissingHost => "missing destination host",
            TunnelError::ProxyAuthRequired => "proxy authorization required",
            TunnelError::Parse(_) => "invalid proxy response",
            TunnelError::TunnelUnexpectedEof => "unexpected end of file",
            TunnelError::TunnelUnsuccessful => "unsuccessful",
            TunnelError::ResponseHeadersTooLarge => "proxy response headers exceed byte limit",
            TunnelError::ConnectFailed(_) => "failed to create underlying connection",
            TunnelError::Io(_) => "io error establishing tunnel",
        })
    }
}

impl std::error::Error for TunnelError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TunnelError::Io(e) => Some(e),
            TunnelError::Parse(e) => Some(e),
            TunnelError::ConnectFailed(e) => Some(&**e),
            _ => None,
        }
    }
}

#[cfg(all(test, feature = "tokio-rt"))]
mod noli_tests {
    use super::*;
    use std::{pin::Pin, sync::{Arc, atomic::{AtomicUsize, Ordering}}, task::{Context, Poll}};
    use tokio::io::ReadBuf;

    struct InfiniteHeader(Arc<AtomicUsize>);
    impl AsyncRead for InfiniteHeader {
        fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
            let prefix = b"HTTP/1.1 200 OK\r\nUnterminated: ";
            let start = self.0.load(Ordering::SeqCst);
            let length = buf.remaining();
            for at in start..start + length {
                buf.put_slice(&[prefix.get(at).copied().unwrap_or(b'x')]);
            }
            self.0.fetch_add(length, Ordering::SeqCst);
            Poll::Ready(Ok(()))
        }
    }
    impl AsyncWrite for InfiniteHeader {
        fn poll_write(self: Pin<&mut Self>, _: &mut Context<'_>, bytes: &[u8]) -> Poll<std::io::Result<usize>> { Poll::Ready(Ok(bytes.len())) }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> { Poll::Ready(Ok(())) }
        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> { Poll::Ready(Ok(())) }
    }

    #[tokio::test]
    async fn noli_connect_incomplete_headers_stop_at_exact_byte_cap() {
        let read = Arc::new(AtomicUsize::new(0));
        let result = tunnel(InfiniteHeader(read.clone()), "logical.test", 443, &Headers::Empty).await;
        assert!(matches!(result, Err(TunnelError::ResponseHeadersTooLarge)));
        assert_eq!(read.load(Ordering::SeqCst), 16 * 1024);
    }

    #[tokio::test]
    async fn noli_connect_fragmented_valid_407_eof_and_cancellation() {
        for (wire, expected) in [
            (b"HTTP/1.1 200 OK\r\nFragmented: yes\r\n\r\n".as_slice(), 0),
            (b"HTTP/1.1 407 Required\r\n\r\n".as_slice(), 407),
            (b"HTTP/1.1 200 OK\r\nIncomplete: ".as_slice(), 1),
        ] {
            let (client, mut peer) = tokio::io::duplex(1024);
            let sender = tokio::spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") { request.push(peer.read_u8().await.unwrap()); }
                for byte in wire { peer.write_all(&[*byte]).await.unwrap(); tokio::task::yield_now().await; }
            });
            let result = tunnel(client, "logical.test", 443, &Headers::Empty).await;
            match expected {
                0 => assert!(result.is_ok()),
                407 => assert!(matches!(result, Err(TunnelError::ProxyAuthRequired))),
                _ => assert!(matches!(result, Err(TunnelError::TunnelUnexpectedEof))),
            }
            sender.await.unwrap();
        }
        let (client, mut peer) = tokio::io::duplex(1024);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(20),
            tunnel(client, "logical.test", 443, &Headers::Empty)).await.is_err());
        let mut received = Vec::new();
        tokio::time::timeout(std::time::Duration::from_secs(1), peer.read_to_end(&mut received)).await.unwrap().unwrap();
        assert!(received.starts_with(b"CONNECT logical.test:443 HTTP/1.1\r\n"));
    }
}
