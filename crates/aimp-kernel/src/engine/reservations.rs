//! Protect capacity on eligible workers, including overlapping allowlists.
use super::{AccountQuota, ConnectedNode};
use aimp_proto::{DockerResources, NodeId, NodeInfo, RuntimeKind};
use std::collections::{BTreeMap, HashMap, VecDeque};

#[derive(Clone, Copy)]
enum Resource {
    Slots,
    Cpu,
    Memory,
}

impl Resource {
    fn outstanding(self, q: &AccountQuota) -> u64 {
        match self {
            Self::Slots => q.reserved_slots.saturating_sub(q.active) as u64,
            Self::Cpu => q
                .reserved_docker_cpu_millis
                .saturating_sub(q.docker_reserved.cpu_millis),
            Self::Memory => q
                .reserved_docker_memory_mb
                .saturating_sub(q.docker_reserved.memory_mb),
        }
    }

    fn eligible(self, q: &AccountQuota, node: &NodeInfo) -> bool {
        let caps = &node.capabilities;
        q.access.allows_node(&node.name)
            && (q.limits.worker.is_default() || caps.supports_worker_limits)
            && (!q.access.sync_workspaces || caps.supports_workspace_sync)
            && caps.worker_models.as_ref().is_some_and(|models| {
                q.can_execute
                    || models.iter().any(|(&tier, names)| {
                        names.iter().any(|name| q.access.allows_model(tier, name))
                    })
            })
            && caps.runtimes.iter().any(|r| {
                (matches!(self, Self::Slots) || *r == RuntimeKind::Docker)
                    && q.access
                        .runtimes
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(r))
            })
    }
}

/// Maximum reserved volume assignable to workers. Alternating paths let a
/// flexible account move off the only worker usable by a restricted account.
/// The matrix is bounded by account and node counts, independent of byte sizes.
fn assign(demand: &[u64], capacity: &[u64], allowed: &[Vec<bool>]) -> u64 {
    let mut free = capacity.to_vec();
    let mut allocated = vec![vec![0u64; free.len()]; demand.len()];
    let mut total = 0u64;
    for (start, &want) in demand.iter().enumerate() {
        let mut left = want;
        while left > 0 {
            let mut from_user = vec![None; free.len()];
            let mut from_node = vec![None; demand.len()];
            let mut queue = VecDeque::from([start]);
            let mut end = None;
            'search: while let Some(u) = queue.pop_front() {
                for (n, &ok) in allowed[u].iter().enumerate() {
                    if !ok || from_user[n].is_some() {
                        continue;
                    }
                    from_user[n] = Some(u);
                    if free[n] > 0 {
                        end = Some(n);
                        break 'search;
                    }
                    for (other, row) in allocated.iter().enumerate() {
                        if other != start && row[n] > 0 && from_node[other].is_none() {
                            from_node[other] = Some(n);
                            queue.push_back(other);
                        }
                    }
                }
            }
            let Some(end) = end else { break };
            let mut amount = left.min(free[end]);
            let mut path = Vec::new();
            let mut n = end;
            loop {
                let u = from_user[n].unwrap();
                path.push((u, n));
                let Some(prev) = from_node[u] else { break };
                amount = amount.min(allocated[u][prev]);
                n = prev;
            }
            for (u, n) in path {
                allocated[u][n] += amount;
                if let Some(prev) = from_node[u] {
                    allocated[u][prev] -= amount;
                }
            }
            free[end] -= amount;
            left -= amount;
            total = total.saturating_add(amount);
        }
    }
    total
}

pub(super) fn preserves_capacity(
    nodes: &HashMap<NodeId, ConnectedNode>,
    quotas: &BTreeMap<String, AccountQuota>,
    reservations: &HashMap<NodeId, DockerResources>,
    target: &str,
    owner: Option<&str>,
    runtime: RuntimeKind,
    requested: DockerResources,
) -> bool {
    for resource in [Resource::Slots, Resource::Cpu, Resource::Memory] {
        let protected: Vec<_> = quotas
            .values()
            .filter(|q| resource.outstanding(q) > 0 && q.blocked_by.is_none())
            .collect();
        if protected.iter().all(|q| Some(q.user_id.as_str()) == owner) {
            continue;
        }
        let mut free = Vec::new();
        let mut remaining = Vec::new();
        let mut eligible = vec![Vec::new(); protected.len()];
        let claim = match resource {
            Resource::Slots => 1,
            Resource::Cpu => requested.cpu_millis,
            Resource::Memory => requested.memory_mb,
        };
        for worker in nodes.values() {
            let n = &worker.info;
            let slots = n
                .metrics
                .max_processes
                .saturating_sub(n.metrics.active_processes);
            if !n.online
                || n.maintenance
                || worker.upgrading()
                || worker.tx.is_closed()
                || slots == 0
            {
                continue;
            }
            let used = reservations.get(&n.node_id).copied().unwrap_or_default();
            let available = match resource {
                Resource::Slots => u64::from(slots),
                Resource::Cpu => {
                    (u64::from(n.capabilities.cpu_cores) * 1000).saturating_sub(used.cpu_millis)
                }
                Resource::Memory => n.capabilities.memory_mb.saturating_sub(used.memory_mb),
            };
            let after = if n.node_id != target {
                available
            } else if slots == 1 || (runtime == RuntimeKind::Docker && claim == 0) {
                0
            } else {
                available.saturating_sub(claim)
            };
            free.push(available);
            remaining.push(after);
            for (row, q) in eligible.iter_mut().zip(&protected) {
                row.push(resource.eligible(q, n));
            }
        }
        if free == remaining {
            continue;
        }
        let mut demand: Vec<_> = protected.iter().map(|q| resource.outstanding(q)).collect();
        let before = assign(&demand, &free, &eligible);
        let mut consumed = 0;
        if let Some(i) = protected
            .iter()
            .position(|q| Some(q.user_id.as_str()) == owner)
        {
            consumed = claim.min(demand[i]);
            demand[i] -= consumed;
        }
        if assign(&demand, &remaining, &eligible).saturating_add(consumed) < before {
            return false;
        }
    }
    true
}

#[test]
fn overlapping_reservations_can_be_reassigned_without_double_counting_capacity() {
    let allowed = [vec![true, true], vec![true, false]];
    assert_eq!(assign(&[800, 500], &[500, 800], &allowed), 1300);
    assert_eq!(assign(&[800, 500], &[300, 900], &allowed), 1100);
}
