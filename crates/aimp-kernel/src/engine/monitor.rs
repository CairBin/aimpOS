//! Unified Cluster Monitoring & Anomaly Alert Aggregation (`GET /api/v1/monitor/summary`).
use super::backup::ControlPlaneBackupInfo;
use super::governance::UserResourceConsumption;
use super::KernelEngine;
use aimp_model::BalanceStatus;
use aimp_proto::ProcessState;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorAlert {
    pub id: String,
    pub severity: String, // "critical" | "warning" | "info"
    pub category: String, // "node" | "quota" | "storage" | "audit" | "approval" | "balance"
    pub title: String,
    pub detail: String,
    pub target_route: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineMonitorCard {
    pub name: String,
    pub source: String,
    pub mode: String,
    pub status: String, // "online" | "maintenance" | "offline" | "disabled"
    pub online_sessions: usize,
    pub os: String,
    pub arch: String,
    pub cpu_cores: u32,
    pub cpu_usage_pct: Option<f32>,
    pub total_memory_mb: u64,
    pub free_memory_mb: u64,
    pub memory_used_pct: Option<f32>,
    pub gpu_count: u32,
    pub gpu_usage_pct: Option<f32>,
    pub active_processes: u32,
    pub max_processes: u32,
    pub last_heartbeat: Option<DateTime<Utc>>,
    pub runtimes: Vec<String>,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorReconcileStatus {
    pub healthy: bool,
    pub scanned_at: DateTime<Utc>,
    pub scanned_objects: usize,
    pub orphaned_count: usize,
    pub missing_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterMonitorSummary {
    pub generated_at: DateTime<Utc>,
    pub health: String, // "healthy" | "degraded" | "critical"
    pub ws_port: Option<u16>,
    pub ws_separated: bool,
    pub storage_backend: String,
    pub db_size_bytes: u64,
    pub total_nodes: usize,
    pub online_nodes: usize,
    pub maintenance_nodes: usize,
    pub offline_nodes: usize,
    pub disabled_nodes: usize,
    pub total_slots: u32,
    pub used_slots: u32,
    pub total_cpu_cores: u32,
    pub total_memory_mb: u64,
    pub total_gpus: u32,
    pub paused_quota_processes: usize,
    pub pending_approvals: usize,
    pub detached_approvals: usize,
    pub audit_verified: bool,
    pub audit_pending: bool,
    pub machines: Vec<MachineMonitorCard>,
    pub user_resources: Vec<UserResourceConsumption>,
    pub alerts: Vec<MonitorAlert>,
    pub last_reconcile: Option<MonitorReconcileStatus>,
    pub latest_backup: Option<ControlPlaneBackupInfo>,
}

impl KernelEngine {
    pub fn cluster_monitor_summary(&self) -> ClusterMonitorSummary {
        let now = Utc::now();
        let (ws_port, ws_separated) = self.ws_endpoint_info();
        let audit_summary = self.audit_center_summary();
        let fleet = self.fleet_view();
        let approvals = self.list_pending_approvals();
        let detached_approvals = approvals.iter().filter(|a| a.detached).count();
        let paused_quota_processes = self
            .inner
            .processes
            .read()
            .unwrap()
            .values()
            .filter(|p| p.state == ProcessState::PausedQuota)
            .count();

        let mut machines = Vec::<MachineMonitorCard>::new();
        let mut alerts = Vec::<MonitorAlert>::new();
        let mut online_nodes = 0usize;
        let mut maintenance_nodes = 0usize;
        let mut offline_nodes = 0usize;
        let mut disabled_nodes = 0usize;
        let mut total_slots = 0u32;
        let mut used_slots = 0u32;
        let mut total_cpu_cores = 0u32;
        let mut total_memory_mb = 0u64;
        let mut total_gpus = 0u32;

        if let Some(node_rows) = fleet["nodes"].as_array() {
            for row in node_rows {
                let name = row["name"].as_str().unwrap_or("unknown").to_string();
                let source = row["source"].as_str().unwrap_or("shared").to_string();
                let mode = row["mode"].as_str().unwrap_or("active").to_string();
                let sessions = row["sessions"].as_array().cloned().unwrap_or_default();
                let last_seen = row["last_seen"]
                    .as_str()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.with_timezone(&Utc));

                let mut cpu_cores = 0u32;
                let mut total_mem = 0u64;
                let mut free_mem = 0u64;
                let mut gpu_count = 0u32;
                let mut active = 0u32;
                let mut max_p = 0u32;
                let mut cpu_sum = 0.0f32;
                let mut gpu_sum = 0.0f32;
                let mut gpu_samples = 0u32;
                let mut os = String::new();
                let mut arch = String::new();
                let mut runtimes = BTreeSet::<String>::new();
                let mut labels = BTreeMap::<String, String>::new();
                let mut latest_hb = last_seen;

                for sess in &sessions {
                    let info = &sess["info"];
                    let caps = &info["capabilities"];
                    let m = &info["metrics"];
                    if os.is_empty() {
                        os = caps["os"].as_str().unwrap_or("").to_string();
                        arch = caps["arch"].as_str().unwrap_or("").to_string();
                    }
                    cpu_cores = cpu_cores.max(caps["cpu_cores"].as_u64().unwrap_or(0) as u32);
                    total_mem = total_mem.max(caps["memory_mb"].as_u64().unwrap_or(0));
                    free_mem = free_mem.max(m["free_memory_mb"].as_u64().unwrap_or(0));
                    gpu_count = gpu_count.max(caps["gpu_count"].as_u64().unwrap_or(0) as u32);
                    active =
                        active.saturating_add(m["active_processes"].as_u64().unwrap_or(0) as u32);
                    max_p = max_p.saturating_add(m["max_processes"].as_u64().unwrap_or(0) as u32);
                    cpu_sum += m["cpu_usage_pct"].as_f64().unwrap_or(0.0) as f32;
                    if let Some(g) = m["gpu_usage_pct"].as_f64() {
                        gpu_sum += g as f32;
                        gpu_samples += 1;
                    }
                    if let Some(arr) = caps["runtimes"].as_array() {
                        for r in arr.iter().filter_map(|v| v.as_str()) {
                            runtimes.insert(r.to_string());
                        }
                    }
                    if let Some(obj) = caps["labels"].as_object() {
                        for (k, v) in obj {
                            if let Some(vs) = v.as_str() {
                                labels.insert(k.clone(), vs.to_string());
                            }
                        }
                    }
                    if let Some(hb) = info["last_heartbeat"]
                        .as_str()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .map(|dt| dt.with_timezone(&Utc))
                    {
                        if latest_hb.is_none_or(|prev| hb > prev) {
                            latest_hb = Some(hb);
                        }
                    }
                }

                let online_sessions = sessions.len();
                let status = if mode == "disabled" {
                    disabled_nodes += 1;
                    "disabled"
                } else if online_sessions == 0 {
                    offline_nodes += 1;
                    if mode == "active" && last_seen.is_some() {
                        alerts.push(MonitorAlert {
                            id: format!("node-offline-{name}"),
                            severity: "critical".into(),
                            category: "node".into(),
                            title: format!("计算节点 {name} 已离线"),
                            detail: "该节点已注册且处于开放派发模式，但当前无活跃 WebSocket 连接。"
                                .into(),
                            target_route: "/cluster".into(),
                            subject: Some(name.clone()),
                        });
                    }
                    "offline"
                } else if mode == "maintenance" {
                    maintenance_nodes += 1;
                    "maintenance"
                } else {
                    online_nodes += 1;
                    total_slots = total_slots.saturating_add(max_p);
                    used_slots = used_slots.saturating_add(active);
                    total_cpu_cores = total_cpu_cores.saturating_add(cpu_cores);
                    total_memory_mb = total_memory_mb.saturating_add(total_mem);
                    total_gpus = total_gpus.saturating_add(gpu_count);
                    "online"
                };

                let cpu_usage_pct = if online_sessions > 0 {
                    Some((cpu_sum / online_sessions as f32).clamp(0.0, 100.0))
                } else {
                    None
                };
                let memory_used_pct = if online_sessions > 0 && total_mem > 0 {
                    Some(
                        ((1.0 - (free_mem as f64 / total_mem as f64)) * 100.0).clamp(0.0, 100.0)
                            as f32,
                    )
                } else {
                    None
                };
                let gpu_usage_pct = if gpu_samples > 0 {
                    Some((gpu_sum / gpu_samples as f32).clamp(0.0, 100.0))
                } else {
                    None
                };

                if let Some(cpu) = cpu_usage_pct {
                    if cpu >= 90.0 {
                        alerts.push(MonitorAlert {
                            id: format!("node-cpu-{name}"),
                            severity: "warning".into(),
                            category: "node".into(),
                            title: format!("节点 {name} CPU 高负载 ({cpu:.1}%)"),
                            detail: "建议扩容计算节点或降低该节点并发槽位。".into(),
                            target_route: "/cluster".into(),
                            subject: Some(name.clone()),
                        });
                    }
                }
                if let Some(mem) = memory_used_pct {
                    if mem >= 90.0 {
                        alerts.push(MonitorAlert {
                            id: format!("node-mem-{name}"),
                            severity: "warning".into(),
                            category: "node".into(),
                            title: format!("节点 {name} 内存水位偏高 ({mem:.1}%)"),
                            detail: format!(
                                "剩余可用内存仅 {free_mem} MiB / 总计 {total_mem} MiB。"
                            ),
                            target_route: "/cluster".into(),
                            subject: Some(name.clone()),
                        });
                    }
                }

                machines.push(MachineMonitorCard {
                    name,
                    source,
                    mode,
                    status: status.to_string(),
                    online_sessions,
                    os,
                    arch,
                    cpu_cores,
                    cpu_usage_pct,
                    total_memory_mb: total_mem,
                    free_memory_mb: free_mem,
                    memory_used_pct,
                    gpu_count,
                    gpu_usage_pct,
                    active_processes: active,
                    max_processes: max_p,
                    last_heartbeat: latest_hb,
                    runtimes: runtimes.into_iter().collect(),
                    labels,
                });
            }
        }

        if total_slots == 0 {
            alerts.push(MonitorAlert {
                id: "cluster-no-online-nodes".into(),
                severity: "critical".into(),
                category: "node".into(),
                title: "当前没有可派发的在线计算节点".into(),
                detail: "没有可用的派发槽位，请注册节点并检查连接、维护状态和并发限制。".into(),
                target_route: "/cluster".into(),
                subject: None,
            });
        }

        // User quota / storage limit alerts
        for u in &audit_summary.resource_consumption {
            if let Some(reason) = &u.blocked_by {
                alerts.push(MonitorAlert {
                    id: format!("user-blocked-{}", u.user_id),
                    severity: if reason == "max_storage_bytes" {
                        "critical".into()
                    } else {
                        "warning".into()
                    },
                    category: if reason == "max_storage_bytes" {
                        "storage".into()
                    } else {
                        "quota".into()
                    },
                    title: format!("用户 {} 触发限额拦截 ({reason})", u.user_id),
                    detail: "请检查配额上限、清理 NAS 存储空间或调整用户组模板。".into(),
                    target_route: if reason == "max_storage_bytes" {
                        "/storage".into()
                    } else {
                        "/accounts".into()
                    },
                    subject: Some(u.user_id.clone()),
                });
            } else if let Some(limit) = u.storage_limit_bytes {
                if limit > 0 && u.storage_used_bytes.saturating_mul(100) / limit >= 85 {
                    let pct = (u.storage_used_bytes as f64 / limit as f64) * 100.0;
                    alerts.push(MonitorAlert {
                        id: format!("user-storage-high-{}", u.user_id),
                        severity: "warning".into(),
                        category: "storage".into(),
                        title: format!("用户 {} NAS 空间使用率达 {pct:.0}%", u.user_id),
                        detail: "接近存储硬限额，建议前往「存储与体检」清理历史终态产物。".into(),
                        target_route: "/storage".into(),
                        subject: Some(u.user_id.clone()),
                    });
                }
            }
        }

        if paused_quota_processes > 0 {
            alerts.push(MonitorAlert {
                id: "paused-quota-tasks".into(),
                severity: "warning".into(),
                category: "quota".into(),
                title: format!("{paused_quota_processes} 个任务因模型额度耗尽处于休眠态"),
                detail: "余额恢复或冷却到期后自动复活，也可前往任务中心手动唤醒。".into(),
                target_route: "/tasks".into(),
                subject: None,
            });
        }

        if !approvals.is_empty() {
            alerts.push(MonitorAlert {
                id: "pending-approvals".into(),
                severity: if detached_approvals > 0 {
                    "warning".into()
                } else {
                    "info".into()
                },
                category: "approval".into(),
                title: format!(
                    "{} 个待人工审批请求{}",
                    approvals.len(),
                    if detached_approvals > 0 {
                        format!("（含 {detached_approvals} 个断线中断审批）")
                    } else {
                        String::new()
                    }
                ),
                detail: "请前往团队指挥或任务中心复核并做出批复。".into(),
                target_route: "/overview".into(),
                subject: None,
            });
        }

        if !audit_summary.audit_verified {
            alerts.push(MonitorAlert {
                id: "audit-chain-broken".into(),
                severity: "critical".into(),
                category: "audit".into(),
                title: "SHA-256 防篡改审计链校验失败".into(),
                detail: "请立即核查 aimp-audit.jsonl 完整性并比对最近一次控制面备份。".into(),
                target_route: "/audit".into(),
                subject: None,
            });
        } else if audit_summary.audit_pending {
            alerts.push(MonitorAlert {
                id: "audit-outbox-pending".into(),
                severity: "warning".into(),
                category: "audit".into(),
                title: "存在待落盘的审计事件队列".into(),
                detail: "审计日志文件写入曾遇阻，将在下次刷新自动重试。".into(),
                target_route: "/audit".into(),
                subject: None,
            });
        }

        // The dashboard polls frequently. Leave object paths and potentially large
        // key lists on the dedicated storage endpoint.
        let last_reconcile =
            self.inner
                .last_reconcile
                .read()
                .unwrap()
                .as_ref()
                .map(|r| MonitorReconcileStatus {
                    healthy: r.healthy,
                    scanned_at: r.scanned_at,
                    scanned_objects: r.scanned_objects,
                    orphaned_count: r.orphaned_objects.len(),
                    missing_count: r.missing_references.len(),
                });
        if self
            .inner
            .reconcile_failed
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            alerts.push(MonitorAlert {
                id: "nas-reconcile-failed".into(),
                severity: "warning".into(),
                category: "storage".into(),
                title: "存储对账失败".into(),
                detail: "无法获取完整的对象列表。请检查存储连接和列举权限，然后重新扫描。".into(),
                target_route: "/storage".into(),
                subject: None,
            });
        }
        if let Some(ref rec) = last_reconcile {
            if !rec.healthy {
                alerts.push(MonitorAlert {
                    id: "nas-reconcile-drift".into(),
                    severity: if rec.missing_count > 0 {
                        "critical".into()
                    } else {
                        "warning".into()
                    },
                    category: "storage".into(),
                    title: format!(
                        "NAS 对账发现异常：{} 个孤立对象、{} 条缺失引用",
                        rec.orphaned_count, rec.missing_count
                    ),
                    detail: "请前往「存储与体检 → NAS 自动对账」查看偏差明细并清理孤立对象。"
                        .into(),
                    target_route: "/storage".into(),
                    subject: None,
                });
            }
        }

        if let Some((_, cached_bals)) = self.inner.balance_cache.read().unwrap().as_ref() {
            for bal in cached_bals {
                if matches!(
                    bal.status,
                    BalanceStatus::LowBalance | BalanceStatus::Depleted
                ) {
                    alerts.push(MonitorAlert {
                        id: format!("balance-{}", bal.provider_label),
                        severity: if bal.status == BalanceStatus::Depleted {
                            "critical".into()
                        } else {
                            "warning".into()
                        },
                        category: "balance".into(),
                        title: format!(
                            "上游模型 {} 余额异常 ({:?})",
                            bal.provider_label, bal.status
                        ),
                        detail: bal.message.clone(),
                        target_route: "/models".into(),
                        subject: Some(bal.provider_label.clone()),
                    });
                }
            }
        }

        // Sort alerts: critical -> warning -> info
        let rank = |sev: &str| match sev {
            "critical" => 0u8,
            "warning" => 1u8,
            _ => 2u8,
        };
        if self.automatic_backup_failed() {
            alerts.push(MonitorAlert {
                id: "scheduled-backup-failed".into(),
                severity: "critical".into(),
                category: "storage".into(),
                title: "自动加密备份未完成".into(),
                detail: "请检查控制面备份密钥、磁盘容量和写入权限，系统将在 5 分钟后重试。".into(),
                target_route: "/storage".into(),
                subject: None,
            });
        }
        alerts.sort_by(|a, b| {
            rank(&a.severity)
                .cmp(&rank(&b.severity))
                .then(a.id.cmp(&b.id))
        });

        let health = if alerts.iter().any(|a| a.severity == "critical") {
            "critical"
        } else if alerts.iter().any(|a| a.severity == "warning") {
            "degraded"
        } else {
            "healthy"
        }
        .to_string();

        let db_size_bytes = self
            .inner
            .store
            .as_ref()
            .map(|s| s.db_file_size_bytes())
            .unwrap_or(0);

        ClusterMonitorSummary {
            generated_at: now,
            health,
            ws_port,
            ws_separated,
            storage_backend: self.object_store().backend_label(),
            db_size_bytes,
            total_nodes: machines.len(),
            online_nodes,
            maintenance_nodes,
            offline_nodes,
            disabled_nodes,
            total_slots,
            used_slots,
            total_cpu_cores,
            total_memory_mb,
            total_gpus,
            paused_quota_processes,
            pending_approvals: approvals.len(),
            detached_approvals,
            audit_verified: audit_summary.audit_verified,
            audit_pending: audit_summary.audit_pending,
            machines,
            user_resources: audit_summary.resource_consumption,
            alerts,
            last_reconcile,
            latest_backup: self.latest_control_plane_backup(),
        }
    }
}
