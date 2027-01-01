use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes};
use bytes::{Buf, BufMut, Bytes, BytesMut};
use futures::{Sink, SinkExt, Stream, StreamExt};
use rpc_toolkit::BoxWebSocket;
use tokio_util::codec::length_delimited::Builder;
use tokio_util::codec::{Decoder, Encoder, LengthDelimitedCodec};

use super::{MAX_CLOSE_PAYLOAD_BYTES, MAX_CLOSE_REASON_BYTES};
use crate::prelude::*;
use crate::sign::AnyVerifyingKey;
use crate::sign::commitment::request::RequestCommitment;
use crate::sign::session::{
    PeerIdentity, PreparedClient, Rejection, ServerIdentity, SessionCipher, Target,
};

/// Logical RPC response limit before framing and encryption overhead.
pub const DEFAULT_RPC_RESPONSE_LIMIT: usize = 64 * 1024 * 1024;

const RECORD_HEADER: usize = 2;
const MESSAGE_HEADER: usize = 4;
const MESSAGE_KIND: usize = 1;
const TAG_SIZE: usize = crate::sign::session::TAG_BYTES;
const MAX_RECORD: usize = u16::MAX as usize;
const MAX_PLAINTEXT: usize = MAX_RECORD - TAG_SIZE;
const MAX_HANDSHAKE_RECORD: usize = crate::sign::session::MAX_HANDSHAKE_BYTES;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
#[derive(num_enum::IntoPrimitive, num_enum::TryFromPrimitive)]
#[repr(u8)]
enum MessageKind {
    Text = 0,
    Binary = 1,
    Close = 2,
}

pub(crate) fn browser_profile() -> serde_json::Value {
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    let logical = NonZeroUsize::new(DEFAULT_RPC_RESPONSE_LIMIT).unwrap();
    let mut close_codes: Vec<[u16; 2]> = Vec::new();
    for code in 0..=u16::MAX {
        if !CloseCode::from(code).is_allowed() {
            continue;
        }
        match close_codes.last_mut() {
            Some([_, end]) if end.checked_add(1) == Some(code) => *end = code,
            _ => close_codes.push([code, code]),
        }
    }
    serde_json::json!({
        "recordHeaderBytes": RECORD_HEADER,
        "messageHeaderBytes": MESSAGE_HEADER,
        "messageKindBytes": MESSAGE_KIND,
        "maxRecordBytes": MAX_RECORD,
        "maxPlaintextBytes": MAX_PLAINTEXT,
        "maxHandshakeRecordBytes": MAX_HANDSHAKE_RECORD,
        "maxHandshakeDepth": crate::sign::session::MAX_HANDSHAKE_DEPTH,
        "rpcStreamVersion": rpc_toolkit::RPCSTREAM_VERSION,
        "rpcStreamCancelledCode": rpc_toolkit::RPCSTREAM_CANCELLED_ERROR.code,
        "handshakeTimeoutMs": HANDSHAKE_TIMEOUT.as_millis(),
        "writeTimeoutMs": rpc_toolkit::WebSocketOptions::default().send_timeout.as_millis(),
        "maxIncomingBytes": logical.get(),
        "maxWireBytes": wire_message_size(logical).get(),
        "maxWireChunkBytes": wire_chunk_size(logical).get(),
        "closeStatusBytes": std::mem::size_of::<u16>(),
        "normalCloseCode": u16::from(CloseCode::Normal),
        "noStatusCloseCode": u16::from(CloseCode::Status),
        "abnormalCloseCode": u16::from(CloseCode::Abnormal),
        "maxClosePayloadBytes": MAX_CLOSE_PAYLOAD_BYTES,
        "maxCloseReasonBytes": MAX_CLOSE_REASON_BYTES,
        "closeCodes": close_codes,
        "kinds": {
            "text": u8::from(MessageKind::Text),
            "binary": u8::from(MessageKind::Binary),
            "close": u8::from(MessageKind::Close),
        },
    })
}

fn validate_close(frame: &CloseFrame) -> Result<(), Error> {
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    if frame.reason.len() > MAX_CLOSE_REASON_BYTES || !CloseCode::from(frame.code).is_allowed() {
        return Err(invalid_message());
    }
    Ok(())
}

fn decode_close(mut payload: Bytes) -> Result<Option<CloseFrame>, Error> {
    if payload.is_empty() {
        return Ok(None);
    }
    if payload.len() < std::mem::size_of::<u16>() {
        return Err(invalid_message());
    }
    let frame = CloseFrame {
        code: payload.get_u16(),
        reason: Utf8Bytes::try_from(payload).map_err(|_| invalid_message())?,
    };
    validate_close(&frame)?;
    Ok(Some(frame))
}

fn framing(header: usize, maximum: usize) -> Builder {
    let mut builder = LengthDelimitedCodec::builder();
    builder
        .big_endian()
        .length_field_length(header)
        .max_frame_length(maximum);
    builder
}

fn retaining_decoder(header: usize, maximum: usize) -> LengthDelimitedCodec {
    framing(header, maximum)
        .length_adjustment(header as isize)
        .num_skip(0)
        .new_codec()
}

fn malformed_handshake() -> Error {
    Rejection::Malformed {}.error(ErrorKind::InvalidRequest)
}

fn log_rejection(rejection: &Rejection) {
    match rejection {
        Rejection::Malformed {} | Rejection::UnsupportedProtocol {} => {
            tracing::debug!(?rejection, "refused encrypted session hello")
        }
        _ => tracing::info!(?rejection, "refused encrypted session hello"),
    }
}

fn invalid_message() -> Error {
    Error::new(
        eyre!("{}", t!("util.net.secure.invalid-message")),
        ErrorKind::InvalidRequest,
    )
}

/// Inbound wire budget covering the handshake and one framed logical data message.
pub fn wire_message_size(logical: NonZeroUsize) -> NonZeroUsize {
    let plain = logical.get().saturating_add(MESSAGE_HEADER + MESSAGE_KIND);
    let records = plain.div_ceil(MAX_PLAINTEXT);
    NonZeroUsize::new(
        plain
            .saturating_add(records.saturating_mul(RECORD_HEADER + TAG_SIZE))
            .max(MAX_HANDSHAKE_RECORD + RECORD_HEADER),
    )
    .unwrap()
}

/// Raw chunk allowance for a bounded logical payload, including handshake and record framing.
pub fn wire_chunk_size(logical: NonZeroUsize) -> NonZeroUsize {
    wire_message_size(logical).min(NonZeroUsize::new(MAX_RECORD + RECORD_HEADER).unwrap())
}

struct SessionCodec {
    state: SessionCipher,
    incoming: NonZeroUsize,
    record_reader: LengthDelimitedCodec,
    records: BytesMut,
    message_reader: LengthDelimitedCodec,
    messages: BytesMut,
}

/// A message sealed one record at a time, as the transport accepts them.
struct Outgoing {
    header: [u8; MESSAGE_HEADER + MESSAGE_KIND],
    /// The payload, in order; shared segments stay shared until sealed.
    data: Vec<Bytes>,
    len: usize,
    sealed: usize,
    closing: bool,
}

impl Outgoing {
    fn len(&self) -> usize {
        self.header.len() + self.len
    }

    fn is_finished(&self) -> bool {
        self.sealed == self.len()
    }

    /// The slices covering this byte range of header and payload.
    fn slices(&self, start: usize, end: usize) -> Vec<&[u8]> {
        let mut slices = Vec::new();
        let mut offset = 0;
        for part in std::iter::once(&self.header[..]).chain(self.data.iter().map(|data| &data[..]))
        {
            let (from, to) = (start.max(offset), end.min(offset + part.len()));
            if from < to {
                slices.push(&part[from - offset..to - offset]);
            }
            offset += part.len();
            if offset >= end {
                break;
            }
        }
        slices
    }
}

enum Sealed {
    Records(Outgoing),
    Control(Message),
}

impl SessionCodec {
    fn new(state: SessionCipher, incoming: NonZeroUsize, records: BytesMut) -> Self {
        Self {
            state,
            incoming,
            record_reader: retaining_decoder(RECORD_HEADER, MAX_RECORD),
            records,
            message_reader: retaining_decoder(
                MESSAGE_HEADER,
                incoming
                    .get()
                    .max(MAX_CLOSE_PAYLOAD_BYTES)
                    .saturating_add(MESSAGE_KIND),
            ),
            messages: BytesMut::new(),
        }
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.records.extend_from_slice(bytes);
    }

    fn has_partial_message(&self) -> bool {
        !self.records.is_empty() || !self.messages.is_empty()
    }

    fn next_message(&mut self) -> Result<Option<Message>, Error> {
        loop {
            if let Some(mut message) = self
                .message_reader
                .decode(&mut self.messages)
                .map_err(|_| invalid_message())?
            {
                message.advance(MESSAGE_HEADER);
                if message.is_empty() {
                    return Err(invalid_message());
                }
                let kind =
                    MessageKind::try_from(message.get_u8()).map_err(|_| invalid_message())?;
                if !matches!(kind, MessageKind::Close) && message.len() > self.incoming.get() {
                    return Err(invalid_message());
                }
                return Ok(Some(match kind {
                    MessageKind::Text => Message::Text(
                        Utf8Bytes::try_from(message.freeze()).map_err(|_| invalid_message())?,
                    ),
                    MessageKind::Binary => Message::Binary(message.freeze()),
                    MessageKind::Close => Message::Close(decode_close(message.freeze())?),
                }));
            }
            let Some(mut record) = self
                .record_reader
                .decode(&mut self.records)
                .map_err(|_| invalid_message())?
            else {
                if self.records.is_empty() {
                    self.records = BytesMut::new();
                }
                if self.messages.is_empty() {
                    self.messages = BytesMut::new();
                }
                return Ok(None);
            };
            record.advance(RECORD_HEADER);
            let plaintext = self
                .state
                .open_record(&record)
                .with_kind(ErrorKind::InvalidSignature)?;
            self.messages.extend_from_slice(&plaintext);
        }
    }

    fn seal(&mut self, message: Message) -> Result<Sealed, Error> {
        let (kind, data): (MessageKind, Bytes) = match message {
            Message::Text(text) => {
                return Ok(Sealed::Records(
                    self.records(MessageKind::Text, vec![text.into()])?,
                ));
            }
            Message::Binary(data) => {
                return Ok(Sealed::Records(
                    self.records(MessageKind::Binary, vec![data])?,
                ));
            }
            Message::Close(frame) => {
                let mut payload = BytesMut::new();
                if let Some(frame) = frame {
                    validate_close(&frame)?;
                    payload.put_u16(frame.code);
                    payload.extend_from_slice(frame.reason.as_bytes());
                }
                (MessageKind::Close, payload.freeze())
            }
            control => return Ok(Sealed::Control(control)),
        };
        Ok(Sealed::Records(self.records(kind, vec![data])?))
    }

    fn records(&self, kind: MessageKind, data: Vec<Bytes>) -> Result<Outgoing, Error> {
        let len = data.iter().map(Bytes::len).sum::<usize>();
        let closing = matches!(kind, MessageKind::Close);
        let mut header = [0; MESSAGE_HEADER + MESSAGE_KIND];
        header[..MESSAGE_HEADER].copy_from_slice(
            &u32::try_from(MESSAGE_KIND + len)
                .map_err(|_| invalid_message())?
                .to_be_bytes(),
        );
        header[MESSAGE_HEADER] = kind.into();
        Ok(Outgoing {
            header,
            closing,
            data,
            len,
            sealed: 0,
        })
    }

    /// Requires an unfinished message.
    fn seal_record(&mut self, outgoing: &mut Outgoing) -> Result<Message, Error> {
        let start = outgoing.sealed;
        let end = (start + MAX_PLAINTEXT).min(outgoing.len());
        let mut record = BytesMut::with_capacity(RECORD_HEADER + end - start + TAG_SIZE);
        record.put_u16((end - start + TAG_SIZE) as u16);
        self.state
            .seal_into(&outgoing.slices(start, end), &mut record)
            .with_kind(ErrorKind::InvalidSignature)?;
        outgoing.sealed = end;
        Ok(Message::Binary(record.freeze()))
    }
}

struct HandshakeRecords {
    decoder: LengthDelimitedCodec,
    buffered: BytesMut,
}

impl HandshakeRecords {
    fn new() -> Self {
        Self {
            decoder: retaining_decoder(RECORD_HEADER, MAX_HANDSHAKE_RECORD),
            buffered: BytesMut::new(),
        }
    }

    async fn receive(&mut self, socket: &mut BoxWebSocket) -> Result<Vec<u8>, Error> {
        loop {
            if let Some(mut record) = self
                .decoder
                .decode(&mut self.buffered)
                .map_err(|_| malformed_handshake())?
            {
                record.advance(RECORD_HEADER);
                return Ok(record.to_vec());
            }
            match socket.next().await {
                Some(Ok(Message::Binary(bytes))) => self.buffered.extend_from_slice(&bytes),
                Some(Ok(Message::Ping(_))) => socket.flush().await.with_kind(ErrorKind::Network)?,
                Some(Ok(Message::Pong(_))) => (),
                Some(Err(error)) => return Err(Error::new(error, ErrorKind::Network)),
                Some(Ok(Message::Close(_))) | None => {
                    return Err(Error::new(
                        std::io::Error::from(std::io::ErrorKind::UnexpectedEof),
                        ErrorKind::Network,
                    ));
                }
                _ => return Err(malformed_handshake()),
            }
        }
    }
}

async fn send_handshake(socket: &mut BoxWebSocket, payload: &[u8]) -> Result<(), Error> {
    let mut record = BytesMut::new();
    framing(RECORD_HEADER, MAX_HANDSHAKE_RECORD)
        .new_codec()
        .encode(Bytes::copy_from_slice(payload), &mut record)
        .map_err(|_| invalid_message())?;
    socket
        .send(Message::Binary(record.freeze()))
        .await
        .with_kind(ErrorKind::Network)
}

/// An authenticated channel retaining WebSocket text, binary and control semantics.
/// Close results are encrypted; physical controls carry no application close reason.
/// Flush does not wait for readiness to accept another message.
/// Peer authentication does not enroll keys or grant RPC roles.
pub struct EncryptedSocket {
    inner: BoxWebSocket,
    codec: SessionCodec,
    outgoing: Option<Outgoing>,
    pending: VecDeque<Message>,
    closing: Option<Message>,
    fused: bool,
}

impl EncryptedSocket {
    fn new(
        inner: BoxWebSocket,
        state: SessionCipher,
        records: HandshakeRecords,
        incoming: NonZeroUsize,
    ) -> Self {
        Self {
            inner,
            codec: SessionCodec::new(state, incoming, records.buffered),
            outgoing: None,
            pending: VecDeque::new(),
            closing: None,
            fused: false,
        }
    }

    /// Completes the initiator exchange before returning the verified remote identity.
    /// Preparing the identity separately keeps interactive signing outside the handshake deadline.
    /// A server's rejection fails with its [`Rejection`]; a connection that ends without one does not.
    pub async fn initiate(
        mut socket: BoxWebSocket,
        prepared: PreparedClient,
        incoming: NonZeroUsize,
    ) -> Result<(PeerIdentity, Self), Error> {
        tokio::time::timeout(HANDSHAKE_TIMEOUT, async move {
            let mut records = HandshakeRecords::new();
            send_handshake(&mut socket, prepared.message()).await?;
            let response = records.receive(&mut socket).await?;
            if let Some(rejection) = Rejection::from_record(&response) {
                return Err(rejection.error(ErrorKind::InvalidSignature));
            }
            let (peer, state) = prepared.finish(&response).await?;
            Ok((peer, Self::new(socket, state, records, incoming)))
        })
        .await
        .with_kind(ErrorKind::Network)?
    }

    /// Completes the responder exchange, optionally restricting the admitted peer identity.
    /// Every refused hello gets an unsigned reject record, then the connection closes.
    pub async fn accept<F, Fut>(
        mut socket: BoxWebSocket,
        identity: &ServerIdentity,
        contexts: &[InternedString],
        incoming: NonZeroUsize,
        target: &Target,
        accept_nonce: F,
    ) -> Result<(AnyVerifyingKey, InternedString, Self), Error>
    where
        F: FnOnce(RequestCommitment) -> Fut,
        Fut: Future<Output = Result<(), Error>>,
    {
        tokio::time::timeout(HANDSHAKE_TIMEOUT, async move {
            let mut records = HandshakeRecords::new();
            let accepted = match records.receive(&mut socket).await {
                Ok(request) => {
                    crate::sign::session::accept(identity, contexts, &request, target, accept_nonce)
                        .await
                }
                Err(error) => Err(error),
            };
            let (peer, context, response, state) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    if let Some(rejection) = Rejection::of(&error) {
                        log_rejection(rejection);
                        send_handshake(&mut socket, &rejection.record()?).await?;
                        let _ = socket.close().await;
                    }
                    return Err(error);
                }
            };
            send_handshake(&mut socket, &response).await?;
            Ok((peer, context, Self::new(socket, state, records, incoming)))
        })
        .await
        .with_kind(ErrorKind::Network)?
    }

    fn fail(&mut self, error: Error) -> axum::Error {
        self.fused = true;
        self.outgoing = None;
        self.pending.clear();
        axum::Error::new(error.source)
    }

    fn poll_pending(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), axum::Error>> {
        while self.outgoing.is_some() || !self.pending.is_empty() {
            ready!(self.inner.poll_ready_unpin(cx))?;
            let message = if let Some(outgoing) = &mut self.outgoing {
                let record = match self.codec.seal_record(outgoing) {
                    Ok(record) => record,
                    Err(error) => return Poll::Ready(Err(self.fail(error))),
                };
                if outgoing.is_finished() {
                    if outgoing.closing {
                        self.pending.push_front(Message::Close(None));
                    }
                    self.outgoing = None;
                }
                record
            } else {
                self.pending.pop_front().unwrap()
            };
            self.inner.start_send_unpin(message)?;
        }
        Poll::Ready(Ok(()))
    }
}

impl Stream for EncryptedSocket {
    type Item = Result<Message, axum::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if this.fused {
            return Poll::Ready(None);
        }
        loop {
            if this.closing.is_some() {
                // Authenticated close results survive failed transport acknowledgements.
                if ready!(this.poll_pending(cx)).is_ok() {
                    let _ = ready!(this.inner.poll_flush_unpin(cx));
                }
                this.fused = true;
                return Poll::Ready(Some(Ok(this.closing.take().unwrap())));
            }
            match this.codec.next_message() {
                Ok(Some(message @ Message::Close(_))) => {
                    if this.codec.has_partial_message() {
                        return Poll::Ready(Some(Err(this.fail(invalid_message()))));
                    }
                    this.closing = Some(message);
                    this.pending.push_back(Message::Close(None));
                    continue;
                }
                Ok(Some(message)) => return Poll::Ready(Some(Ok(message))),
                Ok(None) => (),
                Err(error) => return Poll::Ready(Some(Err(this.fail(error)))),
            }
            match ready!(this.inner.poll_next_unpin(cx)) {
                Some(Ok(Message::Binary(bytes))) => this.codec.feed(&bytes),
                Some(Ok(Message::Text(_))) => {
                    return Poll::Ready(Some(Err(this.fail(invalid_message()))));
                }
                Some(Ok(Message::Close(_))) | None if this.codec.has_partial_message() => {
                    return Poll::Ready(Some(Err(this.fail(invalid_message()))));
                }
                Some(Ok(Message::Close(_))) => {
                    this.fused = true;
                    return Poll::Ready(Some(Ok(Message::Close(None))));
                }
                other => return Poll::Ready(other),
            }
        }
    }
}

impl Sink<Message> for EncryptedSocket {
    type Error = axum::Error;

    fn poll_ready(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        if this.fused {
            return Poll::Ready(Err(axum::Error::new(std::io::Error::from(
                std::io::ErrorKind::BrokenPipe,
            ))));
        }
        ready!(this.poll_pending(cx))?;
        this.inner.poll_ready_unpin(cx)
    }

    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), Self::Error> {
        let this = self.get_mut();
        match this.codec.seal(message).map_err(|error| this.fail(error))? {
            Sealed::Records(outgoing) => this.outgoing = Some(outgoing),
            Sealed::Control(control) => this.pending.push_back(control),
        }
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        ready!(this.poll_pending(cx))?;
        this.inner.poll_flush_unpin(cx)
    }

    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        let this = self.get_mut();
        ready!(this.poll_pending(cx))?;
        this.inner.poll_close_unpin(cx)
    }
}

impl rpc_toolkit::WebSocketTransport for EncryptedSocket {
    /// Seals each record straight from the segments; none is joined into one buffer.
    fn start_send_text(&mut self, segments: Vec<Bytes>) -> Result<(), axum::Error> {
        let outgoing = self
            .codec
            .records(MessageKind::Text, segments)
            .map_err(|error| self.fail(error))?;
        self.outgoing = Some(outgoing);
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests;
