#[cfg(test)]
mod account_tests;
pub mod api;
pub mod artifacts;
mod auth;
pub mod bench;
pub mod engine;
#[cfg(test)]
mod failover_tests;
#[cfg(test)]
mod governance_tests;
pub mod milestone;
pub mod notifier;
pub mod object_store;
#[cfg(test)]
mod ops_tests;
pub mod planner;
#[cfg(test)]
mod quota_tests;
#[cfg(test)]
mod recovery_tests;
#[cfg(test)]
mod resource_tests;
#[cfg(test)]
mod workspace_tests;
pub mod scheduler;
pub mod store;
pub mod swarm;

pub use aimp_model::{BalanceStatus, NotificationProviderKind, ProviderBalanceInfo};
pub use api::{
    build_router, build_router_with_auth, build_router_with_rbac, try_build_router_with_rbac,
    try_build_split_routers_with_rbac, AuthPolicy, AuthRole,
};
pub use artifacts::{DeliverableFile, GraphDeliverables};
pub use bench::{
    run_runtime_benchmark, BenchWorkerSample, RuntimeBenchReport, RuntimeBenchRequest,
};
pub use engine::{
    bump_iteration_title, compute_line_diff, deploy_wizard_presets, restore_backup_archive,
    split_version_family, verify_backup_archive_bytes, AccountQuota, AssetDiffRequest,
    AssetDiffResponse, AssetDiffStats, AssetItem, AuditCategoryCounts, AuditCenterSummary,
    AuditFilter, BackupEntryHash, ClusterMonitorSummary, ClusterOverview,
    ControlPlaneBackupInfo, ControlPlaneBackupManifest, ControlPlaneBackupVerifyReport,
    ControlPlaneRestoreReport, CostSummary, DeployWizardBundle, DeployWizardPreset,
    DeployWizardRequest, DiffLine, DiffLineKind, DoctorCheck, DoctorReport, DoctorStatus,
    FallbackSlotInput, FollowUpRequest, GcReport, GeneratedCommand, GeneratedConfigFile,
    GraphSummary, KernelEngine, KernelError, LiveLogEntry, MachineMonitorCard,
    MaskedModelSlotView, MaskedStorageConfigView, MissingReferenceInfo, ModelCostBreakdown,
    ModelProbeResult, ModelTestChatRequest, ModelTestChatResponse, ModelTierHotUpdateRequest,
    MonitorAlert, NodeJoinCommandInfo, NotificationHotUpdateRequest, OrphanedObjectInfo,
    PendingHumanApproval, ProcessFilesResponse, ProcessOutputResponse, RuntimeConfigView,
    StorageHotUpdateRequest, StorageHotUpdateResponse, StorageMigrationReport,
    StorageReconcileReport, SupervisorHotUpdateRequest, TaskExecutionPolicy, TaskUnitSummary,
    UserResourceConsumption,
    UserStorageDrift, UserStoragePurgeReport, UserStorageUsage,
};
pub use milestone::{MilestoneProject, MilestoneStage, MilestoneStartRequest, MilestoneStatus};
pub use notifier::{
    MaskedNotificationConfigView, NotificationDeliveryResult, NotificationEventKind,
    NotificationPayload,
};
pub use object_store::{
    build_object_store, probe_object_store, HybridObjectStore, LocalObjectStore, ObjectStore,
    ObjectStoreError, OssConfig, OssObjectStore, SigScheme, StorageProbeReport,
};
pub use planner::{GoalPlanRequest, GoalPlanResponse, PlannedSquadSummary};
pub use scheduler::{CreateScheduleRequest, ScheduleRegistry, ScheduledJob};
pub use store::{PersistedSnapshot, SqliteStateStore, StoreError, UsageRecord};
pub use swarm::{compile_swarm_request, SwarmCompileRequest, SwarmTaskDraft};
