use std::sync::Arc;
use std::time::Duration;

use patch_db::TypedDbWatch;
use patch_db::json_ptr::JsonPointer;

use super::ServiceActorSeed;
use super::persistent_container::ServiceState;
use crate::PackageId;
use crate::db::model::package::PackageDataEntry;
use crate::prelude::*;
use crate::service::SYNC_RETRY_COOLDOWN_SECONDS;
use crate::service::transition::{Transition, TransitionKind};
use crate::status::{DesiredStatus, StatusInfo};
use crate::util::actor::Actor;
use crate::util::actor::background::BackgroundJobQueue;

#[derive(Clone)]
pub(super) struct ServiceActor(pub(super) Arc<ServiceActorSeed>);

impl Actor for ServiceActor {
    fn init(&mut self, jobs: &BackgroundJobQueue) {
        let seed = self.0.clone();
        let mut state = seed.persistent_container.state.subscribe();
        jobs.add_job(async move {
            if state.wait_for(|s| s.rt_initialized).await.is_err() {
                return;
            }
            let mut watch = seed
                .ctx
                .db
                .watch(service_watch_path(&seed.id))
                .await
                .typed::<PackageDataEntry>();
            let mut transition: Option<Transition> = None;

            loop {
                state.borrow_and_update();
                let res = service_actor_loop(&mut watch, &seed, &mut transition).await;
                let wait = async {
                    if let Err(e) = async {
                        res?;
                        tokio::select! {
                            result = watch.changed() => { result?; }
                            result = state.changed() => { result.with_kind(ErrorKind::Cancelled)?; }
                        }
                        Ok::<_, Error>(())
                    }
                    .await
                    {
                        tracing::error!(
                            "{}",
                            t!("service.service-actor.error-synchronizing-state", error = e)
                        );
                        tracing::debug!("{e:?}");
                        tracing::error!(
                            "{}",
                            t!(
                                "service.service-actor.retrying-in-seconds",
                                seconds = SYNC_RETRY_COOLDOWN_SECONDS
                            )
                        );
                        tokio::time::timeout(
                            Duration::from_secs(SYNC_RETRY_COOLDOWN_SECONDS),
                            async {
                                watch.changed().await.log_err();
                            },
                        )
                        .await
                        .ok();
                    }
                };
                tokio::pin!(wait);
                let transition_handler = finish_transition(&mut transition);
                tokio::pin!(transition_handler);
                futures::future::select(wait, transition_handler).await;
            }
        });
    }
}

async fn finish_transition(transition: &mut Option<Transition<'_>>) {
    match transition {
        Some(Transition { future, .. }) => {
            let err = future.await.log_err().is_none();
            transition.take();
            if err {
                tokio::time::sleep(Duration::from_secs(SYNC_RETRY_COOLDOWN_SECONDS)).await;
            }
        }
        None => futures::future::pending().await,
    }
}

/// Reconciliation keeps polling transitions that may hold the database write lock.
/// It repeats after one finishes: a completion may change nothing that would wake the actor.
async fn reconcile_transition<F>(
    mut reconcile: impl FnMut(Option<TransitionKind>) -> F,
    transition: &mut Option<Transition<'_>>,
) -> Result<Option<TransitionKind>, Error>
where
    F: Future<Output = Result<Option<TransitionKind>, Error>>,
{
    loop {
        let current = transition.as_ref().map(|task| task.kind);
        let (kind, completed) =
            crate::util::future::complete_with_progress(reconcile(current), async {
                match transition.as_mut() {
                    Some(Transition { future, .. }) => future.await,
                    None => futures::future::pending().await,
                }
            })
            .await;
        let Some(result) = completed else {
            return kind;
        };
        transition.take();
        result?;
    }
}

fn service_watch_path(id: &PackageId) -> JsonPointer {
    format!("/public/packageData/{id}").parse().unwrap()
}

async fn service_actor_loop<'a>(
    watch: &mut TypedDbWatch<PackageDataEntry>,
    seed: &'a Arc<ServiceActorSeed>,
    transition: &mut Option<Transition<'a>>,
) -> Result<(), Error> {
    watch.peek_and_mark_seen()?;
    let id = &seed.id;
    let delay = seed.ctx.force_stop_delay;
    let forcing_stop = &seed.persistent_container.forcing_stop;
    let reconcile = |current: Option<TransitionKind>| {
        let state = seed.persistent_container.state.borrow().clone();
        async move {
            seed.ctx
                .db
                .mutate(|db| {
                    let entry = db
                        .as_public_mut()
                        .as_package_data_mut()
                        .as_idx_mut(id)
                        .or_not_found(id)?;
                    let plan = transition_plan(
                        entry,
                        id,
                        current,
                        forcing_stop.load(std::sync::atomic::Ordering::SeqCst),
                        &state,
                    )?;
                    entry.as_status_info_mut().mutate(|status| {
                        status.sync_force_stop_deadline(
                            plan.recoverable_stop,
                            chrono::Utc::now(),
                            delay,
                        );
                        Ok(())
                    })?;
                    Ok(plan.kind)
                })
                .await
                .result
        }
    };
    let kind = reconcile_transition(reconcile, transition).await?;
    let task = transition.take().filter(|task| Some(task.kind) == kind);
    *transition = task.or_else(|| match kind {
        Some(TransitionKind::Starting) => Some(seed.start()),
        Some(TransitionKind::Stopping) => Some(seed.stop()),
        Some(TransitionKind::BackingUp) => Some(seed.backup()),
        None => None,
    });
    Ok(())
}

struct TransitionPlan {
    kind: Option<TransitionKind>,
    /// Critical-task-only suspension and active backup work never issue recovery episodes.
    recoverable_stop: bool,
}

fn transition_plan(
    entry: &Model<PackageDataEntry>,
    id: &PackageId,
    current: Option<TransitionKind>,
    forcing_stop: bool,
    runtime: &ServiceState,
) -> Result<TransitionPlan, Error> {
    let status = entry.as_status_info().de()?;
    let blocked = entry.has_blocking_task(id)?;
    let next = if runtime.quiescing {
        (runtime.retirement_error().is_none() && runtime.needs_stop(&status))
            .then_some(TransitionKind::Stopping)
    } else if (blocked && status.started.is_some())
        || (runtime.needs_stop(&status) && status.started.is_none())
    {
        Some(TransitionKind::Stopping)
    } else {
        match status {
            StatusInfo {
                desired: DesiredStatus::Running | DesiredStatus::Restarting { .. },
                started: None,
                ..
            } if !blocked => Some(TransitionKind::Starting),
            StatusInfo {
                desired:
                    DesiredStatus::Stopped
                    | DesiredStatus::Restarting { .. }
                    | DesiredStatus::BackingUp { .. }
                    | DesiredStatus::Updating { .. },
                started: Some(_),
                ..
            } => Some(TransitionKind::Stopping),
            StatusInfo {
                desired: DesiredStatus::BackingUp { .. },
                started: None,
                ..
            } => Some(TransitionKind::BackingUp),
            _ => None,
        }
    };
    Ok(TransitionPlan {
        kind: current
            .filter(|kind| !runtime.quiescing || *kind != TransitionKind::Starting)
            .or(next.filter(|kind| !forcing_stop || *kind == TransitionKind::Stopping)),
        recoverable_stop: next == Some(TransitionKind::Stopping)
            && current != Some(TransitionKind::BackingUp)
            && (runtime.quiescing
                || match status.desired {
                    DesiredStatus::Running => false,
                    // The restart's own start is not a shutdown.
                    DesiredStatus::Restarting {
                        restart_again: false,
                    } => current != Some(TransitionKind::Starting),
                    _ => true,
                }),
    })
}

#[cfg(test)]
fn required_transition(
    entry: &Model<PackageDataEntry>,
    id: &PackageId,
    current: Option<TransitionKind>,
    forcing_stop: bool,
    runtime: &ServiceState,
) -> Result<Option<TransitionKind>, Error> {
    transition_plan(entry, id, current, forcing_stop, runtime).map(|plan| plan.kind)
}

#[cfg(test)]
mod tests {
    use futures::FutureExt;
    use serde_json::json;

    use super::*;
    use crate::db::model::package::{TaskEntry, TaskSeverity};
    use crate::service::action::update_tasks;
    use crate::service::start_stop::StartStop;

    #[tokio::test]
    async fn reconciliation_drives_a_transition_holding_its_required_lock() {
        for fails in [false, true] {
            let gate = tokio::sync::Mutex::new(());
            let mut transition = Some(Transition {
                kind: TransitionKind::Stopping,
                future: async {
                    let _guard = gate.lock().await;
                    tokio::task::yield_now().await;
                    if fails {
                        Err(Error::new(eyre!("stop failed"), ErrorKind::Filesystem))
                    } else {
                        Ok(())
                    }
                }
                .boxed(),
            });
            assert!(futures::poll!(&mut transition.as_mut().unwrap().future).is_pending());
            assert!(gate.try_lock().is_err());
            let reconcile = |current: Option<TransitionKind>| {
                let gate = &gate;
                async move {
                    let _guard = gate.lock().await;
                    Ok(current.or(Some(TransitionKind::Starting)))
                }
            };
            let result = tokio::time::timeout(
                Duration::from_secs(1),
                reconcile_transition(reconcile, &mut transition),
            )
            .await
            .expect("reconciliation stopped polling the lock owner");
            assert!(transition.is_none());
            if fails {
                assert!(matches!(result.unwrap_err().kind, ErrorKind::Filesystem));
            } else {
                assert_eq!(result.unwrap(), Some(TransitionKind::Starting));
            }
        }
    }

    #[tokio::test]
    async fn reconciliation_retains_an_unfinished_transition() {
        let mut transition = Some(Transition {
            kind: TransitionKind::Stopping,
            future: futures::future::pending().boxed(),
        });
        let kind = reconcile_transition(|current| async move { Ok(current) }, &mut transition)
            .await
            .unwrap();
        assert_eq!(kind, Some(TransitionKind::Stopping));
        assert_eq!(transition.unwrap().kind, TransitionKind::Stopping);
    }

    fn required_transition(
        entry: &Model<PackageDataEntry>,
        id: &PackageId,
        current: Option<TransitionKind>,
    ) -> Result<Option<TransitionKind>, Error> {
        super::required_transition(entry, id, current, false, &ServiceState::new())
    }

    #[test]
    fn recovery_fence_holds_restart_and_backup_until_release() {
        let id = "service".parse().unwrap();
        for (desired, expected) in [
            (
                DesiredStatus::Restarting {
                    restart_again: false,
                },
                TransitionKind::Starting,
            ),
            (
                DesiredStatus::BackingUp {
                    on_complete: StartStop::Start,
                },
                TransitionKind::BackingUp,
            ),
        ] {
            let stopped = entry(desired, false);
            assert_eq!(
                super::required_transition(&stopped, &id, None, true, &ServiceState::new())
                    .unwrap(),
                None
            );
            assert_eq!(
                super::required_transition(&stopped, &id, None, false, &ServiceState::new())
                    .unwrap(),
                Some(expected)
            );
            let running = entry(desired, true);
            assert_eq!(
                super::required_transition(&running, &id, None, true, &ServiceState::new())
                    .unwrap(),
                Some(TransitionKind::Stopping)
            );
            assert_eq!(
                super::required_transition(
                    &running,
                    &id,
                    Some(TransitionKind::Stopping),
                    true,
                    &ServiceState::new()
                )
                .unwrap(),
                Some(TransitionKind::Stopping)
            );
        }
    }

    #[test]
    fn observed_stop_cannot_admit_work_before_runtime_stop_completes() {
        let id = "service".parse().unwrap();
        for (desired, expected) in [
            (DesiredStatus::Stopped, None),
            (DesiredStatus::Running, Some(TransitionKind::Starting)),
            (
                DesiredStatus::Restarting {
                    restart_again: false,
                },
                Some(TransitionKind::Starting),
            ),
            (
                DesiredStatus::BackingUp {
                    on_complete: StartStop::Start,
                },
                Some(TransitionKind::BackingUp),
            ),
            (
                DesiredStatus::Updating {
                    on_complete: StartStop::Start,
                },
                None,
            ),
        ] {
            let entry = entry(desired, false);
            let mut state = ServiceState::new();
            state.stop_rpc_result = None;
            assert_eq!(
                super::required_transition(&entry, &id, None, false, &state).unwrap(),
                Some(TransitionKind::Stopping)
            );
            state.stop_rpc_result = Some(Ok(()));
            assert_eq!(
                super::required_transition(&entry, &id, None, false, &state).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn quiescing_drains_main_without_changing_run_intent_or_admitting_a_start() {
        let id = "service".parse().unwrap();
        let entry = entry(DesiredStatus::Running, false);
        let mut state = ServiceState::new();
        state.quiescing = true;
        state.stop_rpc_result = None;
        assert_eq!(
            super::required_transition(&entry, &id, None, false, &state).unwrap(),
            Some(TransitionKind::Stopping)
        );
        state.stop_rpc_result = Some(Ok(()));
        assert_eq!(
            super::required_transition(&entry, &id, None, false, &state).unwrap(),
            None
        );
        assert_eq!(
            entry.as_status_info().de().unwrap().desired,
            DesiredStatus::Running
        );
    }

    #[test]
    fn never_started_runtime_does_not_need_a_stop_rpc() {
        let state = ServiceState::new();
        assert!(matches!(state.stop_rpc_result, Some(Ok(()))));
        let id = "service".parse().unwrap();
        let entry = entry(
            DesiredStatus::Updating {
                on_complete: StartStop::Stop,
            },
            false,
        );
        assert_eq!(
            super::required_transition(&entry, &id, None, false, &state).unwrap(),
            None
        );
    }

    fn entry(desired: DesiredStatus, started: bool) -> Model<PackageDataEntry> {
        Model::from(
            crate::db::prelude::to_value(&json!({
                "statusInfo": StatusInfo {
                    desired,
                    started: started.then(chrono::Utc::now),
                    ..Default::default()
                },
                "currentDependencies": {},
                "tasks": {},
            }))
            .unwrap(),
        )
    }

    fn add_task(
        entry: &mut Model<PackageDataEntry>,
        name: &str,
        target: &str,
        active: bool,
        severity: TaskSeverity,
    ) {
        let task: TaskEntry = serde_json::from_value(json!({
            "active": active,
            "task": {
                "packageId": target,
                "actionId": "configure",
                "severity": severity,
            },
        }))
        .unwrap();
        entry
            .as_tasks_mut()
            .insert(&name.parse().unwrap(), &task)
            .unwrap();
    }

    #[test]
    fn force_stop_requires_explicit_stop_during_critical_task_shutdown() {
        let id = "service".parse().unwrap();
        let now = chrono::Utc::now();
        let delay = Duration::from_secs(30);
        let mut entry = entry(DesiredStatus::Running, true);
        add_task(
            &mut entry,
            "blocker",
            "service",
            true,
            TaskSeverity::Critical,
        );
        assert_eq!(
            required_transition(&entry, &id, None).unwrap(),
            Some(TransitionKind::Stopping)
        );
        let plan = transition_plan(&entry, &id, None, false, &ServiceState::new()).unwrap();
        entry
            .as_status_info_mut()
            .mutate(|status| {
                status.sync_force_stop_deadline(plan.recoverable_stop, now, delay);
                Ok(())
            })
            .unwrap();
        assert_eq!(entry.as_status_info().de().unwrap().force_stop_at, None);
        entry.as_status_info_mut().stop().unwrap();
        let plan = transition_plan(
            &entry,
            &id,
            Some(TransitionKind::Stopping),
            false,
            &ServiceState::new(),
        )
        .unwrap();
        entry
            .as_status_info_mut()
            .mutate(|status| {
                status.sync_force_stop_deadline(plan.recoverable_stop, now, delay);
                Ok(())
            })
            .unwrap();
        let status = entry.as_status_info().de().unwrap();
        let deadline = status.force_stop_at.unwrap();
        assert!(status.can_force_stop(deadline, now + delay));
        assert_eq!(
            required_transition(&entry, &id, Some(TransitionKind::Stopping)).unwrap(),
            Some(TransitionKind::Stopping)
        );
    }

    #[test]
    fn only_a_retiring_runtime_interrupts_a_start_in_progress() {
        let id = "service".parse().unwrap();
        let entry = entry(DesiredStatus::Running, false);
        for (quiescing, start_admitted, expected) in [
            (false, true, Some(TransitionKind::Starting)),
            (true, true, Some(TransitionKind::Stopping)),
            (true, false, None),
        ] {
            let mut state = ServiceState::new();
            state.quiescing = quiescing;
            state.stop_rpc_result = (!start_admitted).then_some(Ok(()));
            assert_eq!(
                super::required_transition(
                    &entry,
                    &id,
                    Some(TransitionKind::Starting),
                    false,
                    &state,
                )
                .unwrap(),
                expected,
            );
        }
    }

    #[test]
    fn retiring_actor_leaves_stop_failure_for_its_lifecycle_owner() {
        let id = "service".parse().unwrap();
        let entry = entry(DesiredStatus::Stopped, true);
        for quiescing in [false, true] {
            let mut state = ServiceState::new();
            state.quiescing = quiescing;
            let error = Error::new(eyre!("runtime exited"), ErrorKind::Network);
            assert!(state.finish_stop(Err(error)).is_err());
            let plan = transition_plan(&entry, &id, None, false, &state).unwrap();
            assert_eq!(plan.kind, (!quiescing).then_some(TransitionKind::Stopping));
            assert_eq!(plan.recoverable_stop, !quiescing);
        }
    }

    #[test]
    fn shutdown_episodes_follow_stop_obligations_across_workflows() {
        let id = "service".parse().unwrap();
        for desired in [
            DesiredStatus::Stopped,
            DesiredStatus::Restarting {
                restart_again: false,
            },
            DesiredStatus::BackingUp {
                on_complete: StartStop::Start,
            },
            DesiredStatus::BackingUp {
                on_complete: StartStop::Stop,
            },
            DesiredStatus::Updating {
                on_complete: StartStop::Start,
            },
            DesiredStatus::Updating {
                on_complete: StartStop::Stop,
            },
        ] {
            for observed_running in [false, true] {
                for stop_completed in [false, true] {
                    let mut state = ServiceState::new();
                    state.stop_rpc_result = stop_completed.then_some(Ok(()));
                    let entry = entry(desired, observed_running);
                    let plan =
                        transition_plan(&entry, &id, Some(TransitionKind::Stopping), false, &state)
                            .unwrap();
                    assert_eq!(plan.recoverable_stop, observed_running || !stop_completed);
                    assert_eq!(plan.kind, Some(TransitionKind::Stopping));
                }
            }
        }
    }

    #[test]
    fn server_quiescing_issues_an_episode_without_replacing_run_intent() {
        let id = "service".parse().unwrap();
        let entry = entry(DesiredStatus::Running, true);
        let mut state = ServiceState::new();
        state.quiescing = true;
        let plan = transition_plan(&entry, &id, None, false, &state).unwrap();
        assert!(plan.recoverable_stop);
        assert_eq!(plan.kind, Some(TransitionKind::Stopping));
        assert_eq!(
            entry.as_status_info().de().unwrap().desired,
            DesiredStatus::Running
        );
    }

    #[test]
    fn stop_episodes_cover_draining_start_but_exclude_active_backup() {
        let id = "service".parse().unwrap();
        let entry = entry(DesiredStatus::Stopped, false);
        let mut state = ServiceState::new();
        state.stop_rpc_result = None;
        let starting =
            transition_plan(&entry, &id, Some(TransitionKind::Starting), false, &state).unwrap();
        assert!(starting.recoverable_stop);
        assert_eq!(starting.kind, Some(TransitionKind::Starting));
        let backup =
            transition_plan(&entry, &id, Some(TransitionKind::BackingUp), false, &state).unwrap();
        assert!(!backup.recoverable_stop);
        assert_eq!(backup.kind, Some(TransitionKind::BackingUp));
    }

    #[test]
    fn a_restart_issues_no_episode_for_its_own_start() {
        let id = "service".parse().unwrap();
        let mut state = ServiceState::new();
        state.stop_rpc_result = None;
        for restart_again in [false, true] {
            let entry = entry(DesiredStatus::Restarting { restart_again }, false);
            for current in [TransitionKind::Starting, TransitionKind::Stopping] {
                let plan = transition_plan(&entry, &id, Some(current), false, &state).unwrap();
                assert_eq!(plan.kind, Some(current));
                assert_eq!(
                    plan.recoverable_stop,
                    restart_again || current == TransitionKind::Stopping
                );
            }
        }
    }

    #[test]
    fn blocking_tasks_suspend_runtime_without_changing_intent() {
        let id = "service".parse().unwrap();
        for desired in [DesiredStatus::Running, DesiredStatus::Stopped] {
            let running = desired == DesiredStatus::Running;
            let mut entry = entry(desired, running);
            add_task(&mut entry, "first", "service", true, TaskSeverity::Critical);
            add_task(&mut entry, "last", "service", true, TaskSeverity::Critical);
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                running.then_some(TransitionKind::Stopping)
            );
            entry.as_status_info_mut().stopped().unwrap();
            assert_eq!(entry.as_status_info().de().unwrap().desired, desired);
            assert_eq!(required_transition(&entry, &id, None).unwrap(), None);
            entry
                .as_tasks_mut()
                .remove(&"first".parse().unwrap())
                .unwrap();
            assert_eq!(required_transition(&entry, &id, None).unwrap(), None);
            entry
                .as_tasks_mut()
                .remove(&"last".parse().unwrap())
                .unwrap();
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                running.then_some(TransitionKind::Starting)
            );
            assert_eq!(entry.as_status_info().de().unwrap().desired, desired);
        }
    }

    #[test]
    fn task_activation_and_deactivation_reconcile_runtime() {
        let id = "service".parse().unwrap();
        let action = "configure".parse().unwrap();
        let mut entry = entry(DesiredStatus::Running, true);
        let task: TaskEntry = serde_json::from_value(json!({
            "active": false,
            "task": {
                "packageId": "service",
                "actionId": "configure",
                "severity": "critical",
                "when": { "once": false, "condition": "input-not-matches" },
                "input": { "kind": "partial", "accept": [{ "enabled": true }], "set": { "enabled": true } },
            },
        })).unwrap();
        entry
            .as_tasks_mut()
            .insert(&"configure".parse().unwrap(), &task)
            .unwrap();
        assert_eq!(required_transition(&entry, &id, None).unwrap(), None);
        for (input, expected) in [
            (json!({"enabled": false}), Some(TransitionKind::Stopping)),
            (json!({"enabled": true}), Some(TransitionKind::Starting)),
        ] {
            let input = crate::db::prelude::to_value(&input).unwrap();
            entry
                .as_tasks_mut()
                .mutate(|tasks| {
                    update_tasks(tasks, &id, &action, &input, true);
                    Ok(())
                })
                .unwrap();
            assert_eq!(required_transition(&entry, &id, None).unwrap(), expected);
            entry.as_status_info_mut().stopped().unwrap();
            assert_eq!(
                entry.as_status_info().de().unwrap().desired,
                DesiredStatus::Running
            );
        }
    }

    #[test]
    fn nonblocking_tasks_do_not_gate_start() {
        let id = "service".parse().unwrap();
        let mut entry = entry(DesiredStatus::Running, false);
        for (name, target, active, severity) in [
            ("inactive", "service", false, TaskSeverity::Critical),
            ("important", "service", true, TaskSeverity::Important),
            ("optional", "service", true, TaskSeverity::Optional),
            ("unrelated", "other", true, TaskSeverity::Critical),
        ] {
            add_task(&mut entry, name, target, active, severity);
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                Some(TransitionKind::Starting)
            );
        }
    }

    #[test]
    fn blocking_tasks_preserve_backup_update_and_restart() {
        let id = "service".parse().unwrap();
        for desired in [
            DesiredStatus::Restarting {
                restart_again: false,
            },
            DesiredStatus::Restarting {
                restart_again: true,
            },
            DesiredStatus::BackingUp {
                on_complete: StartStop::Start,
            },
            DesiredStatus::BackingUp {
                on_complete: StartStop::Stop,
            },
            DesiredStatus::Updating {
                on_complete: StartStop::Start,
            },
            DesiredStatus::Updating {
                on_complete: StartStop::Stop,
            },
        ] {
            let mut entry = entry(desired, true);
            add_task(
                &mut entry,
                "blocker",
                "service",
                true,
                TaskSeverity::Critical,
            );
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                Some(TransitionKind::Stopping)
            );
            entry.as_status_info_mut().stopped().unwrap();
            let backing_up = matches!(desired, DesiredStatus::BackingUp { .. });
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                backing_up.then_some(TransitionKind::BackingUp)
            );
            assert_eq!(entry.as_status_info().de().unwrap().desired, desired);
            entry
                .as_tasks_mut()
                .remove(&"blocker".parse().unwrap())
                .unwrap();
            let expected = match desired {
                DesiredStatus::Restarting { .. } => Some(TransitionKind::Starting),
                DesiredStatus::BackingUp { .. } => Some(TransitionKind::BackingUp),
                _ => None,
            };
            assert_eq!(required_transition(&entry, &id, None).unwrap(), expected);
        }
    }

    #[test]
    fn blocking_task_drains_in_flight_start_then_stops() {
        let id = "service".parse().unwrap();
        let mut entry = entry(DesiredStatus::Running, false);
        add_task(
            &mut entry,
            "blocker",
            "service",
            true,
            TaskSeverity::Critical,
        );
        assert_eq!(
            required_transition(&entry, &id, Some(TransitionKind::Starting)).unwrap(),
            Some(TransitionKind::Starting)
        );
        assert_eq!(required_transition(&entry, &id, None).unwrap(), None);
        entry.as_status_info_mut().started().unwrap();
        assert_eq!(
            required_transition(&entry, &id, Some(TransitionKind::Starting)).unwrap(),
            Some(TransitionKind::Starting)
        );
        assert_eq!(
            required_transition(&entry, &id, None).unwrap(),
            Some(TransitionKind::Stopping)
        );
    }

    #[test]
    fn explicit_stop_drains_in_flight_start_then_stops() {
        let id = "service".parse().unwrap();
        let mut entry = entry(DesiredStatus::Running, false);
        entry.as_status_info_mut().stop().unwrap();
        assert_eq!(
            required_transition(&entry, &id, Some(TransitionKind::Starting)).unwrap(),
            Some(TransitionKind::Starting)
        );
        entry.as_status_info_mut().started().unwrap();
        assert_eq!(
            entry.as_status_info().de().unwrap().desired,
            DesiredStatus::Stopped
        );
        assert_eq!(
            required_transition(&entry, &id, None).unwrap(),
            Some(TransitionKind::Stopping)
        );
    }

    #[tokio::test]
    async fn completed_transition_reconciles_without_database_wakeup() {
        let id = "service".parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = patch_db::PatchDb::open(dir.path().join("db"))
            .await
            .unwrap();
        db.put(
            &patch_db::json_ptr::ROOT,
            &json!({ "public": { "packageData": {} } }),
        )
        .await
        .unwrap();
        let path = service_watch_path(&id);
        for (kind, started, blocked, next) in [
            (
                TransitionKind::Starting,
                true,
                true,
                TransitionKind::Stopping,
            ),
            (
                TransitionKind::Stopping,
                false,
                false,
                TransitionKind::Starting,
            ),
            (
                TransitionKind::BackingUp,
                false,
                false,
                TransitionKind::Starting,
            ),
        ] {
            let mut entry = entry(DesiredStatus::Running, started);
            if blocked {
                add_task(
                    &mut entry,
                    "blocker",
                    "service",
                    true,
                    TaskSeverity::Critical,
                );
            }
            db.put(&path, &entry).await.unwrap();
            let mut watch = db.watch(path.clone()).await.typed::<PackageDataEntry>();
            let observed = watch.peek_and_mark_seen().unwrap();
            let (complete, completed) = tokio::sync::oneshot::channel();
            let mut transition = Some(Transition {
                kind,
                future: Box::pin(async move {
                    completed.await.unwrap();
                    Ok(())
                }),
            });
            assert_eq!(
                required_transition(&observed, &id, Some(kind)).unwrap(),
                Some(kind)
            );
            complete.send(()).unwrap();
            {
                let wait = watch.changed();
                let finished = finish_transition(&mut transition);
                tokio::pin!(wait, finished);
                let result = tokio::time::timeout(
                    Duration::from_secs(1),
                    futures::future::select(wait, finished),
                )
                .await
                .unwrap();
                assert!(matches!(result, futures::future::Either::Right(_)));
            }
            assert!(transition.is_none());
            assert_eq!(
                required_transition(&watch.peek_and_mark_seen().unwrap(), &id, None).unwrap(),
                Some(next)
            );
        }
    }

    #[test]
    fn clearing_blocker_retains_stop_until_completion() {
        let id = "service".parse().unwrap();
        for started in [false, true] {
            let mut entry = entry(DesiredStatus::Running, started);
            add_task(
                &mut entry,
                "blocker",
                "service",
                true,
                TaskSeverity::Critical,
            );
            assert_eq!(
                required_transition(&entry, &id, Some(TransitionKind::Stopping)).unwrap(),
                Some(TransitionKind::Stopping)
            );
            entry
                .as_tasks_mut()
                .remove(&"blocker".parse().unwrap())
                .unwrap();
            assert_eq!(
                required_transition(&entry, &id, Some(TransitionKind::Stopping)).unwrap(),
                Some(TransitionKind::Stopping)
            );
            entry.as_status_info_mut().stopped().unwrap();
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                Some(TransitionKind::Starting)
            );
        }
    }

    #[test]
    fn explicit_stop_retains_in_flight_backup() {
        let id = "service".parse().unwrap();
        let mut entry = entry(
            DesiredStatus::BackingUp {
                on_complete: StartStop::Start,
            },
            false,
        );
        entry.as_status_info_mut().stop().unwrap();
        assert_eq!(
            entry.as_status_info().de().unwrap().desired,
            DesiredStatus::BackingUp {
                on_complete: StartStop::Stop,
            }
        );
        assert_eq!(
            required_transition(&entry, &id, Some(TransitionKind::BackingUp)).unwrap(),
            Some(TransitionKind::BackingUp)
        );
    }

    #[test]
    fn no_op_reconciliation_retains_in_flight_start() {
        let id = "service".parse().unwrap();
        for (desired, started) in [
            (DesiredStatus::Stopped, false),
            (DesiredStatus::Running, true),
        ] {
            let entry = entry(desired, started);
            assert_eq!(
                required_transition(&entry, &id, Some(TransitionKind::Starting)).unwrap(),
                Some(TransitionKind::Starting)
            );
            assert_eq!(required_transition(&entry, &id, None).unwrap(), None);
        }
    }

    #[test]
    fn restart_stops_then_starts_after_stop_completes() {
        let id = "service".parse().unwrap();
        for restart_again in [false, true] {
            let mut entry = entry(DesiredStatus::Restarting { restart_again }, true);
            assert_eq!(
                required_transition(&entry, &id, Some(TransitionKind::Starting)).unwrap(),
                Some(TransitionKind::Starting)
            );
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                Some(TransitionKind::Stopping)
            );
            entry.as_status_info_mut().stopped().unwrap();
            assert_eq!(
                required_transition(&entry, &id, Some(TransitionKind::Stopping)).unwrap(),
                Some(TransitionKind::Stopping)
            );
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                Some(TransitionKind::Starting)
            );
            entry.as_status_info_mut().started().unwrap();
            assert_eq!(
                required_transition(&entry, &id, None).unwrap(),
                restart_again.then_some(TransitionKind::Stopping)
            );
        }
    }

    #[tokio::test]
    async fn service_watch_reconciles_task_and_dependency_changes() {
        let id = "service".parse().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let db = patch_db::PatchDb::open(dir.path().join("db"))
            .await
            .unwrap();
        let path = service_watch_path(&id);
        let mut entry = entry(DesiredStatus::Running, false);
        db.put(
            &patch_db::json_ptr::ROOT,
            &json!({ "public": { "packageData": { "service": entry } } }),
        )
        .await
        .unwrap();
        let mut watch = db.watch(path.clone()).await.typed::<PackageDataEntry>();
        assert_eq!(
            required_transition(&watch.peek_and_mark_seen().unwrap(), &id, None).unwrap(),
            Some(TransitionKind::Starting)
        );
        add_task(
            &mut entry,
            "dependency",
            "other",
            true,
            TaskSeverity::Critical,
        );
        db.put(&path, &entry).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), watch.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            required_transition(&watch.peek_and_mark_seen().unwrap(), &id, None).unwrap(),
            Some(TransitionKind::Starting)
        );
        entry
            .as_current_dependencies_mut()
            .ser(
                &serde_json::from_value(json!({
                    "other": { "kind": "exists", "versionRange": "*", "title": null, "icon": null },
                }))
                .unwrap(),
            )
            .unwrap();
        db.put(&path, &entry).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), watch.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            required_transition(&watch.peek_and_mark_seen().unwrap(), &id, None).unwrap(),
            None
        );
        entry
            .as_current_dependencies_mut()
            .ser(&Default::default())
            .unwrap();
        db.put(&path, &entry).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), watch.changed())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            required_transition(&watch.peek_and_mark_seen().unwrap(), &id, None).unwrap(),
            Some(TransitionKind::Starting)
        );
        assert_eq!(
            watch
                .peek_and_mark_seen()
                .unwrap()
                .as_status_info()
                .de()
                .unwrap()
                .desired,
            DesiredStatus::Running
        );
    }
}
