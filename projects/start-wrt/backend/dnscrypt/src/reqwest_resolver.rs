//! `reqwest` support: [`Client`] implements [`reqwest::dns::Resolve`], so it
//! can be passed straight to `reqwest::ClientBuilder::dns_resolver`.

use std::net::SocketAddr;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};

use crate::Client;

impl Resolve for Client {
    fn resolve(&self, name: Name) -> Resolving {
        let client = self.clone();
        Box::pin(async move {
            let ips = client.lookup(name.as_str()).await?;
            let addrs: Addrs = Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use crate::testutil::{Behavior, MockServer};

    #[tokio::test]
    async fn test_resolve_yields_lookup_addresses() {
        let mock = MockServer::spawn(Behavior::default()).await;
        let client = Client::new(vec![mock.resolver.clone()]);

        let name = Name::from_str(&mock.domain).unwrap();
        let addrs: Vec<SocketAddr> = client.resolve(name).await.unwrap().collect();
        let expected: Vec<SocketAddr> = mock.ips.iter().map(|&ip| SocketAddr::new(ip, 0)).collect();
        assert_eq!(addrs, expected);

        let missing = Name::from_str(&format!("nx.{}", mock.domain)).unwrap();
        assert!(client.resolve(missing).await.is_err());
    }
}
