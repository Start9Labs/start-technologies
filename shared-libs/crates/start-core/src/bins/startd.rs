use std::cmp::max;
use std::ffi::OsString;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use color_eyre::eyre::eyre;
use futures::{FutureExt, TryFutureExt};
use rust_i18n::t;
use tokio::signal::unix::signal;
use tracing::instrument;

use crate::MAIN_DB;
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

const DB_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

/// Keeps the volume export only once PatchDB confirms storage has closed.
async fn close_db_for_export(mut shutdown: Shutdown, db: &Path, timeout: Duration) -> Shutdown {
    if shutdown.disk_guid.is_none() {
        return shutdown;
    }
    match tokio::time::timeout(timeout, PatchDb::close_storage_at(db)).await {
        Ok(Ok(())) => return shutdown,
        Ok(Err(e)) => {
            tracing::error!("Skipping data volume export: cannot close database storage: {e}");
            tracing::debug!("{e:?}");
        }
        Err(_) => {
            tracing::error!("Skipping data volume export: database storage did not close in time")
        }
    }
    shutdown.disk_guid = None;
    shutdown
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
            let shutdown = match inner_main(&mut server, &dns, &config).await {
                Ok(a) => {
                    server.shutdown().await;
                    a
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
                    .await?
                }
            };
            Ok::<_, Error>(match shutdown {
                Some(shutdown) => {
                    Some(close_db_for_export(shutdown, Path::new(MAIN_DB), DB_CLOSE_TIMEOUT).await)
                }
                None => None,
            })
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use imbl_value::InternedString;
    use patch_db::PatchDb;

    use super::close_db_for_export;
    use crate::shutdown::Shutdown;

    #[cfg(target_os = "linux")]
    fn open_fds_for(path: &Path) -> Vec<PathBuf> {
        let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        std::fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| std::fs::read_link(entry.path()).ok())
            .filter(|target| *target == canonical)
            .collect()
    }

    #[cfg(not(target_os = "linux"))]
    fn open_fds_for(_path: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    fn requested(restart: bool) -> Shutdown {
        Shutdown {
            disk_guid: Some(InternedString::intern("test-disk-guid")),
            restart,
        }
    }

    #[test]
    fn closes_db_held_past_runtime_shutdown() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("embassy.db");
        let (held_tx, held_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();

        let shutdown = rt.block_on(async {
            let db = PatchDb::open(&db_path).await.unwrap();
            tokio::task::spawn_blocking(move || {
                let _held = db;
                let _ = held_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            held_rx.recv().unwrap();
            close_db_for_export(requested(true), &db_path, Duration::from_secs(5)).await
        });
        rt.shutdown_timeout(Duration::from_millis(100));

        let open_fds = open_fds_for(&db_path);
        let _ = release_tx.send(());
        assert!(
            open_fds.is_empty(),
            "startd still holds embassy.db open when export runs: {open_fds:?}"
        );
        assert_eq!(shutdown.disk_guid.as_deref(), Some("test-disk-guid"));
        assert!(shutdown.restart);
    }

    #[tokio::test]
    async fn unresolved_db_path_skips_export_and_keeps_power_action() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        std::fs::write(&file, []).unwrap();
        let db_path = file.join("embassy.db");
        let shutdown = close_db_for_export(requested(true), &db_path, Duration::from_secs(5)).await;
        assert!(shutdown.disk_guid.is_none());
        assert!(shutdown.restart);
    }

    #[test]
    fn stalled_db_close_skips_export_and_keeps_power_action() {
        for restart in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let db_path = dir.path().join("embassy.db");
            let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(3)
                .enable_all()
                .build()
                .unwrap();

            let shutdown = rt.block_on(async {
                let db = PatchDb::open(&db_path).await.unwrap();
                let channels = std::panic::AssertUnwindSafe((started_tx, release_rx));
                tokio::spawn(async move {
                    let _ = db
                        .apply_function(move |v| {
                            let std::panic::AssertUnwindSafe((started_tx, release_rx)) = channels;
                            let _ = started_tx.send(());
                            let _ = release_rx.recv_timeout(Duration::from_secs(5));
                            Ok::<_, patch_db::Error>((v, ()))
                        })
                        .await;
                });
                started_rx.recv().unwrap();
                close_db_for_export(requested(restart), &db_path, Duration::from_millis(50)).await
            });
            let _ = release_tx.send(());
            rt.shutdown_timeout(Duration::from_millis(100));

            assert_eq!(
                shutdown.disk_guid, None,
                "export must be skipped while the database stays open"
            );
            assert_eq!(shutdown.restart, restart);
        }
    }
}
