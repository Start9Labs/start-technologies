//! A DNS forwarder for one StartWRT profile: it answers on a loopback port and forwards each
//! query unchanged to the profile's servers, over sockets bound to the profile's interface.

mod bind;
pub mod config;
mod listen;
mod methods;
mod upstream;
mod validate;

use std::path::Path;
use std::sync::Arc;

use hickory_net::proto::dnssec::TrustAnchors;
use hickory_net::proto::op::{Edns, Message, MessageType, OpCode, ResponseCode};

pub use crate::bind::BoundProvider;
use crate::config::{Config, Dnssec};
pub use crate::listen::serve;
use crate::upstream::{tls_config, Error, Upstream, CLOCK_TRUSTED};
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
        Self::build(config, Arc::new(TrustAnchors::default()), || {
            Path::new(CLOCK_TRUSTED).exists()
        })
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
        if let Some(validator) = self.validator(&query) {
            match validator.answer(&query).await {
                Outcome::Answer(answer) => return encode(&query, answer, udp),
                Outcome::ServFail => return reply(&query, ResponseCode::ServFail, false),
                Outcome::Unchecked => {}
            }
        }
        let answer = match methods::resolve(&self.pool.upstreams, self.pool.method, &query).await {
            Some(answer) => answer,
            None => return reply(&query, ResponseCode::ServFail, false),
        };
        if udp && answer.len() > usize::from(query.max_payload()) {
            return reply(&query, ResponseCode::NoError, true);
        }
        Some(answer)
    }

    /// The validator for a query, unless the client disabled checking or the clock is unsynced.
    fn validator(&self, query: &Message) -> Option<&Validator> {
        let validator = self.validator.as_ref()?;
        (!query.metadata.checking_disabled
            && query.queries.len() == 1
            && (self.clock_trusted)())
        .then_some(validator)
    }
}

fn encode(query: &Message, answer: Message, udp: bool) -> Option<Vec<u8>> {
    let answer = answer.to_vec().ok()?;
    if udp && answer.len() > usize::from(query.max_payload()) {
        return reply(query, ResponseCode::NoError, true);
    }
    Some(answer)
}

fn reply(query: &Message, code: ResponseCode, truncated: bool) -> Option<Vec<u8>> {
    let mut reply = Message::error_msg(query.metadata.id, query.metadata.op_code, code);
    reply.metadata.recursion_desired = query.metadata.recursion_desired;
    reply.metadata.recursion_available = true;
    reply.metadata.checking_disabled = query.metadata.checking_disabled;
    reply.metadata.truncation = truncated;
    reply.queries = query.queries.clone();
    reply.edns = query.edns.as_ref().map(|query| {
        let mut edns = Edns::new();
        edns.set_max_payload(EDNS_PAYLOAD);
        edns.set_dnssec_ok(query.flags().dnssec_ok);
        edns
    });
    reply.to_vec().ok()
}

#[cfg(test)]
mod tests;
