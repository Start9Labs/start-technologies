use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::ws::Message;
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WireMessage;

use super::*;
use crate::net::web_server::{Acceptor, WebServer};
use crate::registry::context::RegistryContext;
use crate::rpc_continuations::websocket_tests::echo;
use crate::rpc_continuations::{OpenAuthedContinuations, RpcContinuation, WebSocketPolicy};
use crate::sign::session::{PreparedClient, Rejection};
use crate::sign::{AnySigningKey, Signer};
use crate::util::GeneralBoxedGuard;
use crate::util::net::secure::tests::raw_socket;

const ADDRESS: &str = "127.0.0.1";

struct Fixture {
    context: RegistryContext,
    client: Signer,
    host: String,
    _server: WebServer<Vec<tokio::net::TcpListener>>,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let client: Signer = AnySigningKey::generate().into();
        let directory = tempfile::tempdir().unwrap();
        let context = crate::registry::context::test_context(
            directory.path().into(),
            client.verifying_key().await.unwrap(),
        )
        .await;
        let listener = tokio::net::TcpListener::bind((ADDRESS, 0)).await.unwrap();
        let host = format!("ws://{}", listener.local_addr().unwrap());
        let router = crate::registry::registry_router(context.clone());
        let server = WebServer::new(Acceptor::new(vec![listener]), router);
        Self {
            context,
            client,
            host,
            _server: server,
            _directory: directory,
        }
    }

    async fn issue(&self, continuation: RpcContinuation) -> Guid {
        let guid = Guid::new();
        self.context
            .rpc_continuations
            .add(guid.clone(), continuation)
            .await;
        guid
    }

    fn encrypted_url(&self, guid: &Guid) -> String {
        format!("{}{}/{guid}", self.host, RpcSessionUpgrader::PATH)
    }

    fn plaintext_url(&self, guid: &Guid) -> String {
        format!("{}{}/{guid}", self.host, RpcContinuations::LEGACY_WS_PATH)
    }

    async fn observed(&self) -> (Guid, Arc<AtomicBool>) {
        let called = Arc::new(AtomicBool::new(false));
        let observer = called.clone();
        let guid = self
            .issue(RpcContinuation::ws(
                WebSocketPolicy::Authenticated,
                move |_| async move {
                    observer.store(true, Ordering::SeqCst);
                },
                Duration::from_secs(30),
            ))
            .await;
        (guid, called)
    }
}

async fn initiate(
    url: &str,
    signer: &Signer,
    target: Target,
    timestamp: i64,
) -> Result<EncryptedSocket, Error> {
    let prepared = PreparedClient::at(signer, ADDRESS, target, timestamp)
        .await
        .unwrap();
    EncryptedSocket::initiate(
        raw_socket(url).await,
        prepared,
        NonZeroUsize::new(64 * 1024 * 1024).unwrap(),
    )
    .await
    .map(|(_, socket)| socket)
}

async fn redeem(fixture: &Fixture, guid: &Guid, signer: &Signer) -> EncryptedSocket {
    initiate(
        &fixture.encrypted_url(guid),
        signer,
        Target::Continuation(guid.clone()),
        crate::sign::commitment::request::unix_timestamp(),
    )
    .await
    .unwrap()
}

async fn assert_echoes(socket: &mut EncryptedSocket, message: Message) {
    socket.send(message.clone()).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        message
    );
}

#[tokio::test]
async fn guid_quiescence_joins_plaintext_and_encrypted_callback_destruction() {
    for encrypted in [false, true] {
        let fixture = Fixture::new().await;
        let (started, running) = tokio::sync::oneshot::channel();
        let (stopped, ended) = tokio::sync::oneshot::channel();
        let guard = GeneralBoxedGuard::new(move || stopped.send(()).unwrap());
        let guid = fixture
            .issue(RpcContinuation::ws(
                WebSocketPolicy::Authenticated,
                move |_| async move {
                    let _guard = guard;
                    started.send(()).unwrap();
                    std::future::pending::<()>().await;
                },
                Duration::from_secs(30),
            ))
            .await;
        let _socket: rpc_toolkit::BoxWebSocket = if encrypted {
            Box::new(redeem(&fixture, &guid, &fixture.client).await)
        } else {
            raw_socket(&fixture.plaintext_url(&guid)).await
        };
        tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap();

        tokio::time::timeout(Duration::from_secs(5), fixture._server.quiesce())
            .await
            .unwrap();

        assert!(ended.now_or_never().unwrap().is_ok());
    }
}

#[tokio::test]
async fn guid_quiescence_joins_an_unfinished_encrypted_admission() {
    let fixture = Fixture::new().await;
    let (stopped, ended) = tokio::sync::oneshot::channel();
    let guard = GeneralBoxedGuard::new(move || stopped.send(()).unwrap());
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            move |_| async move {
                let _guard = guard;
                panic!("unfinished admission invoked the callback");
            },
            Duration::from_secs(30),
        ))
        .await;
    let _socket = raw_socket(&fixture.encrypted_url(&guid)).await;

    tokio::time::timeout(Duration::from_secs(5), fixture._server.quiesce())
        .await
        .unwrap();

    assert!(ended.now_or_never().unwrap().is_ok());
}

#[tokio::test]
async fn secured_public_continuations_preserve_exact_plaintext_budget() {
    let fixture = Fixture::new().await;
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Public,
            echo,
            Duration::from_secs(30),
        ))
        .await;
    let mut socket = redeem(&fixture, &guid, &fixture.client).await;
    assert_echoes(&mut socket, Message::Binary(vec![255; 1024].into())).await;
    socket
        .send(Message::Binary(vec![255; 1025].into()))
        .await
        .unwrap();
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(3), socket.next())
            .await
            .unwrap(),
        Some(Ok(Message::Binary(_)))
    ));
}

#[tokio::test]
async fn secured_authenticated_continuations_preserve_text_and_binary_bulk() {
    let fixture = Fixture::new().await;
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ))
        .await;
    let mut socket = redeem(&fixture, &guid, &fixture.client).await;
    for message in [
        Message::Text("x".repeat(2 * 1024 * 1024).into()),
        Message::Binary(vec![255; 2 * 1024 * 1024].into()),
    ] {
        assert_echoes(&mut socket, message).await;
    }
}

#[tokio::test]
async fn revocation_cancels_the_pending_encrypted_handshake_before_callback() {
    let fixture = Fixture::new().await;
    let open = OpenAuthedContinuations::new();
    let called = Arc::new(AtomicBool::new(false));
    let observer = called.clone();
    let guid = fixture
        .issue(RpcContinuation::ws_authed(
            open.subscribe_to_kill("client"),
            WebSocketPolicy::Authenticated,
            move |_| async move {
                observer.store(true, Ordering::SeqCst);
            },
            Duration::from_secs(30),
        ))
        .await;
    let mut raw = raw_socket(&fixture.encrypted_url(&guid)).await;
    raw.send(Message::Binary(vec![0].into())).await.unwrap();
    open.kill(&"client");
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(3), raw.next())
            .await
            .unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn encrypted_continuation_admission_ignores_the_clock() {
    let fixture = Fixture::new().await;
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ))
        .await;
    let skewed = crate::sign::commitment::request::unix_timestamp() - 24 * 60 * 60;
    let mut socket = initiate(
        &fixture.encrypted_url(&guid),
        &fixture.client,
        Target::Continuation(guid.clone()),
        skewed,
    )
    .await
    .unwrap();
    assert_echoes(&mut socket, Message::Text("skewed".into())).await;
}

#[tokio::test]
async fn encrypted_continuation_refuses_another_target() {
    let fixture = Fixture::new().await;
    for target in [Target::Rpc, Target::Continuation(Guid::new())] {
        let (guid, called) = fixture.observed().await;
        let error = initiate(
            &fixture.encrypted_url(&guid),
            &fixture.client,
            target,
            crate::sign::commitment::request::unix_timestamp(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(Rejection::of(&error), Some(&Rejection::WrongTarget {}));
        assert!(!called.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn encrypted_route_refuses_plaintext() {
    let fixture = Fixture::new().await;
    let (guid, called) = fixture.observed().await;
    let mut raw = raw_socket(&fixture.encrypted_url(&guid)).await;
    raw.send(Message::Text("not an encrypted handshake".into()))
        .await
        .unwrap();
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(3), raw.next())
            .await
            .unwrap(),
        Some(Ok(Message::Text(_)))
    ));
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn plaintext_route_redeems_a_guid() {
    let fixture = Fixture::new().await;
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ))
        .await;
    let (mut socket, _) = tokio_tungstenite::connect_async(fixture.plaintext_url(&guid))
        .await
        .unwrap();
    socket
        .send(WireMessage::Text("plain".into()))
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        WireMessage::Text("plain".into())
    );
}

#[tokio::test]
async fn a_guid_is_redeemed_once_across_both_routes() {
    let fixture = Fixture::new().await;
    let issue = || {
        fixture.issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ))
    };
    let encrypted_first = issue().await;
    let _socket = redeem(&fixture, &encrypted_first, &fixture.client).await;
    for url in [
        fixture.encrypted_url(&encrypted_first),
        fixture.plaintext_url(&encrypted_first),
    ] {
        assert!(tokio_tungstenite::connect_async(url).await.is_err());
    }
    let plaintext_first = issue().await;
    let _plain = tokio_tungstenite::connect_async(fixture.plaintext_url(&plaintext_first))
        .await
        .unwrap();
    for url in [
        fixture.encrypted_url(&plaintext_first),
        fixture.plaintext_url(&plaintext_first),
    ] {
        assert!(tokio_tungstenite::connect_async(url).await.is_err());
    }
}

#[tokio::test]
async fn encrypted_redemption_admits_any_identity_holding_the_guid() {
    let fixture = Fixture::new().await;
    let guid = fixture
        .issue(RpcContinuation::ws(
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ))
        .await;
    let stranger: Signer = AnySigningKey::generate().into();
    let mut socket = redeem(&fixture, &guid, &stranger).await;
    assert_echoes(&mut socket, Message::Text("any identity".into())).await;
}
