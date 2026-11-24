use std::future::ready;
use std::pin::pin;

use futures_util::stream::{self, FuturesUnordered, Stream, StreamExt};
use hickory_net::proto::op::{DnsResponse, Message, ResponseCode};
use rand::seq::SliceRandom;
use tracing::debug;

use crate::config::Method;
use crate::upstream::Upstream;

/// The first final answer, else the last answer received.
pub async fn resolve(
    upstreams: &[Upstream],
    method: Method,
    query: &Message,
) -> Option<DnsResponse> {
    match method {
        Method::InOrder => in_order(upstreams.iter(), query).await,
        Method::Random => {
            let mut shuffled: Vec<_> = upstreams.iter().collect();
            shuffled.shuffle(&mut rand::rng());
            in_order(shuffled.into_iter(), query).await
        }
        Method::Fastest => {
            let pending: FuturesUnordered<_> =
                upstreams.iter().map(|u| attempt(u, query)).collect();
            select_answer(pending).await
        }
    }
}

async fn in_order<'a>(
    upstreams: impl Iterator<Item = &'a Upstream>,
    query: &Message,
) -> Option<DnsResponse> {
    select_answer(stream::iter(upstreams).then(|upstream| attempt(upstream, query))).await
}

async fn select_answer(answers: impl Stream<Item = Option<DnsResponse>>) -> Option<DnsResponse> {
    let mut answers = pin!(answers.filter_map(ready));
    let mut fallback = None;
    while let Some(answer) = answers.next().await {
        if matches!(
            answer.metadata.response_code,
            ResponseCode::NoError | ResponseCode::NXDomain
        ) {
            return Some(answer);
        }
        fallback = Some(answer);
    }
    fallback
}

async fn attempt(upstream: &Upstream, query: &Message) -> Option<DnsResponse> {
    let addr = upstream.server.socket_addr();
    match tokio::time::timeout(upstream.server.timeout(), upstream.exchange(query)).await {
        Ok(Ok(answer)) => Some(answer),
        Ok(Err(e)) => {
            debug!(%addr, "upstream failed: {e}");
            None
        }
        Err(_) => {
            debug!(%addr, "upstream timed out");
            None
        }
    }
}
