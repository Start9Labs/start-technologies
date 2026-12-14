use std::collections::VecDeque;
use std::sync::Arc;

use futures::future::{join_all, BoxFuture};
use futures::{Future, FutureExt, Stream, StreamExt};
use imbl_value::{InternedString, Value};
use yajrc::{RpcError, RpcMethod};

use crate::util::{invalid_request, JobRunner};
use crate::{AnyHandler, Empty, HandleAny, HandleAnyArgs, ParentHandler};

pub type GenericRpcMethod = yajrc::GenericRpcMethod<InternedString, Value, Value>;
pub type RpcRequest = yajrc::RpcRequest<GenericRpcMethod>;
pub type SingleOrBatchRpcRequest = yajrc::SingleOrBatchRpcRequest<GenericRpcMethod>;

pub mod http;
#[cfg(feature = "mcp")]
pub mod mcp;
pub mod requests;
mod response;
mod rpcstream;
pub mod socket;
#[cfg(feature = "websocket")]
pub mod websocket;
#[cfg(feature = "websocket")]
mod websocket_upgrade;
#[cfg(feature = "websocket")]
mod write_stall;

pub use http::*;
pub use response::RpcResponse;
pub use rpcstream::{RpcStream, RpcStreamResponse, RPCSTREAM_CANCELLED_ERROR, RPCSTREAM_VERSION};
pub use socket::*;
#[cfg(feature = "websocket")]
pub use websocket::*;
#[cfg(feature = "websocket")]
pub use websocket_upgrade::{RpcWebSocketUpgrade, WebSocketConfig};
#[cfg(feature = "websocket")]
pub use write_stall::WriteStallTimeout;

pub struct Server<Context: crate::Context> {
    pub(crate) make_ctx:
        Arc<dyn Fn() -> BoxFuture<'static, Result<Context, RpcError>> + Send + Sync>,
    pub(crate) root_handler: Arc<AnyHandler<Context, Empty, ParentHandler<Context>>>,
}
impl<Context: crate::Context> Clone for Server<Context> {
    fn clone(&self) -> Self {
        Self {
            make_ctx: self.make_ctx.clone(),
            root_handler: self.root_handler.clone(),
        }
    }
}
impl<Context: crate::Context> Server<Context> {
    pub fn new<
        MakeCtx: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Context, RpcError>> + Send + 'static,
    >(
        make_ctx: MakeCtx,
        root_handler: ParentHandler<Context>,
    ) -> Self {
        Server {
            make_ctx: Arc::new(move || make_ctx().boxed()),
            root_handler: Arc::new(AnyHandler::new(root_handler)),
        }
    }

    pub fn handle_command(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + 'static + use<Context> {
        self.handle_command_with_stream(method, params, None)
    }

    fn handle_command_with_stream(
        &self,
        method: &str,
        params: Value,
        rpc_stream: Option<RpcStream>,
    ) -> impl Future<Output = Result<Value, RpcError>> + Send + 'static + use<Context> {
        let (make_ctx, root_handler, method) = (
            self.make_ctx.clone(),
            self.root_handler.clone(),
            self.root_handler.method_from_dots(method.as_ref()),
        );

        async move {
            root_handler
                .handle_async(HandleAnyArgs {
                    context: make_ctx().await?,
                    parent_method: VecDeque::new(),
                    method: method.ok_or_else(|| yajrc::METHOD_NOT_FOUND_ERROR)?,
                    params,
                    inherited: crate::Empty {},
                    rpc_stream,
                })
                .await
        }
    }

    fn handle_single_request(
        &self,
        req: RpcRequest,
    ) -> impl Future<Output = RpcResponse> + Send + 'static {
        self.handle_single_request_with_stream(req, None)
    }

    fn handle_single_request_with_stream(
        &self,
        RpcRequest { id, method, params }: RpcRequest,
        rpc_stream: Option<RpcStream>,
    ) -> impl Future<Output = RpcResponse> + Send + 'static {
        let handle = self.handle_command_with_stream(method.as_str(), params, rpc_stream);
        async move { RpcResponse::new(id, handle.await) }
    }

    pub fn handle(
        &self,
        request: Result<Value, RpcError>,
    ) -> BoxFuture<'static, Result<Value, imbl_value::Error>> {
        match request.and_then(|request| {
            imbl_value::from_value::<SingleOrBatchRpcRequest>(request).map_err(invalid_request)
        }) {
            Ok(SingleOrBatchRpcRequest::Single(req)) => {
                let fut = self.handle_single_request(req);
                async { imbl_value::to_value(&fut.await) }.boxed()
            }
            Ok(SingleOrBatchRpcRequest::Batch(reqs)) => {
                let futs: Vec<_> = reqs
                    .into_iter()
                    .map(|req| self.handle_single_request(req))
                    .collect();
                async { imbl_value::to_value(&join_all(futs).await) }.boxed()
            }
            Err(e) => async { imbl_value::to_value(&RpcResponse::from(e)) }.boxed(),
        }
    }

    pub fn stream<'a>(
        &'a self,
        requests: impl Stream<Item = Result<Value, RpcError>> + Send + 'a,
    ) -> impl Stream<Item = Result<Value, imbl_value::Error>> + 'a {
        async_stream::try_stream! {
            let mut runner = JobRunner::new();
            let requests = requests.fuse().map(|req| self.handle(req));
            tokio::pin!(requests);

            while let Some(res) = runner.next_result(&mut requests).await.transpose()? {
                yield res;
            }
        }
    }
}
