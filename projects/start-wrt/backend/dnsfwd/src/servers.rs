use std::sync::Arc;
use std::time::SystemTime;

use rustls::ClientConfig;
use tokio::sync::Mutex;
use tracing::warn;

use crate::bind::BoundProvider;
use crate::config::{Config, ResolvFile, Server};
use crate::upstream::{tls_config, Error, Upstream};

/// The upstreams of one forwarder, fixed or re-read from a resolv.conf file.
pub enum Servers {
    Fixed(Arc<[Upstream]>),
    File {
        file: ResolvFile,
        provider: BoundProvider,
        tls: Arc<ClientConfig>,
        state: Mutex<FileState>,
    },
}

pub struct FileState {
    /// Modification time and length at the last read; the inner `None` is a missing file.
    stamp: Option<Option<(SystemTime, u64)>>,
    servers: Vec<Server>,
    upstreams: Arc<[Upstream]>,
}

impl Servers {
    pub fn new(config: &Config) -> Result<Self, Error> {
        let provider = BoundProvider::new(config.interface.clone());
        let tls = tls_config()?;
        Ok(match &config.resolv_file {
            None => Self::Fixed(upstreams(&config.servers, &provider, &tls)?),
            Some(file) => Self::File {
                file: file.clone(),
                provider,
                tls,
                state: Mutex::new(FileState {
                    stamp: None,
                    servers: Vec::new(),
                    upstreams: Arc::new([]),
                }),
            },
        })
    }

    /// The upstreams to ask, and whether they differ from the previous call's.
    pub async fn current(&self) -> (Arc<[Upstream]>, bool) {
        match self {
            Self::Fixed(upstreams) => (upstreams.clone(), false),
            Self::File {
                file,
                provider,
                tls,
                state,
            } => state.lock().await.refresh(file, provider, tls),
        }
    }

    /// The upstreams from the last call to `current`, without re-reading the file.
    pub async fn last(&self) -> Arc<[Upstream]> {
        match self {
            Self::Fixed(upstreams) => upstreams.clone(),
            Self::File { state, .. } => state.lock().await.upstreams.clone(),
        }
    }
}

impl FileState {
    fn refresh(
        &mut self,
        file: &ResolvFile,
        provider: &BoundProvider,
        tls: &Arc<ClientConfig>,
    ) -> (Arc<[Upstream]>, bool) {
        let stamp = std::fs::metadata(&file.path).ok().map(|meta| {
            (
                meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                meta.len(),
            )
        });
        if self.stamp == Some(stamp) {
            return (self.upstreams.clone(), false);
        }
        self.stamp = Some(stamp);
        let servers = match std::fs::read_to_string(&file.path) {
            Ok(text) => file.servers(&text),
            Err(e) => {
                warn!(path = %file.path.display(), "resolv file unreadable: {e}");
                Vec::new()
            }
        };
        let addresses =
            |servers: &[Server]| -> Vec<_> { servers.iter().map(Server::socket_addr).collect() };
        if addresses(&servers) == addresses(&self.servers) {
            return (self.upstreams.clone(), false);
        }
        self.upstreams = upstreams(&servers, provider, tls).unwrap_or_else(|e| {
            warn!(path = %file.path.display(), "resolv file servers unusable: {e}");
            Arc::new([])
        });
        self.servers = servers;
        (self.upstreams.clone(), true)
    }
}

fn upstreams(
    servers: &[Server],
    provider: &BoundProvider,
    tls: &Arc<ClientConfig>,
) -> Result<Arc<[Upstream]>, Error> {
    servers
        .iter()
        .map(|server| Upstream::new(server.clone(), provider.clone(), tls.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::config::Method;

    fn file_servers(path: &std::path::Path) -> Servers {
        Servers::new(&Config {
            listen: "127.0.0.1:5300".parse().unwrap(),
            interface: None,
            method: Method::InOrder,
            dnssec: crate::config::Dnssec::Off,
            servers: Vec::new(),
            resolv_file: Some(ResolvFile {
                path: path.to_owned(),
                timeout_ms: 1000,
            }),
        })
        .unwrap()
    }

    async fn current(servers: &Servers) -> (Vec<String>, bool) {
        let (upstreams, changed) = servers.current().await;
        let addresses = upstreams
            .iter()
            .map(|u| u.server.socket_addr().to_string())
            .collect();
        (addresses, changed)
    }

    #[tokio::test]
    async fn follows_the_resolv_file_and_reports_each_change_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf.auto");
        let servers = file_servers(&path);
        let write = |text: &str| {
            std::fs::write(&path, text).unwrap();
            // Distinct modification times for back-to-back writes.
            std::thread::sleep(Duration::from_millis(10));
        };

        assert_eq!(current(&servers).await, (vec![], false));
        write("# Interface wan\nnameserver 192.0.2.1\n");
        assert_eq!(current(&servers).await, (vec!["192.0.2.1:53".into()], true));
        assert_eq!(
            current(&servers).await,
            (vec!["192.0.2.1:53".into()], false)
        );
        write("# Interface wan6\nnameserver 192.0.2.1\n");
        assert_eq!(
            current(&servers).await,
            (vec!["192.0.2.1:53".into()], false)
        );
        write("nameserver 192.0.2.2\n");
        assert_eq!(current(&servers).await, (vec!["192.0.2.2:53".into()], true));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(current(&servers).await, (vec![], true));
        assert_eq!(current(&servers).await, (vec![], false));
    }

    #[tokio::test]
    async fn a_forwarder_without_isp_servers_answers_servfail() {
        use hickory_net::proto::op::{Message, MessageType, OpCode, Query, ResponseCode};
        use hickory_net::proto::rr::{Name, RecordType};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf.auto");
        std::fs::write(&path, "# Interface wan\n").unwrap();
        let forwarder = crate::Forwarder::new(&Config {
            listen: "127.0.0.1:5300".parse().unwrap(),
            interface: None,
            method: Method::InOrder,
            dnssec: crate::config::Dnssec::Off,
            servers: Vec::new(),
            resolv_file: Some(ResolvFile {
                path,
                timeout_ms: 1000,
            }),
        })
        .unwrap();
        let mut query = Message::new(7, MessageType::Query, OpCode::Query);
        query.add_query(Query::query(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
        ));

        let reply = forwarder
            .answer(&query.to_vec().unwrap(), true)
            .await
            .unwrap();

        assert_eq!(
            Message::from_vec(&reply).unwrap().metadata.response_code,
            ResponseCode::ServFail
        );
    }
}
