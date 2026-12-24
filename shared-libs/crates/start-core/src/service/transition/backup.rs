use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use tokio::sync::oneshot;

use crate::disk::mount::filesystem::ReadWrite;
use crate::disk::mount::guard::GenericMountGuard;
use crate::prelude::*;
use crate::progress::PhaseProgressTrackerHandle;
use crate::rpc_continuations::Guid;
use crate::service::action::GetActionInput;
use crate::service::start_stop::StartStop;
use crate::service::transition::{Transition, TransitionKind};
use crate::service::{ProcedureName, ServiceActor, ServiceActorSeed};
use crate::status::DesiredStatus;
use crate::util::actor::background::BackgroundJobQueue;
use crate::util::actor::{ConflictBuilder, Handler};
use crate::util::serde::NoOutput;
use crate::util::sync::SyncMutex;

impl ServiceActorSeed {
    async fn leave_backing_up(&self) -> Result<(), Error> {
        let id = &self.id;
        self.ctx
            .db
            .mutate(|db| {
                db.as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(id)
                    .or_not_found(id)?
                    .as_status_info_mut()
                    .as_desired_mut()
                    .map_mutate(|s| {
                        Ok(match s {
                            DesiredStatus::BackingUp {
                                on_complete: StartStop::Start,
                            } => DesiredStatus::Running,
                            DesiredStatus::BackingUp {
                                on_complete: StartStop::Stop,
                            } => DesiredStatus::Stopped,
                            x => x,
                        })
                    })?;
                Ok(())
            })
            .await
            .result
    }

    pub fn backup(&self) -> Transition<'_> {
        Transition {
            kind: TransitionKind::BackingUp,
            future: async {
                self.admit_continuation().await?;
                if let Some(backup) = self.backup.replace(None) {
                    let _ = backup.started.send(());
                    let result = self.create_backup(backup.id, backup.path).await;
                    let result = self.leave_backing_up().await.and(result);
                    let _ = backup.result.send(result);
                    Ok(())
                } else {
                    self.leave_backing_up().await?;
                    Err(Error::new(
                        eyre!("{}", t!("service.transition.backup.no-backup-to-resume")),
                        ErrorKind::Cancelled,
                    ))
                }
            }
            .boxed(),
        }
    }

    async fn create_backup(&self, id: Guid, path: PathBuf) -> Result<(), Error> {
        if self.persistent_container.s9pk.as_manifest().shared_volumes {
            crate::service::Service::isolated_backup(self, id, path).await
        } else {
            let guard = self
                .persistent_container
                .mount_backup(path, ReadWrite)
                .await?;
            self.persistent_container
                .execute::<NoOutput>(id, ProcedureName::CreateBackup, Value::Null, None)
                .await?;
            guard.unmount(true).await
        }
    }
}

/// Pending work owns no runtime; replacement retains the original result channel.
pub(in crate::service) struct PendingBackup {
    id: Guid,
    path: PathBuf,
    started: oneshot::Sender<()>,
    result: oneshot::Sender<Result<(), Error>>,
}

/// Dispatch and completion signals survive replacement without retaining a runtime.
pub(in crate::service) struct BackupResponse {
    /// Ends recoverable shutdown when the actor admits the backup procedure.
    pub started: oneshot::Receiver<()>,
    pub result: BoxFuture<'static, Result<(), Error>>,
}

impl PendingBackup {
    fn new(id: Guid, path: PathBuf) -> (Self, BackupResponse) {
        let (started, dispatched) = oneshot::channel();
        let (result, response) = oneshot::channel();
        (
            Self {
                id,
                path,
                started,
                result,
            },
            BackupResponse {
                started: dispatched,
                result: async move { response.await.with_kind(ErrorKind::Cancelled)? }.boxed(),
            },
        )
    }
}

/// Retains the backup mount and progress until archive and procedure completion.
pub(in crate::service) async fn finish_backup(
    _guard: impl GenericMountGuard,
    archive: impl Future<Output = Result<(), Error>>,
    backup: impl Future<Output = Result<(), Error>>,
    phase: Arc<SyncMutex<Option<PhaseProgressTrackerHandle>>>,
) -> Result<(), Error> {
    let archive = archive.await;
    let backup = backup.await;
    if let Some(mut phase) = phase.replace(None) {
        phase.complete();
    }
    backup?;
    archive
}

pub(in crate::service) struct Backup {
    pub path: PathBuf,
    pub progress: PhaseProgressTrackerHandle,
}
impl Handler<Backup> for ServiceActor {
    type Response = Result<BackupResponse, Error>;
    fn conflicts_with(_: &Backup) -> ConflictBuilder<Self> {
        ConflictBuilder::everything().except::<GetActionInput>()
    }
    async fn handle(
        &mut self,
        id: Guid,
        Backup { path, progress }: Backup,
        _: &BackgroundJobQueue,
    ) -> Self::Response {
        self.0.backup_phase.replace(Some(progress));
        let (request, response) = PendingBackup::new(id, path);
        self.0.backup.replace(Some(request));
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[derive(Debug)]
    struct BackupMount(Arc<AtomicBool>);

    impl GenericMountGuard for BackupMount {
        fn path(&self) -> &std::path::Path {
            std::path::Path::new("/backup")
        }

        async fn unmount(self) -> Result<(), Error> {
            Ok(())
        }
    }

    impl Drop for BackupMount {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn backup_mount_and_progress_wait_for_archive_and_procedure() {
        for archive_first in [false, true] {
            for archive_fails in [false, true] {
                for backup_fails in [false, true] {
                    let tracker = crate::progress::FullProgressTracker::new();
                    let phase = Arc::new(SyncMutex::new(Some(
                        tracker.add_phase("backup".into(), None),
                    )));
                    let released = Arc::new(AtomicBool::new(false));
                    let (archive, archived) = oneshot::channel();
                    let (backup, completed) = oneshot::channel();
                    let completion = finish_backup(
                        BackupMount(released.clone()),
                        async move { archived.await.unwrap() },
                        async move { completed.await.unwrap() },
                        phase.clone(),
                    );
                    tokio::pin!(completion);
                    assert!(futures::poll!(&mut completion).is_pending());
                    let archive_result = if archive_fails {
                        Err(Error::new(eyre!("archive failed"), ErrorKind::Filesystem))
                    } else {
                        Ok(())
                    };
                    let backup_result = if backup_fails {
                        Err(Error::new(eyre!("procedure failed"), ErrorKind::Cancelled))
                    } else {
                        Ok(())
                    };
                    if archive_first {
                        archive.send(archive_result).unwrap();
                        assert!(futures::poll!(&mut completion).is_pending());
                        assert!(!released.load(Ordering::SeqCst));
                        assert!(phase.peek(Option::is_some));
                        backup.send(backup_result).unwrap();
                    } else {
                        backup.send(backup_result).unwrap();
                        assert!(futures::poll!(&mut completion).is_pending());
                        assert!(!released.load(Ordering::SeqCst));
                        assert!(phase.peek(Option::is_some));
                        archive.send(archive_result).unwrap();
                    }
                    assert!(!tracker.snapshot().phases[0].progress.is_complete());
                    let result = completion.await;
                    match (backup_fails, archive_fails) {
                        (true, _) => assert_eq!(result.unwrap_err().kind, ErrorKind::Cancelled),
                        (false, true) => {
                            assert_eq!(result.unwrap_err().kind, ErrorKind::Filesystem)
                        }
                        (false, false) => result.unwrap(),
                    }
                    assert!(released.load(Ordering::SeqCst));
                    assert!(phase.peek(Option::is_none));
                    assert!(tracker.snapshot().phases[0].progress.is_complete());
                }
            }
        }
    }

    #[tokio::test]
    async fn pending_backup_transfers_the_original_result_channel() {
        for fails in [false, true] {
            let id = Guid::new();
            let path = PathBuf::from("backup/data");
            let (request, mut response) = PendingBackup::new(id.clone(), path.clone());
            let outgoing = SyncMutex::new(Some(request));
            assert!(futures::poll!(&mut response.result).is_pending());
            assert!(futures::poll!(&mut response.started).is_pending());
            let replacement = SyncMutex::new(outgoing.replace(None));
            assert!(outgoing.replace(None).is_none());
            drop(outgoing);
            let request = replacement.replace(None).unwrap();
            assert_eq!(request.id, id);
            assert_eq!(request.path, path);
            assert!(futures::poll!(&mut response.result).is_pending());
            request.started.send(()).unwrap();
            response.started.await.unwrap();
            let result = if fails {
                Err(Error::new(eyre!("backup failed"), ErrorKind::Filesystem))
            } else {
                Ok(())
            };
            request.result.send(result).unwrap();
            let result = response.result.await;
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Filesystem);
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn dispatch_remains_observable_after_backup_completes() {
        let (request, response) = PendingBackup::new(Guid::new(), PathBuf::new());
        request.started.send(()).unwrap();
        request.result.send(Ok(())).unwrap();
        response.started.await.unwrap();
        response.result.await.unwrap();
    }

    #[tokio::test]
    async fn losing_pending_backup_reports_cancellation() {
        let (request, response) = PendingBackup::new(Guid::new(), PathBuf::new());
        drop(request);
        assert!(response.started.await.is_err());
        assert_eq!(
            response.result.await.unwrap_err().kind,
            ErrorKind::Cancelled
        );
    }
}
