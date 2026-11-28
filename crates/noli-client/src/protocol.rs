//! Boundary D on the wire: the descriptor request, the WebSocket handshake
//! and message framing. Everything that encodes or decodes `noli-wire`
//! lives here.

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Empty, Limited};
use hyper_util::rt::TokioIo;
use noli_wire::features::{feature_names, negotiated, select_version};
use noli_wire::{
    ClientInfo, ClientMessage, Credential, DESCRIPTOR_PATH, Feature, Limits, RefusedCode,
    ServerDescriptor, ServerMessage, SessionGrant, UpdateRequired, VersionRange, WS_PATH,
};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, Message, protocol::WebSocketConfig};

use crate::transport::{ByteStream, ConnectError, ConnectRetry};

pub(crate) type Socket = WebSocketStream<Box<dyn ByteStream>>;

/// Largest descriptor the client reads.
const MAX_DESCRIPTOR_BYTES: usize = 64 << 10;

/// `GET /.well-known/noli/server` over one stream.
pub(crate) async fn fetch_descriptor(
    stream: Box<dyn ByteStream>,
) -> Result<ServerDescriptor, ConnectError> {
    let bad = |reason: String| ConnectError::transient("handshake_failed", reason);
    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| bad(format!("The server didn't speak HTTP: {e}")))?;
    let driver = tokio::spawn(conn);
    let request = http::Request::get(DESCRIPTOR_PATH)
        .header(http::header::HOST, "noli")
        .body(Empty::<Bytes>::new())
        .map_err(|e| bad(e.to_string()))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| bad(format!("The descriptor request failed: {e}")))?;
    let status = response.status();
    let body = Limited::new(response.into_body(), MAX_DESCRIPTOR_BYTES)
        .collect()
        .await
        .map_err(|e| bad(format!("The descriptor couldn't be read: {e}")))?
        .to_bytes();
    driver.abort();
    if !status.is_success() {
        return Err(bad(format!(
            "The server answered {status} for its descriptor."
        )));
    }
    let descriptor: ServerDescriptor = serde_json::from_slice(&body).map_err(|e| {
        ConnectError::fatal(
            "not_a_noli_server",
            format!("What answered isn't a Noli server: {e}"),
        )
    })?;
    Ok(descriptor)
}

/// Checks that this build and the server share a wire and a UI API version;
/// returns the wire version to speak. With none in common the attempt fails
/// for good (retrying can't help) with `server_update_required` or
/// `client_update_required`, never a generic reconnect.
pub(crate) fn compatible(descriptor: &ServerDescriptor) -> Result<u32, ConnectError> {
    let update = |what: &str, required: UpdateRequired, theirs: &[u32], ours: VersionRange| {
        let side = match required {
            UpdateRequired::Server => "Update Noli on that machine",
            UpdateRequired::Client => "Update this app",
        };
        ConnectError::fatal(
            required.code(),
            format!(
                "The server speaks {what} {theirs:?}; this app speaks {}–{}. {side}.",
                ours.min, ours.max
            ),
        )
    };
    let wire = select_version(&descriptor.wire_versions, VersionRange::WIRE)
        .map_err(|required| update("protocol", required, &descriptor.wire_versions, VersionRange::WIRE))?;
    let ui = descriptor.spoken_ui_api_versions();
    select_version(ui, VersionRange::UI_API)
        .map_err(|required| update("UI API", required, ui, VersionRange::UI_API))?;
    Ok(wire)
}

/// What `welcome` granted.
#[derive(Debug, Clone)]
pub(crate) struct Welcome {
    pub server: ServerDescriptor,
    pub session: SessionGrant,
    pub limits: Limits,
    /// The features both sides support and this build knows.
    pub features: Vec<&'static Feature>,
}

/// Upgrades `stream` to the RPC WebSocket and runs `hello`.
pub(crate) async fn handshake(
    stream: Box<dyn ByteStream>,
    wire_version: u32,
    client: ClientInfo,
    credential: Option<Credential>,
) -> Result<(Socket, Welcome), ConnectError> {
    let bad = |reason: String| ConnectError::transient("handshake_failed", reason);
    let mut config = WebSocketConfig::default();
    let max = usize::try_from(Limits::DEFAULT.max_message_bytes).unwrap_or(usize::MAX);
    config.max_message_size = Some(max);
    config.max_frame_size = Some(max);
    let (mut socket, _) = tokio_tungstenite::client_async_with_config(
        format!("ws://noli{WS_PATH}"),
        stream,
        Some(config),
    )
    .await
    .map_err(|e| bad(format!("The WebSocket upgrade failed: {e}")))?;
    // Every feature this build implements; the server enables the ones it
    // also supports.
    let offered = feature_names();
    let hello = ClientMessage::Hello {
        wire_version,
        client,
        credential,
        features: offered.clone(),
    };
    send(&mut socket, &hello)
        .await
        .map_err(|e| bad(format!("Couldn't send hello: {e}")))?;
    let first = loop {
        match socket.next().await {
            Some(Ok(Message::Text(text))) => break text,
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
            Some(Ok(_)) | None => return Err(bad("The server closed before welcome.".into())),
            Some(Err(e)) => return Err(bad(format!("The handshake failed: {e}"))),
        }
    };
    match decode(&first) {
        Ok(ServerMessage::Welcome {
            server,
            session,
            limits,
            features,
            ..
        }) => Ok((
            socket,
            Welcome {
                server,
                session,
                limits,
                features: negotiated(&offered, &features),
            },
        )),
        Ok(ServerMessage::Refused { code, message }) => Err(refused(code, message)),
        Ok(_) => Err(ConnectError::fatal(
            "protocol_error",
            "The server sent something other than welcome first.",
        )),
        Err(e) => Err(ConnectError::fatal(
            "protocol_error",
            format!("The server's first message is not valid: {e}"),
        )),
    }
}

fn refused(code: RefusedCode, message: String) -> ConnectError {
    let (code, retry) = match code {
        RefusedCode::WireVersion => ("wire_version", ConnectRetry::Reconnect),
        RefusedCode::Unauthenticated => ("unauthenticated", ConnectRetry::Reconnect),
        RefusedCode::CredentialEnded => ("credential_ended", ConnectRetry::Reconnect),
        RefusedCode::Unavailable => ("server_unavailable", ConnectRetry::Backoff),
        RefusedCode::ProtocolError => ("protocol_error", ConnectRetry::Reconnect),
    };
    let reason = if message.is_empty() {
        format!("The server refused the connection ({code}).")
    } else {
        message
    };
    ConnectError::with(code, reason, retry)
}

pub(crate) async fn send(
    socket: &mut Socket,
    message: &ClientMessage,
) -> Result<(), tungstenite::Error> {
    let text = noli_wire::encode(message).map_err(|e| {
        tungstenite::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, e))
    })?;
    socket.send(Message::text(text)).await
}

pub(crate) fn decode(text: &str) -> Result<ServerMessage, serde_json::Error> {
    noli_wire::decode(text)
}
