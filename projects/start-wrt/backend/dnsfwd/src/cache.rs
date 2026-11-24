use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use hickory_net::proto::op::{Message, OpCode, Query, ResponseCode};
use hickory_net::proto::rr::RData;

const CAPACITY: usize = 1000;
/// Upper bound on how long any answer is kept, whatever its TTL.
const MAX_TTL: u32 = 86_400;

/// Answers keyed by question and the EDNS DO and CD bits, held for their TTL.
#[derive(Default)]
pub struct Cache {
    entries: Mutex<HashMap<Key, Entry>>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    question: Query,
    dnssec_ok: bool,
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
        (query.metadata.op_code == OpCode::Query).then(|| Self {
            question: question.clone(),
            dnssec_ok: query.edns.as_ref().is_some_and(|e| e.flags().dnssec_ok),
            checking_disabled: query.metadata.checking_disabled,
        })
    }
}

impl Cache {
    /// The stored answer to `query`, with its TTLs reduced by the time held.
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

    pub fn clear(&self) {
        self.entries.lock().unwrap().clear();
    }

    /// Stores `answer` when its records allow caching.
    pub fn insert(&self, query: &Message, answer: &Message) {
        let Some(key) = Key::of(query) else {
            return;
        };
        let Some(ttl) = cache_ttl(answer).filter(|ttl| *ttl > 0) else {
            return;
        };
        let stored = Instant::now();
        let entry = Entry {
            answer: answer.clone(),
            stored,
            expires: stored + Duration::from_secs(u64::from(ttl.min(MAX_TTL))),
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

/// Seconds that `answer` may be cached: the lowest answer TTL, or for a negative
/// answer the SOA's negative TTL (RFC 2308). `None` when it must not be cached.
fn cache_ttl(answer: &Message) -> Option<u32> {
    if answer.metadata.truncation || answer.queries.len() != 1 {
        return None;
    }
    let negative = match answer.metadata.response_code {
        ResponseCode::NXDomain => true,
        ResponseCode::NoError => answer.answers.is_empty(),
        _ => return None,
    };
    if !negative {
        return answer.answers.iter().map(|record| record.ttl).min();
    }
    answer
        .authorities
        .iter()
        .find_map(|record| match &record.data {
            RData::SOA(soa) => Some(record.ttl.min(soa.minimum)),
            _ => None,
        })
}
