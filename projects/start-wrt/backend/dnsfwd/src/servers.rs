use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use rustls::ClientConfig;
use tracing::warn;

use crate::bind::BoundProvider;
use crate::cache::Cache;
use crate::config::{Config, ResolvFile, Server};
use crate::upstream::{tls_config, Error, Upstream};

/// The upstreams of one forwarder, fixed or re-read from a resolv.conf file.
pub enum Servers {
    Fixed(Arc<ServerSet>),
    File {
        file: ResolvFile,
        provider: BoundProvider,
        tls: Arc<ClientConfig>,
        state: Mutex<FileState>,
    },
}

/// In-flight replies can only populate the cache of their own upstream set.
#[derive(Default)]
pub struct ServerSet {
    pub upstreams: Vec<Upstream>,
    pub cache: Cache,
}

#[derive(Default)]
pub struct FileState {
    stamp: Option<Stamp>,
    servers: Vec<Server>,
    active: Arc<ServerSet>,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    modified: Option<SystemTime>,
    len: u64,
}

impl From<Metadata> for Stamp {
    fn from(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
            modified: meta.modified().ok(),
            len: meta.len(),
        }
    }
}

impl Servers {
    pub fn new(config: &Config) -> Result<Self, Error> {
        let provider = BoundProvider::new(config.interface.clone());
        let tls = tls_config()?;
        Ok(match &config.resolv_file {
            None => Self::Fixed(ServerSet::new(&config.servers, &provider, &tls)),
            Some(file) => Self::File {
                file: file.clone(),
                provider,
                tls,
                state: Mutex::default(),
            },
        })
    }

    /// A snapshot of the upstreams and their cache for one query.
    pub fn current(&self) -> Arc<ServerSet> {
        match self {
            Self::Fixed(servers) => servers.clone(),
            Self::File {
                file,
                provider,
                tls,
                state,
            } => state.lock().unwrap().refresh(file, provider, tls),
        }
    }
}

impl FileState {
    fn refresh(
        &mut self,
        file: &ResolvFile,
        provider: &BoundProvider,
        tls: &Arc<ClientConfig>,
    ) -> Arc<ServerSet> {
        let stamp = std::fs::metadata(&file.path).ok().map(Stamp::from);
        if self.stamp == stamp {
            return self.active.clone();
        }
        let mut servers = Vec::new();
        self.stamp = None;
        if let Some(stamp) = stamp {
            match std::fs::read_to_string(&file.path) {
                Ok(text) => {
                    self.stamp = Some(stamp);
                    servers = file.servers(&text);
                }
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => warn!(path = %file.path.display(), "resolv file unreadable: {e}"),
            }
        }
        if self.servers != servers {
            self.active = ServerSet::new(&servers, provider, tls);
            self.servers = servers;
        }
        self.active.clone()
    }
}

impl ServerSet {
    fn new(servers: &[Server], provider: &BoundProvider, tls: &Arc<ClientConfig>) -> Arc<Self> {
        let upstreams = servers
            .iter()
            .filter_map(|server| {
                let provider = provider.with_scope(server.scope.as_ref())?;
                Some(Upstream::new(server.clone(), provider, tls.clone()))
            })
            .collect();
        Arc::new(Self {
            upstreams,
            cache: Cache::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use hickory_net::proto::op::{DnsResponse, Message, MessageType, OpCode, Query, ResponseCode};
    use hickory_net::proto::rr::rdata::A;
    use hickory_net::proto::rr::{Name, RData, Record, RecordType};

    use super::*;
    use crate::config::{InterfaceName, Method};

    fn file_config(path: &Path, interface: Option<&str>) -> Config {
        Config {
            listen: "127.0.0.1:5300".parse().unwrap(),
            interface: interface.map(|name| InterfaceName::try_from(name.to_owned()).unwrap()),
            method: Method::InOrder,
            servers: Vec::new(),
            resolv_file: Some(ResolvFile {
                path: path.to_owned(),
                timeout_ms: 1000,
            }),
        }
    }

    fn query() -> Message {
        let mut query = Message::new(7, MessageType::Query, OpCode::Query);
        query.metadata.recursion_desired = true;
        query.add_query(Query::query(
            Name::from_ascii("example.com.").unwrap(),
            RecordType::A,
        ));
        query
    }

    #[tokio::test]
    async fn replacing_the_resolv_file_retires_its_cache() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf.auto");
        let servers = Servers::new(&file_config(&path, None)).unwrap();
        let replacement = dir.path().join("resolv.conf.auto.tmp");
        let write = |text: &str| {
            std::fs::write(&replacement, text).unwrap();
            if let Ok(meta) = std::fs::metadata(&path) {
                std::fs::OpenOptions::new()
                    .write(true)
                    .open(&replacement)
                    .unwrap()
                    .set_modified(meta.modified().unwrap())
                    .unwrap();
            }
            std::fs::rename(&replacement, &path).unwrap();
        };

        assert!(servers.current().upstreams.is_empty());
        write("# Interface wan\nnameserver 192.0.2.1\n");
        let old = servers.current();
        assert_eq!(
            old.upstreams[0].server.socket_addr().to_string(),
            "192.0.2.1:53"
        );
        write("# Interface wan\nnameserver 192.0.2.1\n");
        assert!(Arc::ptr_eq(&old, &servers.current()));
        write("# Interface wan\nnameserver 192.0.2.2\n");
        let current = servers.current();
        assert_eq!(
            current.upstreams[0].server.socket_addr().to_string(),
            "192.0.2.2:53"
        );

        let query = query();
        let mut answer = Message::response(query.metadata.id, OpCode::Query);
        answer.queries = query.queries.clone();
        answer.answers.push(Record::from_rdata(
            query.queries[0].name().clone(),
            300,
            RData::A(A("192.0.2.53".parse().unwrap())),
        ));
        old.cache
            .insert(&query, &DnsResponse::from_message(answer).unwrap());
        assert!(old.cache.get(&query).is_some());
        assert!(servers.current().cache.get(&query).is_none());

        std::fs::remove_file(&path).unwrap();
        assert!(servers.current().upstreams.is_empty());
    }

    #[tokio::test]
    async fn resolv_file_scopes_cannot_override_a_configured_device() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf.auto");
        std::fs::write(&path, "nameserver fe80::1%lan\nnameserver fe80::2%wan\n").unwrap();
        let servers = Servers::new(&file_config(&path, Some("wan"))).unwrap();
        let current = servers.current();
        assert_eq!(current.upstreams.len(), 1);
        assert_eq!(
            current.upstreams[0].server.socket_addr().to_string(),
            "[fe80::2]:53"
        );
    }

    #[tokio::test]
    async fn a_forwarder_without_isp_servers_answers_servfail() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resolv.conf.auto");
        std::fs::write(&path, "# Interface wan\n").unwrap();
        let forwarder = crate::Forwarder::new(&file_config(&path, None)).unwrap();
        let query = query();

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
