//! Serves one DNS server list on loopback, optionally bound to a VPN for upstream queries.

mod bind;
pub mod config;
mod listen;
mod methods;
mod upstream;
mod validate;

use std::sync::Arc;

use hickory_net::proto::dnssec::TrustAnchors;
use hickory_net::proto::op::{Edns, Message, MessageType, OpCode, ResponseCode};

pub use crate::bind::BoundProvider;
use crate::config::{Config, Dnssec};
pub use crate::listen::serve;
use crate::upstream::{clock_trusted, tls_config, Error, Upstream};
use crate::validate::{Outcome, Pool, Validator};

pub struct Forwarder {
    pool: Pool,
    validator: Option<Validator>,
    clock_trusted: fn() -> bool,
}

/// UDP payload size advertised in replies that the forwarder writes itself.
const EDNS_PAYLOAD: u16 = 1232;

impl Forwarder {
    pub fn new(config: &Config) -> Result<Self, Error> {
        Self::build(config, Arc::new(TrustAnchors::default()), clock_trusted)
    }

    fn build(
        config: &Config,
        anchors: Arc<TrustAnchors>,
        clock_trusted: fn() -> bool,
    ) -> Result<Self, Error> {
        let provider = BoundProvider::new(config.interface.as_deref());
        let tls = tls_config()?;
        let pool = Pool {
            upstreams: config
                .servers
                .iter()
                .map(|server| Upstream::new(server.clone(), provider.clone(), tls.clone()))
                .collect::<Result<_, _>>()?,
            method: config.method,
        };
        let validator = (config.dnssec != Dnssec::Off)
            .then(|| Validator::new(pool.clone(), config.dnssec, anchors));
        Ok(Self {
            pool,
            validator,
            clock_trusted,
        })
    }

    /// The reply to one query, or `None` for a message that gets no reply.
    pub async fn answer(&self, query: &[u8], udp: bool) -> Option<Vec<u8>> {
        let query = match Message::from_vec(query) {
            Ok(query) => query,
            Err(_) => {
                let id = u16::from_be_bytes(query.get(..2)?.try_into().ok()?);
                return Message::error_msg(id, OpCode::Query, ResponseCode::FormErr)
                    .to_vec()
                    .ok();
            }
        };
        if query.metadata.message_type != MessageType::Query {
            return None;
        }
        let answer = match self.resolve(&query).await {
            Some(answer) => answer,
            None => return reply(&query, ResponseCode::ServFail, false),
        };
        if udp && answer.len() > usize::from(query.max_payload()) {
            return reply(&query, ResponseCode::NoError, true);
        }
        Some(answer)
    }

    async fn resolve(&self, query: &Message) -> Option<Vec<u8>> {
        if let Some(validator) = self.validator(query) {
            match validator.answer(query).await {
                Outcome::Answer(answer) => return answer.to_vec().ok(),
                Outcome::ServFail => return None,
                Outcome::Unchecked => {}
            }
        }
        let mut answer = self.pool.resolve(query).await?;
        if self.validator.is_some() {
            // On validation-enabled lists, AD attests to this forwarder's validation.
            const AD: u8 = 1 << 5;
            *answer.get_mut(3)? &= !AD;
        }
        Some(answer)
    }

    fn validator(&self, query: &Message) -> Option<&Validator> {
        let validator = self.validator.as_ref()?;
        (query.metadata.op_code == OpCode::Query
            && !query.metadata.checking_disabled
            && query.queries.len() == 1
            && (self.clock_trusted)())
        .then_some(validator)
    }
}

fn reply(query: &Message, code: ResponseCode, truncated: bool) -> Option<Vec<u8>> {
    let mut reply = Message::error_msg(query.metadata.id, query.metadata.op_code, code);
    reply.metadata.recursion_desired = query.metadata.recursion_desired;
    reply.metadata.recursion_available = true;
    reply.metadata.checking_disabled = query.metadata.checking_disabled;
    reply.metadata.truncation = truncated;
    reply.queries = query.queries.clone();
    reply.edns = reply_edns(query);
    reply.to_vec().ok()
}

fn reply_edns(query: &Message) -> Option<Edns> {
    let dnssec_ok = query.edns.as_ref()?.flags().dnssec_ok;
    let mut edns = Edns::new();
    edns.set_max_payload(EDNS_PAYLOAD);
    edns.set_dnssec_ok(dnssec_ok);
    Some(edns)
}

#[cfg(test)]
mod tests;
