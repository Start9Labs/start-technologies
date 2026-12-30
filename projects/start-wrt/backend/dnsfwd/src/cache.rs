use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hickory_net::proto::op::{DnsResponse, Message, OpCode, Query, ResponseCode};
use hickory_net::proto::rr::RecordType;

const CAPACITY: usize = 1000;
const MAX_TTL: u32 = 86_400;

/// Responses to ordinary recursive queries, excluding transaction-specific data.
#[derive(Default)]
pub struct Cache {
    entries: Mutex<HashMap<Key, Entry>>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    question: Query,
    edns_dnssec_ok: Option<bool>,
    authentic_data: bool,
    checking_disabled: bool,
}

struct Entry {
    answer: Message,
    stored: Instant,
    expires: Instant,
}

impl Key {
    fn of(query: &Message) -> Option<Self> {
        let [question] = query.queries.as_slice() else {
            return None;
        };
        if query.metadata.op_code != OpCode::Query
            || !query.metadata.recursion_desired
            || query.metadata.truncation
            || query.all_sections().next().is_some()
            || carries_context(query)
        {
            return None;
        }
        Some(Self {
            question: question.clone(),
            edns_dnssec_ok: query.edns.as_ref().map(|edns| edns.flags().dnssec_ok),
            authentic_data: query.metadata.authentic_data,
            checking_disabled: query.metadata.checking_disabled,
        })
    }
}

impl Cache {
    /// The cached reply with its remaining TTLs.
    pub fn get(&self, query: &Message) -> Option<Message> {
        let key = Key::of(query)?;
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap();
        let entry = entries.get(&key)?;
        if entry.expires <= now {
            entries.remove(&key);
            return None;
        }
        let held = u32::try_from(now.duration_since(entry.stored).as_secs()).unwrap_or(u32::MAX);
        let mut answer = entry.answer.clone();
        drop(entries);
        for record in answer
            .answers
            .iter_mut()
            .chain(&mut answer.authorities)
            .chain(&mut answer.additionals)
        {
            record.ttl = record.ttl.saturating_sub(held);
        }
        answer.metadata.id = query.metadata.id;
        answer.queries = query.queries.clone();
        Some(answer)
    }

    /// Caches a reusable reply to a matching question.
    pub fn insert(&self, query: &Message, answer: &DnsResponse) {
        let Some(key) = Key::of(query) else {
            return;
        };
        if answer.queries != query.queries || answer.metadata.op_code != query.metadata.op_code {
            return;
        }
        let stored = Instant::now();
        let Some(entry) = Entry::new(answer, key.question.query_type(), stored) else {
            return;
        };
        let mut entries = self.entries.lock().unwrap();
        if entries.len() >= CAPACITY && !entries.contains_key(&key) {
            entries.retain(|_, entry| entry.expires > stored);
            if entries.len() >= CAPACITY {
                let soonest = entries
                    .iter()
                    .min_by_key(|(_, entry)| entry.expires)
                    .map(|(key, _)| key.clone());
                if let Some(soonest) = soonest {
                    entries.remove(&soonest);
                }
            }
        }
        entries.insert(key, entry);
    }
}

impl Entry {
    fn new(answer: &DnsResponse, query_type: RecordType, stored: Instant) -> Option<Self> {
        if answer.metadata.truncation || carries_context(answer) {
            return None;
        }
        let negative = match answer.metadata.response_code {
            ResponseCode::NXDomain => true,
            ResponseCode::NoError => !answer.answers.iter().any(|record| {
                query_type == RecordType::ANY || record.record_type() == query_type
            }),
            _ => return None,
        };
        let mut ttl = answer
            .all_sections()
            .map(|record| record.ttl)
            .min()?
            .min(MAX_TTL);
        if negative {
            ttl = ttl.min(answer.negative_ttl()?);
        }
        if ttl == 0 {
            return None;
        }
        let mut message = (**answer).clone();
        if negative {
            for record in &mut message.authorities {
                if record.record_type() == RecordType::SOA {
                    record.ttl = ttl;
                }
            }
        }
        Some(Self {
            answer: message,
            stored,
            expires: stored + Duration::from_secs(u64::from(ttl)),
        })
    }
}

fn carries_context(message: &Message) -> bool {
    message.signature().is_some()
        || message.edns.as_ref().is_some_and(|edns| {
            edns.version() != 0 || edns.flags().z != 0 || !edns.options().as_ref().is_empty()
        })
}
