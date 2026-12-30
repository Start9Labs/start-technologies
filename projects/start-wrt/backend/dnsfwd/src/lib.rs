//! A loopback DNS forwarder for one StartWRT profile. Upstream sockets use the profile's
//! interface when configured.

mod bind;
mod cache;
pub mod config;
mod listen;
mod methods;
mod servers;
mod upstream;
mod validate;

use std::path::Path;
use std::sync::Arc;

use hickory_net::proto::dnssec::TrustAnchors;
use hickory_net::proto::op::{Edns, Message, MessageType, OpCode, ResponseCode};

use crate::cache::Cache;
use crate::config::{Config, Dnssec};
pub use crate::listen::serve;
use crate::servers::Servers;
use crate::upstream::{Error, CLOCK_TRUSTED};
use crate::validate::{Outcome, Pool, Validator};

/// The upstream policy and connections for one profile.
pub struct Forwarder {
    pool: Pool,
    cache: Cache,
    validator: Option<Validator>,
    clock_trusted: fn() -> bool,
}

/// UDP payload size advertised in replies that the forwarder writes itself.
const EDNS_PAYLOAD: u16 = 1232;

/// The AD bit in the fourth byte of a DNS header.
const AD: u8 = 1 << 5;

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
        let pool = Pool {
            servers: Arc::new(Servers::new(config)?),
            method: config.method,
        };
        let validator = (config.dnssec != Dnssec::Off)
            .then(|| Validator::new(pool.clone(), config.dnssec, anchors));
        Ok(Self {
            pool,
            cache: Cache::default(),
            validator,
            clock_trusted,
        })
    }

    /// Reply bytes for a query. DNS responses are ignored.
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
        let (upstreams, changed) = self.pool.servers.current().await;
        if changed {
            self.cache.clear();
        }
        if let Some(validator) = self.validator(&query) {
            match validator.answer(&query).await {
                Outcome::Answer(answer) => {
                    let code = answer.metadata.response_code;
                    return finish(&query, code, answer.to_vec().ok()?, udp);
                }
                Outcome::ServFail => return reply(&query, ResponseCode::ServFail, false),
                Outcome::Unchecked => {}
            }
        }
        let (code, mut bytes) = match self.cache.get(&query) {
            Some(cached) => (cached.metadata.response_code, cached.to_vec().ok()?),
            None => match methods::resolve(&upstreams, self.pool.method, &query).await {
                Some(answer) => {
                    self.cache.insert(&query, &answer);
                    let code = answer.metadata.response_code;
                    let mut bytes = answer.into_buffer();
                    bytes[..2].copy_from_slice(&query.metadata.id.to_be_bytes());
                    (code, bytes)
                }
                None => return reply(&query, ResponseCode::ServFail, false),
            },
        };
        if self.validator.is_some() {
            // AD on a checked list attests to this forwarder's own validation.
            *bytes.get_mut(3)? &= !AD;
        }
        finish(&query, code, bytes, udp)
    }

    /// The validator for a query, unless the client disabled checking or the clock is unsynced.
    fn validator(&self, query: &Message) -> Option<&Validator> {
        let validator = self.validator.as_ref()?;
        (query.metadata.op_code == OpCode::Query
            && !query.metadata.checking_disabled
            && query.queries.len() == 1
            && (self.clock_trusted)())
        .then_some(validator)
    }
}

fn finish(query: &Message, code: ResponseCode, bytes: Vec<u8>, udp: bool) -> Option<Vec<u8>> {
    if udp && bytes.len() > usize::from(query.max_payload()) {
        return reply(query, code, true);
    }
    Some(bytes)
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
