use std::pin::Pin;
use std::sync::Arc;

use futures_util::stream::{self, Stream};
use hickory_net::dnssec::DnssecDnsHandle;
use hickory_net::proto::dnssec::{Proof, TrustAnchors};
use hickory_net::proto::op::{DnsRequest, DnsRequestOptions, DnsResponse, Edns, Message};
use hickory_net::proto::rr::{Record, RecordType};
use hickory_net::xfer::FirstAnswer;
use hickory_net::{DnsError, DnsHandle, NetError};
use tracing::warn;

use crate::bind::BoundProvider;
use crate::config::{Dnssec, Method};
use crate::methods;
use crate::upstream::Upstream;
use crate::EDNS_PAYLOAD;

const NO_ANSWER: &str = "no server answered";

/// A list's servers and method, as a handle that hickory's validator sends through.
#[derive(Clone)]
pub struct Pool {
    pub upstreams: Arc<[Upstream]>,
    pub method: Method,
}

impl DnsHandle for Pool {
    type Response = Pin<Box<dyn Stream<Item = Result<DnsResponse, NetError>> + Send>>;
    type Runtime = BoundProvider;

    fn send(&self, request: DnsRequest) -> Self::Response {
        let pool = self.clone();
        Box::pin(stream::once(async move {
            let (mut query, _) = request.into_parts();
            // A validating server then returns failing answers instead of SERVFAIL.
            query.metadata.checking_disabled = true;
            let answer = methods::resolve(&pool.upstreams, pool.method, &query)
                .await
                .ok_or(NetError::Msg(NO_ANSWER.into()))?;
            DnsResponse::from_buffer(answer).map_err(NetError::from)
        }))
    }
}

pub struct Validator {
    handle: DnssecDnsHandle<Pool>,
    mode: Dnssec,
}

/// The validator's reply to a query, before the forwarder encodes it.
pub enum Outcome {
    Answer(Message),
    ServFail,
    /// The answer could not be checked; the query is forwarded unchecked.
    Unchecked,
}

impl Validator {
    pub fn new(pool: Pool, mode: Dnssec, anchors: Arc<TrustAnchors>) -> Self {
        Self {
            handle: DnssecDnsHandle::with_trust_anchor(pool, anchors),
            mode,
        }
    }

    pub async fn answer(&self, query: &Message) -> Outcome {
        let request = DnsRequest::new(query.clone(), DnsRequestOptions::default());
        let (response, proof) = match self.handle.send(request).first_answer().await {
            Ok(response) => {
                let proof = proof_of(&response);
                (response, proof)
            }
            Err(NetError::Dns(DnsError::Nsec {
                response, proof, ..
            })) => (*response, proof),
            Err(NetError::Msg(msg)) if msg == NO_ANSWER => return Outcome::ServFail,
            Err(e) => {
                warn!(query = %describe(query), "DNSSEC validation failed: {e}");
                return match self.mode {
                    Dnssec::Enforce => Outcome::ServFail,
                    _ => Outcome::Unchecked,
                };
            }
        };
        if matches!(proof, Proof::Bogus | Proof::Indeterminate) {
            warn!(query = %describe(query), "DNSSEC validation failed: {proof}");
            if self.mode == Dnssec::Enforce {
                return Outcome::ServFail;
            }
        }
        Outcome::Answer(reply(query, response, proof == Proof::Secure))
    }
}

/// Bogus when any record fails; Secure when every answer, or for an empty answer every
/// authority record, is proven.
fn proof_of(response: &Message) -> Proof {
    let checked = |records: &[Record]| -> Vec<Proof> {
        records
            .iter()
            .filter(|r| r.record_type() != RecordType::RRSIG)
            .map(|r| r.proof)
            .collect()
    };
    let answers = checked(&response.answers);
    let authorities = checked(&response.authorities);
    if answers
        .iter()
        .chain(&authorities)
        .any(|p| matches!(p, Proof::Bogus | Proof::Indeterminate))
    {
        return Proof::Bogus;
    }
    let proven = if answers.is_empty() {
        authorities
    } else {
        answers
    };
    if !proven.is_empty() && proven.iter().all(|p| *p == Proof::Secure) {
        Proof::Secure
    } else {
        Proof::Insecure
    }
}

/// The validated answer for the client, with the AD bit set only for a proven answer that
/// the client can use, and DNSSEC records left out for a client that did not ask for them.
fn reply(query: &Message, response: DnsResponse, secure: bool) -> Message {
    let (mut message, _) = response.into_parts();
    let dnssec_ok = query
        .edns
        .as_ref()
        .is_some_and(|edns| edns.flags().dnssec_ok);
    if !dnssec_ok {
        let asked = query.queries.first().map(|q| q.query_type());
        let keep = |r: &Record| {
            let ty = r.record_type();
            Some(ty) == asked || !matches!(ty, RecordType::RRSIG | RecordType::NSEC | RecordType::NSEC3)
        };
        message.answers.retain(keep);
        message.authorities.retain(keep);
        message.additionals.retain(keep);
    }
    message.metadata.id = query.metadata.id;
    message.metadata.recursion_desired = query.metadata.recursion_desired;
    message.metadata.recursion_available = true;
    message.metadata.checking_disabled = false;
    message.metadata.authentic_data =
        secure && (dnssec_ok || query.metadata.authentic_data);
    message.edns = query.edns.as_ref().map(|_| {
        let mut edns = Edns::new();
        edns.set_max_payload(EDNS_PAYLOAD);
        edns.set_dnssec_ok(dnssec_ok);
        edns
    });
    message
}

fn describe(query: &Message) -> String {
    query
        .queries
        .first()
        .map(|q| format!("{} {}", q.name(), q.query_type()))
        .unwrap_or_default()
}
