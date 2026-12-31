use std::sync::Arc;

use hickory_net::h2::HttpsClientStream;
use hickory_net::proto::op::{DnsRequest, DnsRequestOptions, DnsResponse, Message};
use hickory_net::tcp::TcpClientStream;
use hickory_net::tls::{client_config, tls_exchange};
use hickory_net::udp::{UdpClientStream, MAX_RECEIVE_BUFFER_SIZE};
use hickory_net::xfer::{DnsExchange, FirstAnswer};
use hickory_net::{DnsHandle, NetError};
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio::sync::Mutex;

use crate::bind::BoundProvider;
use crate::config::{Server, Transport};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

type StreamExchange = Arc<DnsExchange<BoundProvider>>;

/// One configured server, with the connection that it reuses between queries.
pub struct Upstream {
    pub server: Server,
    provider: BoundProvider,
    tls: Arc<ClientConfig>,
    udp: Option<DnsExchange<BoundProvider>>,
    /// The lock covers connection setup, not DNS sends.
    stream: Mutex<Option<StreamExchange>>,
}

impl Upstream {
    pub fn new(server: Server, provider: BoundProvider, tls: Arc<ClientConfig>) -> Self {
        let udp = (server.transport == Transport::Plain).then(|| {
            UdpClientStream::builder(server.socket_addr(), provider.clone())
                .with_timeout(Some(server.timeout()))
                .with_max_retries(0)
                .exchange()
        });
        Self {
            server,
            provider,
            tls,
            udp,
            stream: Mutex::new(None),
        }
    }

    /// An upstream reply with its decoded metadata and original wire bytes.
    pub async fn exchange(&self, query: &Message) -> Result<DnsResponse, Error> {
        if let Some(udp) = &self.udp {
            let mut udp_query = query.clone();
            if let Some(edns) = &mut udp_query.edns {
                edns.set_max_payload(edns.max_payload().min(MAX_RECEIVE_BUFFER_SIZE as u16));
            }
            let answer = send(udp, udp_query).await?;
            if !answer.metadata.truncation {
                return Ok(answer);
            }
        }
        self.send_stream(query).await
    }

    async fn send_stream(&self, query: &Message) -> Result<DnsResponse, Error> {
        let (exchange, reused) = self.stream().await?;
        match self.send_on_stream(&exchange, query).await {
            Err(_) if reused => {
                let (exchange, _) = self.stream().await?;
                Ok(self.send_on_stream(&exchange, query).await?)
            }
            result => Ok(result?),
        }
    }

    async fn stream(&self) -> Result<(StreamExchange, bool), Error> {
        let mut current = self.stream.lock().await;
        if let Some(exchange) = current.as_ref() {
            return Ok((exchange.clone(), true));
        }
        let exchange = Arc::new(self.connect().await?);
        *current = Some(exchange.clone());
        Ok((exchange, false))
    }

    async fn send_on_stream(
        &self,
        exchange: &StreamExchange,
        query: &Message,
    ) -> Result<DnsResponse, NetError> {
        let result = send(exchange, query.clone()).await;
        if result.is_err() {
            let mut current = self.stream.lock().await;
            if current
                .as_ref()
                .is_some_and(|cached| Arc::ptr_eq(cached, exchange))
            {
                *current = None;
            }
        }
        result
    }

    async fn connect(&self) -> Result<DnsExchange<BoundProvider>, Error> {
        let addr = self.server.socket_addr();
        let timeout = self.server.timeout();
        let name = self.server.name.clone().unwrap_or_default();
        let provider = self.provider.clone();
        Ok(match self.server.transport {
            Transport::Plain => {
                TcpClientStream::exchange(addr, None, timeout, None, provider).await?
            }
            Transport::Tls => {
                let name = ServerName::try_from(name)?;
                tls_exchange(addr, name, (*self.tls).clone(), timeout, None, provider).await?
            }
            Transport::Https => {
                let mut builder = HttpsClientStream::builder(self.tls.clone(), provider);
                builder.request_timeout(timeout);
                builder
                    .exchange(addr, name.into(), self.server.path().into())
                    .await?
            }
        })
    }
}

pub fn tls_config() -> Result<Arc<ClientConfig>, rustls::Error> {
    Ok(Arc::new(client_config()?))
}

async fn send(
    exchange: &DnsExchange<BoundProvider>,
    query: Message,
) -> Result<DnsResponse, NetError> {
    let request = DnsRequest::new(query, DnsRequestOptions::default());
    exchange.send(request).first_answer().await
}
