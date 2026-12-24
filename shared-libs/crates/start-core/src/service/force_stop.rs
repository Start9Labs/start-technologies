use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};

use crate::prelude::*;
use crate::util::sync::SyncMutex;

pub(super) fn validate_request(
    status: &crate::status::StatusInfo,
    deadline: chrono::DateTime<chrono::Utc>,
    skip_uninit: bool,
) -> Result<(), Error> {
    ensure_code!(
        status.can_force_stop(deadline, chrono::Utc::now())
            && status.force_stop_skip_uninit == skip_uninit,
        ErrorKind::InvalidRequest,
        "{}",
        t!("control.force-stop-unavailable")
    );
    Ok(())
}

pub(super) struct RecoveryRequest {
    pub claim: RecoveryClaim,
    pub result: oneshot::Sender<Result<(), Error>>,
}

pub(super) struct RecoveryClaim {
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub skip_uninit: bool,
    claimed: Arc<AtomicBool>,
}

impl RecoveryClaim {
    /// The caller must claim inside the episode-validation transaction.
    pub fn accept(&self, status: &crate::status::StatusInfo) -> Result<(), Error> {
        validate_request(status, self.deadline, self.skip_uninit)?;
        self.claimed.store(true, Ordering::SeqCst);
        Ok(())
    }
}

pub(super) struct RecoveryResponse {
    response: oneshot::Receiver<Result<(), Error>>,
    claimed: Arc<AtomicBool>,
}

impl RecoveryResponse {
    /// Accepted recovery retains its result after the episode ends.
    pub async fn wait(self, obsolete: impl Future<Output = Error>) -> Result<(), Error> {
        let Self {
            mut response,
            claimed,
        } = self;
        tokio::select! {
            biased;
            result = &mut response => return result.with_kind(ErrorKind::Cancelled)?,
            error = obsolete => {
                if !claimed.load(Ordering::SeqCst) {
                    return Err(error);
                }
            }
        }
        response.await.with_kind(ErrorKind::Cancelled)?
    }
}

#[derive(Default)]
pub(super) struct RecoveryRequests {
    pending: SyncMutex<Option<RecoveryRequest>>,
    ready: Notify,
}

impl RecoveryRequests {
    pub fn request(
        &self,
        deadline: chrono::DateTime<chrono::Utc>,
        skip_uninit: bool,
    ) -> Result<RecoveryResponse, Error> {
        let (result, response) = oneshot::channel();
        let claimed = Arc::new(AtomicBool::new(false));
        self.pending.mutate(|pending| {
            ensure_code!(
                pending
                    .as_ref()
                    .is_none_or(|request| request.result.is_closed()),
                ErrorKind::InvalidRequest,
                "{}",
                t!("control.force-stop-in-progress")
            );
            *pending = Some(RecoveryRequest {
                claim: RecoveryClaim {
                    deadline,
                    skip_uninit,
                    claimed: claimed.clone(),
                },
                result,
            });
            Ok(())
        })?;
        self.ready.notify_one();
        Ok(RecoveryResponse { response, claimed })
    }

    pub async fn next(&self) -> RecoveryRequest {
        loop {
            let ready = self.ready.notified();
            if let Some(request) = self.pending.replace(None) {
                if !request.result.is_closed() {
                    return request;
                }
            }
            ready.await;
        }
    }
}

pub(super) trait CleanupClaims {
    fn accept(&mut self, claim: &RecoveryClaim) -> impl Future<Output = Result<(), Error>> + Send;
}

pub(super) enum CleanupOutcome {
    Finished(Result<(), Error>),
    /// None when the update was cancelled.
    Skipped(Option<RecoveryRequest>),
}

/// A completed cleanup result takes precedence over a confirmed bypass.
pub(super) async fn wait_update_cleanup(
    exit: impl Future<Output = Result<(), Error>>,
    cancelled: impl Future<Output = ()>,
    requests: &RecoveryRequests,
    mut claims: impl CleanupClaims,
) -> CleanupOutcome {
    tokio::pin!(exit);
    tokio::pin!(cancelled);
    loop {
        let request = tokio::select! {
            biased;
            result = &mut exit => return CleanupOutcome::Finished(result),
            _ = &mut cancelled => return CleanupOutcome::Skipped(None),
            request = requests.next() => request,
        };
        if let Err(error) = claims.accept(&request.claim).await {
            let _ = request.result.send(Err(error));
            continue;
        }
        if let std::task::Poll::Ready(result) = futures::poll!(&mut exit) {
            let _ = request
                .result
                .send(result.as_ref().map(|_| ()).map_err(Error::clone_output));
            return CleanupOutcome::Finished(result);
        }
        return CleanupOutcome::Skipped(Some(request));
    }
}

pub(super) trait ForceStopTarget {
    fn kill_subcontainers(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
    fn wait_stopped(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
    fn drain_effects(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
    fn kill_container(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
    fn replace_stopped(&mut self) -> impl Future<Output = Result<(), Error>> + Send;
}

pub(super) async fn force_stop(target: &mut impl ForceStopTarget) -> Result<(), Error> {
    let graceful = async {
        target.kill_subcontainers().await?;
        target.wait_stopped().await
    };
    if tokio::time::timeout(Duration::from_secs(30), graceful)
        .await
        .is_ok_and(|res| res.is_ok())
    {
        return Ok(());
    }
    target.drain_effects().await?;
    target.kill_container().await?;
    target.replace_stopped().await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable() -> Error {
        Error::new(eyre!("episode ended"), ErrorKind::InvalidRequest)
    }

    fn eligible(deadline: chrono::DateTime<chrono::Utc>) -> crate::status::StatusInfo {
        crate::status::StatusInfo {
            started: Some(deadline),
            force_stop_at: Some(deadline),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn obsolete_unclaimed_request_releases_the_queue_without_a_runtime_owner() {
        let requests = RecoveryRequests::default();
        let deadline = chrono::Utc::now();
        let response = requests.request(deadline, false).unwrap();
        assert_eq!(
            response
                .wait(async { unavailable() })
                .await
                .unwrap_err()
                .kind,
            ErrorKind::InvalidRequest
        );
        let next_deadline = deadline + chrono::TimeDelta::seconds(1);
        let response = requests.request(next_deadline, false).unwrap();
        let request = requests.next().await;
        assert_eq!(request.claim.deadline, next_deadline);
        request.result.send(Ok(())).unwrap();
        response.wait(std::future::pending()).await.unwrap();
    }

    #[tokio::test]
    async fn claimed_recovery_keeps_its_result_after_the_episode_ends() {
        for fails in [false, true] {
            let requests = RecoveryRequests::default();
            let deadline = chrono::Utc::now();
            let response = requests.request(deadline, false).unwrap();
            let request = requests.next().await;
            request.claim.accept(&eligible(deadline)).unwrap();
            let wait = response.wait(async { unavailable() });
            tokio::pin!(wait);
            assert!(futures::poll!(&mut wait).is_pending());
            let result = if fails {
                Err(Error::new(
                    eyre!("recovery failed"),
                    ErrorKind::ServiceRuntime,
                ))
            } else {
                Ok(())
            };
            request.result.send(result).unwrap();
            if fails {
                assert_eq!(wait.await.unwrap_err().kind, ErrorKind::ServiceRuntime);
            } else {
                wait.await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn stale_delivery_never_claims_recovery() {
        let requests = RecoveryRequests::default();
        let deadline = chrono::Utc::now();
        let response = requests.request(deadline, false).unwrap();
        let request = requests.next().await;
        let mut status = eligible(deadline);
        status.force_stop_at = None;
        assert_eq!(
            request.claim.accept(&status).unwrap_err().kind,
            ErrorKind::InvalidRequest
        );
        assert_eq!(
            response
                .wait(async { unavailable() })
                .await
                .unwrap_err()
                .kind,
            ErrorKind::InvalidRequest
        );
        assert!(request.result.is_closed());
    }

    #[tokio::test]
    async fn recovery_owner_skips_abandoned_requests_and_wakes_for_the_next_one() {
        let requests = RecoveryRequests::default();
        let deadline = chrono::Utc::now();
        drop(requests.request(deadline, false).unwrap());
        let next = requests.next();
        tokio::pin!(next);
        assert!(futures::poll!(&mut next).is_pending());
        let response = requests.request(deadline, false).unwrap();
        next.await.result.send(Ok(())).unwrap();
        response.wait(std::future::pending()).await.unwrap();
    }

    struct CleanupValidation {
        status: crate::status::StatusInfo,
        attempts: Arc<std::sync::atomic::AtomicUsize>,
        complete: Option<(oneshot::Sender<Result<(), Error>>, Result<(), Error>)>,
    }

    impl CleanupClaims for CleanupValidation {
        async fn accept(&mut self, claim: &RecoveryClaim) -> Result<(), Error> {
            self.attempts.fetch_add(1, Ordering::SeqCst);
            claim.accept(&self.status)?;
            if let Some((complete, result)) = self.complete.take() {
                complete.send(result).unwrap();
            }
            Ok(())
        }
    }

    fn cleanup_validation(deadline: chrono::DateTime<chrono::Utc>) -> CleanupValidation {
        let mut status = eligible(deadline);
        status.begin_update_cleanup(deadline, Duration::ZERO);
        CleanupValidation {
            status,
            attempts: Arc::default(),
            complete: None,
        }
    }

    #[test]
    fn cleanup_requires_a_new_confirmation_even_with_an_identical_deadline() {
        let deadline = chrono::Utc::now();
        let mut status = eligible(deadline);
        validate_request(&status, deadline, false).unwrap();
        status.begin_update_cleanup(deadline, Duration::ZERO);
        assert_eq!(status.force_stop_at, Some(deadline));
        assert!(validate_request(&status, deadline, false).is_err());
        validate_request(&status, deadline, true).unwrap();
        status.end_update_cleanup();
        assert!(validate_request(&status, deadline, true).is_err());
    }

    #[tokio::test]
    async fn completed_cleanup_wins_over_a_queued_bypass_including_ordinary_errors() {
        for fails in [false, true] {
            let deadline = chrono::Utc::now();
            let requests = RecoveryRequests::default();
            let response = requests.request(deadline, true).unwrap();
            let claims = cleanup_validation(deadline);
            let attempts = claims.attempts.clone();
            let exit = async {
                if fails {
                    Err(Error::new(
                        eyre!("uninit failed"),
                        ErrorKind::ServiceRuntime,
                    ))
                } else {
                    Ok(())
                }
            };
            let CleanupOutcome::Finished(result) =
                wait_update_cleanup(exit, std::future::pending(), &requests, claims).await
            else {
                panic!("cleanup skipped");
            };
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ServiceRuntime);
            } else {
                result.unwrap();
            }
            assert_eq!(attempts.load(Ordering::SeqCst), 0);
            drop(response);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_wait_has_no_automatic_bypass_and_rejects_the_stop_confirmation() {
        let deadline = chrono::Utc::now();
        let requests = RecoveryRequests::default();
        let validation = cleanup_validation(deadline);
        let stale = requests.request(deadline, false).unwrap();
        let wait = wait_update_cleanup(
            std::future::pending(),
            std::future::pending(),
            &requests,
            validation,
        );
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
        assert_eq!(
            stale.wait(std::future::pending()).await.unwrap_err().kind,
            ErrorKind::InvalidRequest
        );
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(futures::poll!(&mut wait).is_pending());
        let response = requests.request(deadline, true).unwrap();
        let CleanupOutcome::Skipped(Some(request)) = wait.await else {
            panic!("cleanup not confirmed");
        };
        request.result.send(Ok(())).unwrap();
        response.wait(async { unavailable() }).await.unwrap();
    }

    #[tokio::test]
    async fn cancelling_the_update_ends_a_stuck_cleanup_without_confirmation() {
        let requests = RecoveryRequests::default();
        let (caller, cancelled) = oneshot::channel::<()>();
        let wait = wait_update_cleanup(
            std::future::pending(),
            async move {
                cancelled.await.ok();
            },
            &requests,
            cleanup_validation(chrono::Utc::now()),
        );
        tokio::pin!(wait);
        assert!(futures::poll!(&mut wait).is_pending());
        drop(caller);
        assert!(matches!(
            futures::poll!(&mut wait),
            std::task::Poll::Ready(CleanupOutcome::Skipped(None))
        ));
    }

    #[tokio::test]
    async fn cleanup_completed_during_claim_validation_reaches_both_callers() {
        for fails in [false, true] {
            let deadline = chrono::Utc::now();
            let requests = RecoveryRequests::default();
            let response = requests.request(deadline, true).unwrap();
            let (complete, completed) = oneshot::channel();
            let mut validation = cleanup_validation(deadline);
            validation.complete = Some((
                complete,
                if fails {
                    Err(Error::new(
                        eyre!("uninit failed"),
                        ErrorKind::ServiceRuntime,
                    ))
                } else {
                    Ok(())
                },
            ));
            let CleanupOutcome::Finished(result) = wait_update_cleanup(
                async { completed.await.unwrap() },
                std::future::pending(),
                &requests,
                validation,
            )
            .await
            else {
                panic!("cleanup skipped");
            };
            let confirmed = response.wait(std::future::pending()).await;
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ServiceRuntime);
                assert_eq!(confirmed.unwrap_err().kind, ErrorKind::ServiceRuntime);
            } else {
                result.unwrap();
                confirmed.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn completed_cleanup_wins_over_update_cancellation() {
        for fails in [false, true] {
            let requests = RecoveryRequests::default();
            let claims = cleanup_validation(chrono::Utc::now());
            let exit = async {
                if fails {
                    Err(Error::new(
                        eyre!("uninit failed"),
                        ErrorKind::ServiceRuntime,
                    ))
                } else {
                    Ok(())
                }
            };
            let CleanupOutcome::Finished(result) =
                wait_update_cleanup(exit, async {}, &requests, claims).await
            else {
                panic!("completed cleanup skipped");
            };
            if fails {
                assert_eq!(result.unwrap_err().kind, ErrorKind::ServiceRuntime);
            } else {
                result.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn cancelling_update_does_not_claim_a_queued_bypass() {
        let deadline = chrono::Utc::now();
        let requests = RecoveryRequests::default();
        let response = requests.request(deadline, true).unwrap();
        let claims = cleanup_validation(deadline);
        let attempts = claims.attempts.clone();
        let outcome =
            wait_update_cleanup(std::future::pending(), async {}, &requests, claims).await;
        assert!(matches!(outcome, CleanupOutcome::Skipped(None)));
        assert_eq!(attempts.load(Ordering::SeqCst), 0);
        assert_eq!(
            response
                .wait(async { unavailable() })
                .await
                .unwrap_err()
                .kind,
            ErrorKind::InvalidRequest
        );
    }

    #[derive(Default)]
    struct Target {
        events: Vec<&'static str>,
        stall_at: Option<&'static str>,
        fail_at: Option<&'static str>,
    }
    impl Target {
        fn record(&mut self, event: &'static str) -> Result<(), Error> {
            self.events.push(event);
            if self.fail_at == Some(event) {
                Err(Error::new(eyre!("{event}"), ErrorKind::Unknown))
            } else {
                Ok(())
            }
        }
    }
    impl ForceStopTarget for Target {
        async fn kill_subcontainers(&mut self) -> Result<(), Error> {
            self.record("subcontainers")?;
            if self.stall_at == Some("subcontainers") {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
        async fn wait_stopped(&mut self) -> Result<(), Error> {
            self.record("stop")?;
            if self.stall_at == Some("stop") {
                std::future::pending::<()>().await;
            }
            Ok(())
        }
        async fn drain_effects(&mut self) -> Result<(), Error> {
            self.record("drain")
        }
        async fn kill_container(&mut self) -> Result<(), Error> {
            self.record("kill")
        }
        async fn replace_stopped(&mut self) -> Result<(), Error> {
            self.record("replace")
        }
    }

    #[tokio::test(start_paused = true)]
    async fn force_stop_responsive_runtime_needs_no_replacement() {
        let mut target = Target::default();
        force_stop(&mut target).await.unwrap();
        assert_eq!(target.events, ["subcontainers", "stop"]);
    }

    #[tokio::test(start_paused = true)]
    async fn force_stop_first_stage_recovers_after_thirty_seconds() {
        for stall_at in ["subcontainers", "stop"] {
            let mut target = Target {
                stall_at: Some(stall_at),
                ..Default::default()
            };
            let start = tokio::time::Instant::now();
            force_stop(&mut target).await.unwrap();
            assert_eq!(start.elapsed(), Duration::from_secs(30));
            let expected = if stall_at == "subcontainers" {
                vec!["subcontainers", "drain", "kill", "replace"]
            } else {
                vec!["subcontainers", "stop", "drain", "kill", "replace"]
            };
            assert_eq!(target.events, expected);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn force_stop_failed_kill_never_replaces() {
        let mut target = Target {
            stall_at: Some("stop"),
            fail_at: Some("kill"),
            ..Default::default()
        };
        assert!(force_stop(&mut target).await.is_err());
        assert_eq!(target.events, ["subcontainers", "stop", "drain", "kill"]);
    }

    #[tokio::test(start_paused = true)]
    async fn force_stop_subcontainer_failure_recovers_without_waiting() {
        let mut target = Target {
            fail_at: Some("subcontainers"),
            ..Default::default()
        };
        force_stop(&mut target).await.unwrap();
        assert_eq!(target.events, ["subcontainers", "drain", "kill", "replace"]);
    }
}
