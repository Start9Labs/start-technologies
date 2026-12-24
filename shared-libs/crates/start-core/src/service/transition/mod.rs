use futures::FutureExt;
use futures::future::BoxFuture;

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
        if state.borrow_and_update().stop_rpc_completed && status_info.started.is_none() {
            return Ok(());
        }
        tokio::select! {
            result = state.changed() => { result.with_kind(ErrorKind::Cancelled)?; }
            result = status.changed() => { result?; }
        }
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
            state.stop_rpc_completed = false;
            let (state, receiver) = tokio::sync::watch::channel(state);
            let wait = wait_stopped(receiver, db.watch(path.clone()).await.typed::<StatusInfo>());
            tokio::pin!(wait);
            assert!(futures::poll!(&mut wait).is_pending());
            if runtime_first {
                state.send_modify(|state| state.stop_rpc_completed = true);
            } else {
                status.started = None;
                db.put(&path, &status).await.unwrap();
            }
            assert!(futures::poll!(&mut wait).is_pending());
            if runtime_first {
                status.started = None;
                db.put(&path, &status).await.unwrap();
            } else {
                state.send_modify(|state| state.stop_rpc_completed = true);
            }
            wait.await.unwrap();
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
    pub fn start(&self) -> Transition<'_> {
        Transition {
            kind: TransitionKind::Starting,
            future: async {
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
