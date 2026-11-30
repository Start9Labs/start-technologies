use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::ws::Message;
use futures::{SinkExt, StreamExt};

use super::*;
use crate::rpc_continuations::websocket_tests::{echo, serve};
use crate::rpc_continuations::{OpenAuthedContinuations, RpcContinuation, WebSocketPolicy};
use crate::sign::{AnySigningKey, Signer};
use crate::util::net::secure::tests::raw_socket;

struct ScopeOwner {
    _context: crate::registry::context::RegistryContext,
    _directory: tempfile::TempDir,
}

async fn scope() -> (SecureSession, Signer, ScopeOwner) {
    let signer: Signer = AnySigningKey::generate().into();
    let directory = tempfile::tempdir().unwrap();
    let peer = signer.verifying_key().await.unwrap();
    let context =
        crate::registry::context::test_context(directory.path().into(), peer.clone()).await;
    let scope = SecureSession {
        peer,
        address: "localhost".into(),
        server_identity: context.server_identity().unwrap().into(),
    };
    (
        scope,
        signer,
        ScopeOwner {
            _directory: directory,
            _context: context,
        },
    )
}

struct OnSession(SecureSession);
impl SessionContext for OnSession {
    fn secure_session(&self) -> Option<&SecureSession> {
        Some(&self.0)
    }
}

async fn connect(url: &str, signer: &Signer) -> EncryptedSocket {
    connect_at(
        url,
        signer,
        crate::sign::commitment::request::unix_timestamp(),
    )
    .await
}

async fn connect_at(url: &str, signer: &Signer, timestamp: i64) -> EncryptedSocket {
    let guid = Url::parse(url)
        .unwrap()
        .path()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let prepared = crate::sign::session::PreparedClient::at(
        signer,
        "localhost",
        Target::Continuation(guid),
        timestamp,
    )
    .await
    .unwrap();
    EncryptedSocket::initiate(
        raw_socket(url).await,
        prepared,
        NonZeroUsize::new(64 * 1024 * 1024).unwrap(),
    )
    .await
    .unwrap()
    .1
}

#[tokio::test]
async fn secured_public_continuations_preserve_exact_plaintext_budget() {
    let (scope, signer, _owner) = scope().await;
    let open = OpenAuthedContinuations::new();
    let (url, _server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Public,
        echo,
        Duration::from_secs(30),
    ))
    .await;
    let mut socket = connect(&url, &signer).await;
    socket
        .send(Message::Binary(vec![255; 1024].into()))
        .await
        .unwrap();
    let echoed = socket.next().await.unwrap().unwrap();
    assert!(matches!(echoed, Message::Binary(ref data) if data.len() ==1024));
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
    let (scope, signer, _owner) = scope().await;
    let open = OpenAuthedContinuations::new();
    let (url, _server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Authenticated,
        echo,
        Duration::from_secs(30),
    ))
    .await;
    let mut socket = connect(&url, &signer).await;
    for message in [
        Message::Text("x".repeat(2 * 1024 * 1024).into()),
        Message::Binary(vec![255; 2 * 1024 * 1024].into()),
    ] {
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
}

#[tokio::test]
async fn revocation_cancels_the_pending_encrypted_handshake_before_callback() {
    let (scope, _signer, _owner) = scope().await;
    let open = Arc::new(OpenAuthedContinuations::new());
    let called = Arc::new(AtomicBool::new(false));
    let observer = called.clone();
    let (url, _server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Authenticated,
        move |_| async move {
            observer.store(true, Ordering::SeqCst);
        },
        Duration::from_secs(30),
    ))
    .await;
    let mut raw = raw_socket(&url).await;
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
    let (scope, signer, _owner) = scope().await;
    let open = OpenAuthedContinuations::new();
    let (url, _server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Authenticated,
        echo,
        Duration::from_secs(30),
    ))
    .await;
    let skewed = crate::sign::commitment::request::unix_timestamp() - 24 * 60 * 60;
    let mut socket = connect_at(&url, &signer, skewed).await;
    socket.send(Message::Text("skewed".into())).await.unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        Message::Text("skewed".into())
    );
}

async fn observed_continuation(
    scope: SecureSession,
) -> (
    String,
    Arc<AtomicBool>,
    OpenAuthedContinuations<&'static str>,
    crate::util::future::NonDetachingJoinHandle<()>,
) {
    let open = OpenAuthedContinuations::new();
    let called = Arc::new(AtomicBool::new(false));
    let observer = called.clone();
    let (url, server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Authenticated,
        move |_| async move {
            observer.store(true, Ordering::SeqCst);
        },
        Duration::from_secs(30),
    ))
    .await;
    (url, called, open, server)
}

#[tokio::test]
async fn encrypted_continuation_refuses_another_target() {
    let (scope, signer, _owner) = scope().await;
    for target in [
        Target::Rpc,
        Target::Continuation(crate::rpc_continuations::Guid::new()),
    ] {
        let (url, called, _open, _server) = observed_continuation(scope.clone()).await;
        let prepared = crate::sign::session::PreparedClient::new(&signer, "localhost", target)
            .await
            .unwrap();
        let error = EncryptedSocket::initiate(
            raw_socket(&url).await,
            prepared,
            NonZeroUsize::new(64 * 1024 * 1024).unwrap(),
        )
        .await
        .err()
        .unwrap();
        assert_eq!(
            crate::sign::session::Rejection::of(&error),
            Some(&crate::sign::session::Rejection::WrongTarget {})
        );
        assert!(!called.load(Ordering::SeqCst));
    }
}

#[tokio::test]
async fn encrypted_continuation_refuses_plaintext() {
    let (scope, _signer, _owner) = scope().await;
    let (url, called, _open, _server) = observed_continuation(scope).await;
    let mut raw = raw_socket(&url).await;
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
async fn encrypted_continuation_is_single_use() {
    let (scope, signer, _owner) = scope().await;
    let open = OpenAuthedContinuations::new();
    let (url, _server) = serve(RpcContinuation::socket_authed(
        &OnSession(scope),
        open.subscribe_to_kill("client"),
        WebSocketPolicy::Authenticated,
        echo,
        Duration::from_secs(30),
    ))
    .await;
    let _socket = connect(&url, &signer).await;
    assert!(tokio_tungstenite::connect_async(&url).await.is_err());
}

#[tokio::test]
async fn encrypted_continuation_refuses_another_identity() {
    let (scope, _signer, _owner) = scope().await;
    let (url, called, _open, _server) = observed_continuation(scope).await;
    let other: Signer = AnySigningKey::generate().into();
    let guid = Url::parse(&url)
        .unwrap()
        .path()
        .rsplit('/')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let prepared =
        crate::sign::session::PreparedClient::new(&other, "localhost", Target::Continuation(guid))
            .await
            .unwrap();
    assert!(
        EncryptedSocket::initiate(
            raw_socket(&url).await,
            prepared,
            NonZeroUsize::new(64 * 1024 * 1024).unwrap(),
        )
        .await
        .is_err()
    );
    assert!(!called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn streamed_continuations_refuse_a_session_caller() {
    let (scope, _signer, _owner) = scope().await;
    let origin = OnSession(scope);
    let open = OpenAuthedContinuations::new();
    for result in [
        RpcContinuation::ws(
            &origin,
            WebSocketPolicy::Public,
            echo,
            Duration::from_secs(30),
        ),
        RpcContinuation::ws_authed(
            &origin,
            open.subscribe_to_kill("client"),
            WebSocketPolicy::Authenticated,
            echo,
            Duration::from_secs(30),
        ),
    ] {
        let Err(error) = result else {
            panic!("a session caller received a streamed continuation");
        };
        assert_eq!(error.kind, ErrorKind::InvalidRequest);
    }
    assert_eq!(
        RpcContinuation::require_legacy_caller(&origin)
            .unwrap_err()
            .kind,
        ErrorKind::InvalidRequest
    );
}
