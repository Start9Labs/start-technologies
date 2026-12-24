use std::path::PathBuf;

use futures::FutureExt;
use futures::future::BoxFuture;
use tokio::sync::oneshot;

use crate::disk::mount::filesystem::ReadWrite;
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
                if let Some(backup) = self.backup.replace(None) {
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
    result: oneshot::Sender<Result<(), Error>>,
}

impl PendingBackup {
    fn new(id: Guid, path: PathBuf) -> (Self, BoxFuture<'static, Result<(), Error>>) {
        let (result, response) = oneshot::channel();
        (
            Self { id, path, result },
            async move { response.await.with_kind(ErrorKind::Cancelled)? }.boxed(),
        )
    }
}

pub(in crate::service) struct Backup {
    pub path: PathBuf,
    pub progress: PhaseProgressTrackerHandle,
}
impl Handler<Backup> for ServiceActor {
    type Response = Result<BoxFuture<'static, Result<(), Error>>, Error>;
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
    use super::*;
    use crate::util::sync::SyncMutex;

    #[tokio::test]
    async fn pending_backup_transfers_the_original_result_channel() {
        for fails in [false, true] {
            let id = Guid::new();
            let path = PathBuf::from("backup/data");
            let (request, mut response) = PendingBackup::new(id.clone(), path.clone());
            let outgoing = SyncMutex::new(Some(request));
            assert!(futures::poll!(&mut response).is_pending());
            let replacement = SyncMutex::new(outgoing.replace(None));
            assert!(outgoing.replace(None).is_none());
            drop(outgoing);
            let request = replacement.replace(None).unwrap();
            assert_eq!(request.id, id);
            assert_eq!(request.path, path);
            assert!(futures::poll!(&mut response).is_pending());
            let result = if fails {
                Err(Error::new(eyre!("backup failed"), ErrorKind::Filesystem))
            } else {
                Ok(())
            };
            request.result.send(result).unwrap();
            let result = response.await;
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::Filesystem);
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn losing_pending_backup_reports_cancellation() {
        let (request, response) = PendingBackup::new(Guid::new(), PathBuf::new());
        drop(request);
        assert_eq!(response.await.unwrap_err().kind, ErrorKind::Cancelled);
    }
}
