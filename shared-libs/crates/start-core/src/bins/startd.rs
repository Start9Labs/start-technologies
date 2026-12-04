use std::cmp::max;
use std::ffi::OsString;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use color_eyre::eyre::eyre;
use futures::{FutureExt, TryFutureExt};
use rust_i18n::t;
use tokio::signal::unix::signal;
use tracing::instrument;

use crate::context::config::ServerConfig;
use crate::context::rpc::InitRpcContextPhases;
use crate::context::{DiagnosticContext, InitContext, RpcContext};
use crate::net::dns::DnsController;
use crate::net::gateway::WildcardListener;
use crate::net::static_server::refresher;
use crate::net::web_server::{Acceptor, WebServer};
use crate::prelude::*;
use crate::shutdown::Shutdown;
use crate::system::launch_metrics_task;
use crate::util::future::NonDetachingJoinHandle;
use crate::util::io::append_file;
use crate::util::logger::LOGGER;

#[instrument(skip_all)]
async fn inner_main(
    server: &mut WebServer<WildcardListener>,
    dns: &Arc<DnsController>,
    config: &ServerConfig,
) -> Result<Option<Shutdown>, Error> {
    let rpc_ctx = if !tokio::fs::metadata("/run/startos/initialized")
        .await
        .is_ok()
    {
        LOGGER.set_logfile(Some(
            append_file("/run/startos/init.log").await?.into_std().await,
        ));
        let (ctx, handle) = match super::start_init::main(server, dns.clone(), &config).await? {
            Err(s) => return Ok(Some(s)),
            Ok(ctx) => ctx,
        };
        tokio::fs::write("/run/startos/initialized", "").await?;

        server.serve_ui_for(ctx.clone());
        LOGGER.set_logfile(None);
        handle.complete();

        ctx
    } else {
        let init_ctx = InitContext::init(
            config,
            dns.clone(),
            crate::context::startup::startup_identity().await?,
        )
        .await?;
        let handle = init_ctx.progress.clone();
        let rpc_ctx_phases = InitRpcContextPhases::new(&handle);
        server.serve_ui_for(init_ctx.clone());

        let result = async {
            RpcContext::init(
                &server.acceptor_setter(),
                dns.clone(),
                config,
                InternedString::intern(
                    tokio::fs::read_to_string("/media/startos/config/disk.guid")
                        .await?
                        .trim(),
                ),
                None,
                rpc_ctx_phases,
            )
            .await
        }
        .await;
        init_ctx
            .complete_and_retire(result.as_ref().map(|_| ()).map_err(Error::clone_output))
            .await;
        let ctx = result?;

        // The reboot-needed marker survives daemon restart.
        ctx.db
            .mutate(|db| {
                let status = db.as_public_mut().as_server_info_mut().as_status_info_mut();
                status.as_backup_progress_mut().ser(&None)?;
                status.as_update_progress_mut().ser(&None)?;
                status.as_deferred_power_action_mut().ser(&None)?;
                status.as_shutting_down_mut().ser(&false)?;
                status.as_restarting_mut().ser(&false)?;
                let mut conversions = status.de()?.backup_conversions;
                crate::backup::target::conversion::interrupt_running(&mut conversions);
                status.as_backup_conversions_mut().ser(&conversions)
            })
            .await
            .result?;

        server.serve_ui_for(ctx.clone());

        ctx
    };

    let (rpc_ctx, shutdown) = async {
        crate::hostname::sync_hostname(&rpc_ctx.account.peek(|a| a.hostname.clone())).await?;

        let mut shutdown_recv = rpc_ctx.shutdown.subscribe();

        let shutdown_send = rpc_ctx.shutdown.clone();
        let sig_handler = NonDetachingJoinHandle::from(tokio::spawn(async move {
            use tokio::signal::unix::SignalKind;
            futures::future::select_all(
                [
                    SignalKind::interrupt(),
                    SignalKind::quit(),
                    SignalKind::terminate(),
                ]
                .iter()
                .map(|s| {
                    async move {
                        signal(*s)
                            .unwrap_or_else(|_| panic!("register {:?} handler", s))
                            .recv()
                            .await
                    }
                    .boxed()
                }),
            )
            .await;
            shutdown_send
                .send(None)
                .map_err(|_| ())
                .expect("send shutdown signal");
        }));

        let deferred_power_ctx = rpc_ctx.clone();
        let _deferred_power = NonDetachingJoinHandle::from(tokio::spawn(
            crate::shutdown::run_deferred_power_actions(deferred_power_ctx),
        ));
        #[cfg(target_os = "linux")]
        let _power_key = NonDetachingJoinHandle::from(tokio::spawn(
            crate::power_key::watch_power_key(rpc_ctx.clone()),
        ));

        let metrics_ctx = rpc_ctx.clone();
        let metrics_task = tokio::spawn(async move {
            launch_metrics_task(&metrics_ctx.metrics_cache, &metrics_ctx.db, || {
                metrics_ctx.shutdown.subscribe()
            })
            .await
        });

        metrics_task
            .map_err(|e| {
                Error::new(
                    eyre!("{}", e).wrap_err(t!("bins.startd.metrics-daemon-panicked").to_string()),
                    ErrorKind::Unknown,
                )
            })
            .map_ok(|_| tracing::debug!("{}", t!("bins.startd.metrics-daemon-shutdown")))
            .await?;

        let shutdown = shutdown_recv
            .recv()
            .await
            .with_kind(crate::ErrorKind::Unknown)?;

        drop(sig_handler);

        Ok::<_, Error>((rpc_ctx, shutdown))
    }
    .await?;
    rpc_ctx.shutdown().await;

    Ok(shutdown)
}

pub fn main(args: impl IntoIterator<Item = OsString>) {
    LOGGER.enable();

    let config = ServerConfig::parse_from(args).load().unwrap();

    let res = {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(max(1, num_cpus::get()))
            .enable_all()
            .build()
            .expect(&t!("bins.startd.failed-to-initialize-runtime"));
        let res = rt.block_on(async {
            // Periodically wake a worker thread from a non-tokio OS thread to
            // prevent tokio I/O driver starvation (all workers parked on
            // condvar with no driver).  See tokio-rs/tokio#4730.
            let rt_handle = tokio::runtime::Handle::current();
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(30));
                    rt_handle.spawn(async {});
                }
            });

            crate::net::isolation::nft_ensure_isolation().await?;
            let listener = WildcardListener::new(80)?;
            let dns = Arc::new(DnsController::new(listener.subscribe()));
            let mut server = WebServer::new(Acceptor::new(listener), refresher());
            match inner_main(&mut server, &dns, &config).await {
                Ok(a) => {
                    server.shutdown().await;
                    Ok(a)
                }
                Err(e) => {
                    async {
                        tracing::error!("{e}");
                        tracing::debug!("{e:?}");
                        let ctx = DiagnosticContext::init(
                            &config,
                            if tokio::fs::metadata("/media/startos/config/disk.guid")
                                .await
                                .is_ok()
                            {
                                Some(InternedString::intern(
                                    tokio::fs::read_to_string("/media/startos/config/disk.guid")
                                        .await?
                                        .trim(),
                                ))
                            } else {
                                None
                            },
                            e,
                            dns.clone(),
                            crate::context::startup::diagnostic_identity().await,
                        )
                        .await?;

                        server.serve_ui_for(ctx.clone());

                        let mut shutdown = ctx.shutdown.subscribe();

                        let shutdown =
                            shutdown.recv().await.with_kind(crate::ErrorKind::Unknown)?;

                        server.shutdown().await;

                        Ok::<_, Error>(Some(shutdown))
                    }
                    .await
                }
            }
        });
        rt.shutdown_timeout(Duration::from_millis(100));
        res
    };

    match res {
        Ok(None) => (),
        Ok(Some(s)) => s.execute(),
        Err(e) => {
            eprintln!("{}", e.source);
            tracing::debug!("{:?}", e.source);
            drop(e.source);
            std::process::exit(e.kind as i32)
        }
    }
}
