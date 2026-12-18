//! Small per-[`Client`](crate::Client) response cache.
//!
//! Entries live for the lowest answer TTL, capped at [`MAX_TTL`]; responses
//! without answers are not cached. Once [`MAX_ENTRIES`] is reached, the entry
//! closest to expiry is evicted.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::packet::DomainName;
use crate::{RecordType, Response};

const MAX_TTL: Duration = Duration::from_secs(30);
const MAX_ENTRIES: usize = 512;

type Key = (DomainName, RecordType);

#[derive(Debug, Default)]
pub(crate) struct Cache {
    entries: Mutex<HashMap<Key, Entry>>,
}

#[derive(Debug)]
struct Entry {
    response: Response,
    expires_at: Instant,
}

impl Cache {
    pub(crate) fn get(&self, name: &DomainName, rtype: RecordType) -> Option<Response> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries
            .get(&(name.clone(), rtype))
            .filter(|entry| entry.expires_at > Instant::now())
            .map(|entry| entry.response.clone())
    }

    pub(crate) fn put(&self, name: DomainName, rtype: RecordType, response: &Response) {
        let ttl = Duration::from_secs(u64::from(response.min_ttl())).min(MAX_TTL);
        if ttl.is_zero() {
            return;
        }
        let now = Instant::now();
        let key = (name, rtype);
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);

        if entries.len() >= MAX_ENTRIES
            && !entries.contains_key(&key)
            && let Some(soonest) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(key, _)| key.clone())
        {
            entries.remove(&soonest);
        }

        entries.insert(
            key,
            Entry {
                response: response.clone(),
                expires_at: now.checked_add(ttl).unwrap_or(now),
            },
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::packet::build_query;
    use crate::testutil::build_response;

    fn name(i: usize) -> DomainName {
        DomainName::new(&format!("n{i}.example")).unwrap()
    }

    fn response(ttl: u32) -> Response {
        let query = build_query(&name(0), RecordType::A, rand::random(), 0);
        let rdata = rand::random::<[u8; 4]>().to_vec();
        Response::new(build_response(&query, &[(RecordType::A, ttl, rdata)]))
    }

    #[test]
    fn test_put_get_respects_ttl_and_type() {
        let cache = Cache::default();
        let cached = response(rand::random_range(1..=u32::MAX));
        cache.put(name(0), RecordType::A, &cached);
        assert_eq!(cache.get(&name(0), RecordType::A), Some(cached));
        assert_eq!(cache.get(&name(0), RecordType::AAAA), None);
        assert_eq!(cache.get(&name(1), RecordType::A), None);

        cache.put(name(1), RecordType::A, &response(0));
        assert_eq!(cache.get(&name(1), RecordType::A), None);
    }

    #[test]
    fn test_eviction_keeps_size_bounded_and_drops_soonest_expiry() {
        let cache = Cache::default();
        let short_lived = rand::random_range(0..MAX_ENTRIES);
        for i in 0..MAX_ENTRIES {
            let ttl = if i == short_lived { 1 } else { 30 };
            cache.put(name(i), RecordType::A, &response(ttl));
        }
        cache.put(name(MAX_ENTRIES), RecordType::A, &response(30));

        assert_eq!(cache.entries.lock().unwrap().len(), MAX_ENTRIES);
        assert!(cache.get(&name(short_lived), RecordType::A).is_none());
        assert!(cache.get(&name(MAX_ENTRIES), RecordType::A).is_some());
    }
}
