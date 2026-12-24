use std::future::Future;
use std::time::Duration;

use tokio::sync::{Mutex, mpsc, oneshot};

use crate::prelude::*;

pub(super) fn validate_request(
    status: &crate::status::StatusInfo,
    deadline: chrono::DateTime<chrono::Utc>,
) -> Result<(), Error> {
    ensure_code!(
        status.can_force_stop(deadline, chrono::Utc::now()),
        ErrorKind::InvalidRequest,
        "{}",
        t!("control.force-stop-unavailable")
    );
    Ok(())
}

pub(super) struct RecoveryRequest {
    pub deadline: chrono::DateTime<chrono::Utc>,
    pub result: oneshot::Sender<Result<(), Error>>,
}

pub(super) struct RecoveryRequests {
    sender: mpsc::Sender<RecoveryRequest>,
    receiver: Mutex<mpsc::Receiver<RecoveryRequest>>,
}

impl Default for RecoveryRequests {
    fn default() -> Self {
        let (sender, receiver) = mpsc::channel(1);
        Self {
            sender,
            receiver: Mutex::new(receiver),
        }
    }
}

impl RecoveryRequests {
    pub fn request(
        &self,
        deadline: chrono::DateTime<chrono::Utc>,
    ) -> Result<oneshot::Receiver<Result<(), Error>>, Error> {
        let (result, response) = oneshot::channel();
        self.sender
            .try_send(RecoveryRequest { deadline, result })
            .map_err(|_| {
                Error::new(
                    eyre!("{}", t!("control.force-stop-in-progress")),
                    ErrorKind::InvalidRequest,
                )
            })?;
        Ok(response)
    }

    pub async fn next(&self) -> RecoveryRequest {
        self.receiver
            .lock()
            .await
            .recv()
            .await
            .expect("recovery sender remains owned")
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
