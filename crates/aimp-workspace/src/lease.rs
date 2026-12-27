use aimp_proto::{LockMode, ResourceClaim, ResourceKind};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum LeaseError {
    #[error("resource '{resource}' is locked by '{holder}'")]
    Conflict { resource: String, holder: String },
    #[error("lease not found: {0}")]
    NotFound(Uuid),
    #[error("lease '{0}' is owned by another holder")]
    NotOwner(Uuid),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lease {
    pub lease_id: Uuid,
    pub kind: ResourceKind,
    pub key: String,
    pub mode: LockMode,
    pub owner: String,
    pub acquired_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

impl Lease {
    pub fn resource_id(&self) -> String {
        format!("{:?}:{}", self.kind, self.key)
    }
}

type LeaseMap = HashMap<(ResourceKind, String), Vec<Lease>>;

#[derive(Debug, Default, Clone)]
pub struct LeaseManager {
    inner: Arc<Mutex<LeaseMap>>,
}

impl LeaseManager {
    pub fn new() -> Self {
        Self::default()
    }

    fn evict_expired_locked(
        map: &mut HashMap<(ResourceKind, String), Vec<Lease>>,
        now: DateTime<Utc>,
    ) -> Vec<Lease> {
        let mut evicted = Vec::new();
        map.retain(|_, leases| {
            let mut kept = Vec::with_capacity(leases.len());
            for lease in leases.drain(..) {
                if lease.expires_at <= now {
                    evicted.push(lease);
                } else {
                    kept.push(lease);
                }
            }
            *leases = kept;
            !leases.is_empty()
        });
        evicted
    }

    /// Atomically acquires a batch of resource leases using canonical lock ordering
    /// to prevent AB-BA deadlocks across concurrent workers.
    pub fn acquire_batch(
        &self,
        owner: &str,
        claims: &[ResourceClaim],
    ) -> Result<Vec<Lease>, LeaseError> {
        let now = Utc::now();
        let mut ordered = claims.to_vec();
        ordered.sort_by(|a, b| a.kind.cmp(&b.kind).then_with(|| a.key.cmp(&b.key)));

        let mut map = self.inner.lock().unwrap();
        Self::evict_expired_locked(&mut map, now);

        // Phase 1: check all claims before mutating anything.
        for claim in &ordered {
            let res_key = (claim.kind, claim.key.clone());
            if let Some(existing) = map.get(&res_key) {
                for lease in existing {
                    if lease.owner == owner {
                        continue;
                    }
                    let conflicts = matches!(
                        (lease.mode, claim.mode),
                        (LockMode::Exclusive, _) | (_, LockMode::Exclusive)
                    );
                    if conflicts {
                        return Err(LeaseError::Conflict {
                            resource: format!("{:?}:{}", claim.kind, claim.key),
                            holder: lease.owner.clone(),
                        });
                    }
                }
            }
        }

        // Phase 2: commit leases.
        let mut acquired = Vec::with_capacity(ordered.len());
        for claim in ordered {
            let res_key = (claim.kind, claim.key.clone());
            let entry = map.entry(res_key).or_default();
            let expires_at = now + Duration::seconds(claim.ttl_secs.max(1) as i64);

            if let Some(existing) = entry.iter_mut().find(|l| l.owner == owner) {
                if claim.mode == LockMode::Exclusive {
                    existing.mode = LockMode::Exclusive;
                }
                existing.expires_at = expires_at;
                acquired.push(existing.clone());
            } else {
                let lease = Lease {
                    lease_id: Uuid::new_v4(),
                    kind: claim.kind,
                    key: claim.key,
                    mode: claim.mode,
                    owner: owner.to_string(),
                    acquired_at: now,
                    expires_at,
                };
                entry.push(lease.clone());
                acquired.push(lease);
            }
        }

        Ok(acquired)
    }

    pub fn renew(
        &self,
        lease_id: Uuid,
        owner: &str,
        extend_secs: u64,
    ) -> Result<Lease, LeaseError> {
        let now = Utc::now();
        let mut map = self.inner.lock().unwrap();
        Self::evict_expired_locked(&mut map, now);

        for leases in map.values_mut() {
            if let Some(lease) = leases.iter_mut().find(|l| l.lease_id == lease_id) {
                if lease.owner != owner {
                    return Err(LeaseError::NotOwner(lease_id));
                }
                lease.expires_at = now + Duration::seconds(extend_secs.max(1) as i64);
                return Ok(lease.clone());
            }
        }
        Err(LeaseError::NotFound(lease_id))
    }

    pub fn release_owner(&self, owner: &str) -> Vec<Lease> {
        let mut map = self.inner.lock().unwrap();
        let mut released = Vec::new();
        map.retain(|_, leases| {
            let mut kept = Vec::with_capacity(leases.len());
            for lease in leases.drain(..) {
                if lease.owner == owner {
                    released.push(lease);
                } else {
                    kept.push(lease);
                }
            }
            *leases = kept;
            !leases.is_empty()
        });
        released
    }

    pub fn evict_expired(&self) -> Vec<Lease> {
        let mut map = self.inner.lock().unwrap();
        Self::evict_expired_locked(&mut map, Utc::now())
    }

    pub fn active_leases(&self) -> Vec<Lease> {
        let mut map = self.inner.lock().unwrap();
        Self::evict_expired_locked(&mut map, Utc::now());
        map.values().flatten().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_and_exclusive_leases_behave_atomically() {
        let mgr = LeaseManager::new();
        let shared_claim = [ResourceClaim {
            kind: ResourceKind::FilePath,
            key: "src/main.rs".into(),
            mode: LockMode::Shared,
            ttl_secs: 60,
        }];
        let excl_claim = [
            ResourceClaim {
                kind: ResourceKind::FilePath,
                key: "src/other.rs".into(),
                mode: LockMode::Exclusive,
                ttl_secs: 60,
            },
            ResourceClaim {
                kind: ResourceKind::FilePath,
                key: "src/main.rs".into(),
                mode: LockMode::Exclusive,
                ttl_secs: 60,
            },
        ];

        assert!(mgr.acquire_batch("worker-a", &shared_claim).is_ok());
        assert!(mgr.acquire_batch("worker-b", &shared_claim).is_ok());

        // Exclusive batch must fail AND must NOT hold partial lock on src/other.rs.
        let err = mgr.acquire_batch("worker-c", &excl_claim).unwrap_err();
        assert!(matches!(err, LeaseError::Conflict { .. }));
        assert_eq!(mgr.active_leases().len(), 2);

        mgr.release_owner("worker-a");
        mgr.release_owner("worker-b");
        assert!(mgr.acquire_batch("worker-c", &excl_claim).is_ok());
    }
}
