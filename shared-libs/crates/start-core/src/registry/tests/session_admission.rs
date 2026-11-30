use super::*;
use crate::sign::session::Rejection;

async fn rejected(url: &str, wire: &[u8], expected: Rejection) {
    let mut raw = raw_socket(url).await;
    let mut framed = (wire.len() as u16).to_be_bytes().to_vec();
    framed.extend_from_slice(wire);
    raw.send(LogicalMessage::Binary(framed.into()))
        .await
        .unwrap();
    let Some(Ok(LogicalMessage::Binary(record))) =
        tokio::time::timeout(Duration::from_secs(3), raw.next())
            .await
            .unwrap()
    else {
        panic!("expected a reject record")
    };
    assert_eq!(Rejection::from_record(&record[2..]), Some(expected));
    assert!(!matches!(
        tokio::time::timeout(Duration::from_secs(3), raw.next())
            .await
            .unwrap(),
        Some(Ok(LogicalMessage::Binary(_)))
    ));
}

#[tokio::test]
async fn replayed_rpc_initiation_is_rejected_by_the_live_admission_policy() {
    let (_temp, ctx, _admin, reader, _) = fixture().await;
    let (url, _task) = session_server(ctx).await;
    let prepared = PreparedClient::new(&reader, "127.0.0.1", Target::Rpc)
        .await
        .unwrap();
    let captured = prepared.message().to_vec();
    let (_peer, _socket) = EncryptedSocket::initiate(
        raw_socket(&secure_url(&url)).await,
        prepared,
        NonZeroUsize::new(1024).unwrap(),
    )
    .await
    .unwrap();
    rejected(&secure_url(&url), &captured, Rejection::ReusedNonce {}).await;
}
