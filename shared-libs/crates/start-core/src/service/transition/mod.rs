use futures::FutureExt;
use futures::future::BoxFuture;

use crate::db::model::Database;
use crate::prelude::*;
use crate::service::ServiceActorSeed;

pub mod backup;

/// Observed Stopped does not establish runtime Stop completion.
pub(super) async fn wait_stopped(
    mut state: tokio::sync::watch::Receiver<super::persistent_container::ServiceState>,
    mut status: patch_db::TypedDbWatch<crate::status::StatusInfo>,
) -> Result<(), Error> {
    loop {
        let status_info = status.peek_and_mark_seen()?.de()?;
        {
            let state = state.borrow_and_update();
            if let Some(error) = state.retirement_error() {
                return Err(error);
            }
            if !state.needs_stop(&status_info) {
                return Ok(());
            }
        }
        tokio::select! {
            result = state.changed() => { result.with_kind(ErrorKind::Cancelled)?; }
            result = status.changed() => { result?; }
        }
    }
}

/// Continuation admission and recovery claims serialize through the database.
async fn admit_continuation(
    db: &TypedPatchDb<Database>,
    id: &crate::PackageId,
    forcing_stop: &std::sync::atomic::AtomicBool,
    mut state: tokio::sync::watch::Receiver<super::persistent_container::ServiceState>,
) -> Result<(), Error> {
    loop {
        state.borrow_and_update();
        let admitted = db
            .mutate(|db| {
                if forcing_stop.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(false);
                }
                db.as_public_mut()
                    .as_package_data_mut()
                    .as_idx_mut(id)
                    .or_not_found(id)?
                    .as_status_info_mut()
                    .as_force_stop_at_mut()
                    .ser(&None)?;
                Ok(true)
            })
            .await
            .result?;
        if admitted {
            return Ok(());
        }
        state.changed().await.with_kind(ErrorKind::Cancelled)?;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransitionKind {
    BackingUp,
    Starting,
    Stopping,
}

pub struct Transition<'a> {
    pub kind: TransitionKind,
    pub future: BoxFuture<'a, Result<(), Error>>,
}
impl<'a> ::std::fmt::Debug for Transition<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transition")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::persistent_container::ServiceState;
    use crate::status::StatusInfo;

    async fn admission_fixture() -> (tempfile::TempDir, TypedPatchDb<Database>, crate::PackageId) {
        let dir = tempfile::tempdir().unwrap();
        let db = patch_db::PatchDb::open(dir.path().join("db"))
            .await
            .unwrap();
        db.put(
            &patch_db::json_ptr::ROOT,
            &serde_json::json!({
                "public": { "packageData": { "service": { "statusInfo": StatusInfo {
                    force_stop_at: Some(chrono::Utc::now()),
                    ..Default::default()
                }}}}
            }),
        )
        .await
        .unwrap();
        (
            dir,
            TypedPatchDb::load_unchecked(db),
            "service".parse().unwrap(),
        )
    }

    #[tokio::test]
    async fn continuation_admission_revokes_the_shutdown_confirmation() {
        let (_dir, db, id) = admission_fixture().await;
        let deadline = db
            .peek()
            .await
            .as_public()
            .as_package_data()
            .as_idx(&id)
            .unwrap()
            .as_status_info()
            .de()
            .unwrap()
            .force_stop_at
            .unwrap();
        let forcing = std::sync::atomic::AtomicBool::new(false);
        let (_state, receiver) = tokio::sync::watch::channel(ServiceState::new());
        admit_continuation(&db, &id, &forcing, receiver)
            .await
            .unwrap();
        let status = db
            .peek()
            .await
            .as_public()
            .as_package_data()
            .as_idx(&id)
            .unwrap()
            .as_status_info()
            .de()
            .unwrap();
        assert!(super::super::force_stop::validate_request(&status, deadline, false).is_err());
        assert!(status.force_stop_at.is_none());
    }

    #[tokio::test]
    async fn fenced_continuation_waits_without_consuming_its_episode() {
        let (_dir, db, id) = admission_fixture().await;
        let forcing = std::sync::atomic::AtomicBool::new(true);
        let (state, receiver) = tokio::sync::watch::channel(ServiceState::new());
        let admission = admit_continuation(&db, &id, &forcing, receiver);
        tokio::pin!(admission);
        assert!(futures::poll!(&mut admission).is_pending());
        let deadline = db
            .peek()
            .await
            .as_public()
            .as_package_data()
            .as_idx(&id)
            .unwrap()
            .as_status_info()
            .de()
            .unwrap()
            .force_stop_at;
        assert!(deadline.is_some());
        forcing.store(false, std::sync::atomic::Ordering::SeqCst);
        state.send_modify(|_| {});
        admission.await.unwrap();
        let status = db
            .peek()
            .await
            .as_public()
            .as_package_data()
            .as_idx(&id)
            .unwrap()
            .as_status_info()
            .de()
            .unwrap();
        assert!(status.force_stop_at.is_none());
    }

    #[tokio::test]
    async fn stopped_wait_requires_observation_and_runtime_completion_in_either_order() {
        for runtime_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = patch_db::PatchDb::open(dir.path().join("db"))
                .await
                .unwrap();
            let mut status = StatusInfo {
                started: Some(chrono::Utc::now()),
                ..Default::default()
            };
            let path: patch_db::json_ptr::JsonPointer = "/status".parse().unwrap();
            db.put(
                &patch_db::json_ptr::ROOT,
                &serde_json::json!({ "status": status }),
            )
            .await
            .unwrap();
            let mut state = ServiceState::new();
            state.stop_rpc_result = None;
            let (state, receiver) = tokio::sync::watch::channel(state);
            let wait = wait_stopped(receiver, db.watch(path.clone()).await.typed::<StatusInfo>());
            tokio::pin!(wait);
            assert!(futures::poll!(&mut wait).is_pending());
            if runtime_first {
                state.send_modify(|state| state.stop_rpc_result = Some(Ok(())));
            } else {
                status.started = None;
                db.put(&path, &status).await.unwrap();
            }
            assert!(futures::poll!(&mut wait).is_pending());
            if runtime_first {
                status.started = None;
                db.put(&path, &status).await.unwrap();
            } else {
                state.send_modify(|state| state.stop_rpc_result = Some(Ok(())));
            }
            wait.await.unwrap();
        }
    }

    #[tokio::test]
    async fn stop_failure_fails_retirement_but_keeps_ordinary_shutdown_recoverable() {
        for quiescing in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = patch_db::PatchDb::open(dir.path().join("db"))
                .await
                .unwrap();
            let path: patch_db::json_ptr::JsonPointer = "/status".parse().unwrap();
            db.put(
                &patch_db::json_ptr::ROOT,
                &serde_json::json!({ "status": StatusInfo::default() }),
            )
            .await
            .unwrap();
            let mut state = ServiceState::new();
            state.quiescing = quiescing;
            state.stop_rpc_result = None;
            let (state, receiver) = tokio::sync::watch::channel(state);
            let wait = wait_stopped(receiver, db.watch(path).await.typed::<StatusInfo>());
            tokio::pin!(wait);
            assert!(futures::poll!(&mut wait).is_pending());
            state.send_modify(|state| {
                let error = Error::new(eyre!("runtime exited"), ErrorKind::Network);
                assert!(state.finish_stop(Err(error)).is_err());
            });
            if quiescing {
                assert_eq!(wait.await.unwrap_err().kind, ErrorKind::Network);
            } else {
                assert!(futures::poll!(&mut wait).is_pending());
                state.send_modify(|state| state.finish_stop(Ok(())).unwrap());
                wait.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn stopped_wait_accepts_a_never_started_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let db = patch_db::PatchDb::open(dir.path().join("db"))
            .await
            .unwrap();
        let path: patch_db::json_ptr::JsonPointer = "/status".parse().unwrap();
        db.put(
            &patch_db::json_ptr::ROOT,
            &serde_json::json!({ "status": StatusInfo::default() }),
        )
        .await
        .unwrap();
        let (_state, receiver) = tokio::sync::watch::channel(ServiceState::new());
        wait_stopped(receiver, db.watch(path).await.typed::<StatusInfo>())
            .await
            .unwrap();
    }
}

impl ServiceActorSeed {
    async fn admit_continuation(&self) -> Result<(), Error> {
        admit_continuation(
            &self.ctx.db,
            &self.id,
            &self.persistent_container.forcing_stop,
            self.persistent_container.state.subscribe(),
        )
        .await
    }

    pub fn start(&self) -> Transition<'_> {
        Transition {
            kind: TransitionKind::Starting,
            future: async {
                self.admit_continuation().await?;
                if !self.persistent_container.start().await? {
                    return Ok(());
                }
                let id = &self.id;
                self.ctx
                    .db
                    .mutate(|db| {
                        db.as_public_mut()
                            .as_package_data_mut()
                            .as_idx_mut(id)
                            .or_not_found(id)?
                            .as_status_info_mut()
                            .started()
                    })
                    .await
                    .result?;

                Ok(())
            }
            .boxed(),
        }
    }

    pub fn stop(&self) -> Transition<'_> {
        Transition {
            kind: TransitionKind::Stopping,
            future: async {
                self.persistent_container.stop().await?;
                let id = &self.id;
                self.ctx
                    .db
                    .mutate(|db| {
                        db.as_public_mut()
                            .as_package_data_mut()
                            .as_idx_mut(id)
                            .or_not_found(id)?
                            .as_status_info_mut()
                            .stopped()
                    })
                    .await
                    .result?;

                Ok(())
            }
            .boxed(),
        }
    }
}
