use aimp_model::{router::ModelPermitGate, ModelError};
use aimp_proto::{ModelPermit, NodeToKernel, ProcessId};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

type Waiters = Arc<Mutex<HashMap<Uuid, oneshot::Sender<ModelPermit>>>>;

#[derive(Clone)]
pub(super) struct Relay {
    tx: mpsc::UnboundedSender<NodeToKernel>,
    waiters: Waiters,
}

impl Relay {
    pub(super) fn new(tx: mpsc::UnboundedSender<NodeToKernel>) -> Self {
        Self {
            tx,
            waiters: Default::default(),
        }
    }

    pub(super) fn resolve(&self, id: Uuid, permit: ModelPermit) {
        if let Some(waiter) = self.waiters.lock().unwrap().remove(&id) {
            let _ = waiter.send(permit);
        }
    }

    pub(super) fn for_process(&self, pid: ProcessId) -> Arc<dyn ModelPermitGate> {
        Arc::new(Gate {
            relay: self.clone(),
            pid,
        })
    }
}

struct Gate {
    relay: Relay,
    pid: ProcessId,
}

// Cancellation drops the task future while awaiting the relay.
struct Pending<'a>(&'a Waiters, Uuid);
impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

#[async_trait::async_trait]
impl ModelPermitGate for Gate {
    async fn acquire(&self) -> Result<(), ModelError> {
        let denied = || ModelError::Terminated("worker model permit unavailable".into());
        loop {
            let request_id = Uuid::new_v4();
            let (tx, rx) = oneshot::channel();
            self.relay.waiters.lock().unwrap().insert(request_id, tx);
            let pending = Pending(&self.relay.waiters, request_id);
            self.relay
                .tx
                .send(NodeToKernel::ModelPermitRequest {
                    request_id,
                    process_id: self.pid,
                })
                .map_err(|_| denied())?;
            let permit = tokio::time::timeout(Duration::from_secs(15), rx)
                .await
                .map_err(|_| denied())?
                .map_err(|_| denied())?;
            drop(pending);
            match permit {
                ModelPermit::Granted => return Ok(()),
                ModelPermit::Denied => return Err(denied()),
                ModelPermit::RetryAfterMs(ms) => {
                    tokio::time::sleep(Duration::from_millis(ms.clamp(1, 60_000))).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_model::{MockLlmProvider, ModelRouter, TierEndpoint};
    use aimp_proto::ModelTier;

    #[tokio::test]
    async fn every_provider_attempt_waits_for_its_own_permit() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let relay = Relay::new(tx);
        let pid = Uuid::new_v4();
        let router = ModelRouter::new().with_permit_gate(relay.for_process(pid));
        let weak = ModelTier::Weak;
        let primary = Arc::new(MockLlmProvider::new("primary", |_| Err("busy".into())));
        let backup = Arc::new(MockLlmProvider::new("backup", |_| Ok("ok".into())));
        for provider in [primary.clone(), backup.clone()] {
            router.register_fallback(TierEndpoint {
                tier: weak,
                model_name: "test".into(),
                provider,
                max_rpm: 60,
            });
        }
        let call = tokio::spawn(async move { router.complete_tier(weak, vec![]).await });
        for permit in [
            ModelPermit::RetryAfterMs(1),
            ModelPermit::Granted,
            ModelPermit::Denied,
        ] {
            let Some(NodeToKernel::ModelPermitRequest {
                request_id,
                process_id,
            }) = tokio::time::timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
            else {
                panic!("expected permit request")
            };
            assert_eq!(process_id, pid);
            assert_eq!(
                primary.calls_for(weak),
                usize::from(permit == ModelPermit::Denied)
            );
            assert_eq!(backup.calls_for(weak), 0);
            relay.resolve(request_id, permit);
        }
        assert!(matches!(
            call.await.unwrap(),
            Err(ModelError::Terminated(_))
        ));
        assert_eq!(backup.calls_for(weak), 0);
        assert!(relay.waiters.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn cancelled_permit_drops_its_waiter_and_ignores_late_grants() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let relay = Relay::new(tx);
        let gate = relay.for_process(Uuid::new_v4());
        let call = tokio::spawn(async move { gate.acquire().await });
        let Some(NodeToKernel::ModelPermitRequest { request_id, .. }) = rx.recv().await else {
            panic!("missing permit request");
        };
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        assert!(relay.waiters.lock().unwrap().is_empty());
        relay.resolve(request_id, ModelPermit::Granted);
    }
}
