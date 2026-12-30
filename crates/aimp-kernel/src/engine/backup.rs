//! Control-Plane Backup & Restore:
//! Produces transactionally consistent SQLite snapshots (`VACUUM INTO`) bundled with the
//! SHA-256 audit ledger, schedules, and sanitized overrides inside a verified PKZIP archive.
use super::{vault, KernelEngine, KernelError};
use crate::artifacts::{build_zip_archive, read_zip_archive};
use crate::store::SqliteStateStore;
use aimp_proto::{AuditEvent, AuditRecord};
use aimp_supervisor::AuditLedger;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupEntryHash {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneBackupManifest {
    pub version: u32,
    pub backup_id: Uuid,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub label: Option<String>,
    pub audit_head_hash: String,
    pub audit_records: usize,
    pub graphs_total: usize,
    pub processes_total: usize,
    pub accounts_total: usize,
    pub entries: Vec<BackupEntryHash>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneBackupInfo {
    pub backup_id: Uuid,
    pub filename: String,
    pub encrypted: bool,
    pub automatic: bool,
    pub readable: bool,
    pub created_at: DateTime<Utc>,
    #[serde(default)]
    pub label: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
    pub audit_records: usize,
    pub graphs_total: usize,
    pub processes_total: usize,
    #[serde(default)]
    pub oss_uri: Option<String>,
    pub local_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneBackupVerifyReport {
    pub ok: bool,
    pub filename: String,
    pub sha256: String,
    pub sqlite_integrity: String,
    pub audit_verified: bool,
    pub audit_records: usize,
    pub verified_entries: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlPlaneRestoreReport {
    pub backup_id: Uuid,
    pub restored_files: Vec<String>,
    pub pre_restore_backups: Vec<String>,
    pub sqlite_integrity: String,
    pub audit_records: usize,
}

fn sha256_hex(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn safe_backup_filename(name: &str) -> Result<&str, KernelError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
        || !trimmed.starts_with("aimp-backup-")
        || !trimmed
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'.'))
        || !(trimmed.ends_with(".zip") || trimmed.ends_with(".aimpbak"))
    {
        return Err(KernelError::InvalidConfig(format!(
            "invalid backup filename: {name}"
        )));
    }
    Ok(trimmed)
}

fn serialize_audit_jsonl(records: &[AuditRecord]) -> Result<Vec<u8>, crate::StoreError> {
    let mut out = String::new();
    for rec in records {
        out.push_str(&serde_json::to_string(rec)?);
        out.push('\n');
    }
    Ok(out.into_bytes())
}

fn parse_audit_jsonl(bytes: &[u8]) -> Result<Vec<AuditRecord>, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "audit file is not valid UTF-8")?;
    let mut records = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rec: AuditRecord = serde_json::from_str(trimmed)
            .map_err(|e| format!("audit line {} parse error: {e}", idx + 1))?;
        records.push(rec);
    }
    Ok(records)
}

/// Verifies a control-plane backup `.zip` archive offline:
/// 1. PKZIP structure & IEEE CRC-32 for every file
/// 2. `manifest.json` SHA-256 checksum for every file
/// 3. SQLite `PRAGMA integrity_check` == `"ok"`
/// 4. SHA-256 tamper-evident audit hash chain verification
pub fn verify_backup_archive_bytes(filename: &str, bytes: &[u8]) -> ControlPlaneBackupVerifyReport {
    let archive_sha = sha256_hex(bytes);
    let mut errors = Vec::new();
    let entries = match vault::decode(filename, bytes).and_then(|zip| read_zip_archive(&zip)) {
        Ok(list) => list,
        Err(err) => {
            errors.push(format!("ZIP parse/CRC failed: {err}"));
            return ControlPlaneBackupVerifyReport {
                ok: false,
                filename: filename.to_string(),
                sha256: archive_sha,
                sqlite_integrity: "unreadable".into(),
                audit_verified: false,
                audit_records: 0,
                verified_entries: 0,
                errors,
            };
        }
    };

    let map: HashMap<String, Vec<u8>> = entries.into_iter().collect();
    let Some(manifest_bytes) = map.get("manifest.json") else {
        errors.push("missing manifest.json in backup archive".into());
        return ControlPlaneBackupVerifyReport {
            ok: false,
            filename: filename.to_string(),
            sha256: archive_sha,
            sqlite_integrity: "missing_manifest".into(),
            audit_verified: false,
            audit_records: 0,
            verified_entries: 0,
            errors,
        };
    };

    let manifest: ControlPlaneBackupManifest = match serde_json::from_slice(manifest_bytes) {
        Ok(m) => m,
        Err(err) => {
            errors.push(format!("invalid manifest.json: {err}"));
            return ControlPlaneBackupVerifyReport {
                ok: false,
                filename: filename.to_string(),
                sha256: archive_sha,
                sqlite_integrity: "invalid_manifest".into(),
                audit_verified: false,
                audit_records: 0,
                verified_entries: 0,
                errors,
            };
        }
    };

    let mut listed = HashSet::new();
    if manifest.version != 1 {
        errors.push("unsupported backup version".into());
    }
    for entry in &manifest.entries {
        if !matches!(
            entry.path.as_str(),
            "aimp-state.db" | "aimp-audit.jsonl" | "aimp-schedules.json" | "aimp.overrides.json"
        ) || !listed.insert(entry.path.as_str())
        {
            errors.push("unknown or duplicate manifest entry".into());
        }
    }
    if !listed.contains("aimp-schedules.json")
        || map.len() != listed.len() + 1
        || map
            .keys()
            .any(|name| name != "manifest.json" && !listed.contains(name.as_str()))
    {
        errors.push("manifest does not cover the archive exactly".into());
    }
    if let Some(schedules) = map.get("aimp-schedules.json") {
        if serde_json::from_slice::<Vec<crate::ScheduledJob>>(schedules).is_err() {
            errors.push("invalid schedules JSON".into());
        }
    }
    if let Some(ov) = map.get("aimp.overrides.json") {
        if serde_json::from_slice::<super::RuntimeOverrides>(ov).is_err() {
            errors.push("invalid overrides JSON".into());
        }
    }
    let mut verified_entries = 0usize;
    for expected in &manifest.entries {
        match map.get(&expected.path) {
            Some(data) => {
                let actual_sha = sha256_hex(data);
                if data.len() as u64 != expected.size_bytes || actual_sha != expected.sha256 {
                    errors.push(format!("SHA-256 or size mismatch for '{}'", expected.path));
                } else {
                    verified_entries += 1;
                }
            }
            None => errors.push(format!("missing manifest entry '{}'", expected.path)),
        }
    }

    let sqlite_integrity = match map.get("aimp-state.db") {
        Some(db_bytes) => match SqliteStateStore::inspect_snapshot(db_bytes) {
            Ok((status, graphs, processes)) => {
                if (graphs, processes) != (manifest.graphs_total, manifest.processes_total) {
                    errors.push("database row counts differ from manifest".into());
                }
                if !status.eq_ignore_ascii_case("ok") {
                    errors.push(format!("SQLite integrity_check returned '{status}'"));
                }
                status
            }
            Err(err) => {
                errors.push(format!("SQLite integrity_check failed: {err}"));
                "error".to_string()
            }
        },
        None => {
            errors.push("missing aimp-state.db in backup archive".into());
            "missing".to_string()
        }
    };

    let (audit_verified, audit_records) = match map.get("aimp-audit.jsonl") {
        Some(audit_bytes) => match parse_audit_jsonl(audit_bytes) {
            Ok(records) => {
                let count = records.len();
                let head = records
                    .last()
                    .map_or(aimp_supervisor::GENESIS_HASH, |r| r.entry_hash.as_str());
                if manifest.audit_records != count || manifest.audit_head_hash != head {
                    errors.push("audit head or count differs from manifest".into());
                    (false, count)
                } else {
                    match AuditLedger::verify_records(&records) {
                        Ok(_) => (true, count),
                        Err(err) => {
                            errors.push(format!("audit hash chain invalid: {err}"));
                            (false, count)
                        }
                    }
                }
            }
            Err(err) => {
                errors.push(err);
                (false, 0)
            }
        },
        None => {
            errors.push("missing aimp-audit.jsonl in backup archive".into());
            (false, 0)
        }
    };

    ControlPlaneBackupVerifyReport {
        ok: errors.is_empty(),
        filename: filename.to_string(),
        sha256: archive_sha,
        sqlite_integrity,
        audit_verified,
        audit_records,
        verified_entries,
        errors,
    }
}

/// Offline restore of a verified control-plane backup archive onto target Kernel files.
/// Validates the archive FIRST, preserves safety copies of existing live files, and cleans up
/// stale SQLite `-wal` / `-shm` sidecars so the restored DB opens cleanly.
pub fn restore_backup_archive(
    archive_path: &Path,
    db_path: &Path,
    audit_path: &Path,
    schedules_path: &Path,
    overrides_path: &Path,
    force: bool,
) -> Result<ControlPlaneRestoreReport, String> {
    let archive_bytes =
        std::fs::read(archive_path).map_err(|e| format!("failed to read archive: {e}"))?;
    let fname = archive_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("backup.zip");
    let verify = verify_backup_archive_bytes(fname, &archive_bytes);
    if !verify.ok {
        return Err(format!(
            "backup verification failed: {}",
            verify.errors.join("; ")
        ));
    }

    let entries: HashMap<String, Vec<u8>> =
        read_zip_archive(&vault::decode(fname, &archive_bytes)?)?
            .into_iter()
            .collect();
    let manifest: ControlPlaneBackupManifest =
        serde_json::from_slice(&entries["manifest.json"]).map_err(|e| e.to_string())?;

    let sidecar = |suffix: &str| {
        let mut name = db_path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let wal = sidecar("-wal");
    let shm = sidecar("-shm");
    let journal = sidecar("-journal");
    let lock = sidecar(".aimp-lock");
    let targets = [
        (db_path, entries.get("aimp-state.db")),
        (audit_path, entries.get("aimp-audit.jsonl")),
        (schedules_path, entries.get("aimp-schedules.json")),
        (overrides_path, entries.get("aimp.overrides.json")),
        (wal.as_path(), None),
        (shm.as_path(), None),
        (journal.as_path(), None),
    ];
    let parent = |path: &Path| {
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };
    let mut paths = HashSet::new();
    for path in targets
        .iter()
        .map(|(p, _)| *p)
        .chain([archive_path, lock.as_path()])
    {
        std::fs::create_dir_all(parent(path)).map_err(|e| e.to_string())?;
        let file_name = path.file_name().ok_or("missing restore file name")?;
        let resolved = parent(path)
            .canonicalize()
            .map_err(|e| e.to_string())?
            .join(file_name);
        let key = if cfg!(windows) {
            resolved.to_string_lossy().to_lowercase()
        } else {
            resolved.to_string_lossy().into_owned()
        };
        if !paths.insert(key) {
            return Err("restore paths must be distinct".into());
        }
        match std::fs::symlink_metadata(path) {
            Ok(meta) if !meta.is_file() => {
                return Err(format!("unsafe restore target {}", path.display()))
            }
            Ok(_) if !force && path != archive_path && path != lock => return Err(
                "restore would overwrite existing data; stop the Kernel and explicitly use --force"
                    .into(),
            ),
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
    }
    let _guard = SqliteStateStore::lifetime_lock(db_path, true)
        .map_err(|e| format!("offline restore requires a stopped Kernel: {e}"))?;
    // Stage every file on its destination volume before moving any live file.
    let mut staged = Vec::new();
    for (path, data) in &targets {
        if let Some(data) = data {
            let mut file =
                tempfile::NamedTempFile::new_in(parent(path)).map_err(|e| e.to_string())?;
            file.write_all(data)
                .and_then(|()| file.as_file().sync_all())
                .map_err(|e| e.to_string())?;
            staged.push((*path, file));
        }
    }
    let stamp = format!(
        "{}-{}",
        Utc::now().format("%Y%m%d-%H%M%S"),
        Uuid::new_v4().simple()
    );
    let mut saved = Vec::new();
    let mut installed = Vec::new();
    let result = (|| -> std::io::Result<()> {
        for (path, _) in &targets {
            if path.try_exists()? {
                if !force {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                let mut name = path.as_os_str().to_owned();
                name.push(format!(".pre-restore.{stamp}"));
                let backup = PathBuf::from(name);
                std::fs::rename(path, &backup)?;
                saved.push((*path, backup));
            }
        }
        for (path, file) in staged {
            file.persist_noclobber(path).map_err(|err| err.error)?;
            installed.push(path);
        }
        Ok(())
    })();
    if let Err(err) = result {
        let mut failures = Vec::new();
        for path in installed.iter().rev() {
            if let Err(e) = std::fs::remove_file(path) {
                failures.push(e.to_string());
            }
        }
        for (path, bak) in saved.iter().rev() {
            if let Err(e) = std::fs::rename(bak, path) {
                failures.push(format!("{}: {e}", bak.display()));
            }
        }
        return Err(format!(
            "restore failed: {err}; rollback errors: {failures:?}"
        ));
    }
    let pre_restore_backups = saved
        .into_iter()
        .map(|(_, p)| p.display().to_string())
        .collect();
    let restored_files = installed
        .into_iter()
        .map(|p| p.display().to_string())
        .collect();
    Ok(ControlPlaneRestoreReport {
        backup_id: manifest.backup_id,
        restored_files,
        pre_restore_backups,
        sqlite_integrity: verify.sqlite_integrity,
        audit_records: verify.audit_records,
    })
}

impl KernelEngine {
    /// CLI backup must never run process recovery or create a missing source database.
    pub fn open_backup_source(db: &Path, audit: &Path) -> Result<Self, KernelError> {
        let store = SqliteStateStore::offline_backup_source(db).map_err(|e| {
            KernelError::InvalidConfig(format!(
                "offline backup requires an existing database and a stopped Kernel: {e}"
            ))
        })?;
        if !audit.is_file() {
            return Err(KernelError::InvalidConfig("missing audit file".into()));
        }
        let ledger =
            AuditLedger::open_file(audit).map_err(|e| KernelError::InvalidConfig(e.to_string()))?;
        let mut engine = Self::new(ledger, None, "backup-cli");
        let inner = std::sync::Arc::get_mut(&mut engine.inner).expect("new kernel has no clones");
        inner.store = Some(store);
        let path = Path::new("aimp-schedules.json");
        if path.try_exists().map_err(crate::StoreError::from)? {
            let bytes = std::fs::read(path).map_err(crate::StoreError::from)?;
            serde_json::from_slice::<Vec<crate::ScheduledJob>>(&bytes)
                .map_err(crate::StoreError::from)?;
        }
        inner.schedules = crate::ScheduleRegistry::open_file(path);
        Ok(engine)
    }

    pub fn backup_directory(&self) -> PathBuf {
        if let Some(dir) = self.inner.backup_dir.read().unwrap().clone() {
            return dir;
        }
        if let Some(store) = &self.inner.store {
            let label = store.path_label();
            if label != ":memory:" {
                return Path::new(label)
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join("backups");
            }
        }
        self.inner.deliverables_root.join("_aimp_local_backups")
    }

    pub fn set_backup_directory(&self, dir: impl Into<PathBuf>) {
        *self.inner.backup_dir.write().unwrap() = Some(dir.into());
        *self.inner.latest_backup.write().unwrap() = None;
    }

    /// Creates a consistent, verified control-plane `.zip` backup (SQLite snapshot + audit ledger
    /// + schedules + overrides), stores it locally, and optionally mirrors it to NAS/OSS.
    pub async fn create_control_plane_backup(
        &self,
        upload_to_oss: bool,
        label: Option<String>,
        actor: &str,
    ) -> Result<ControlPlaneBackupInfo, KernelError> {
        self.create_backup(upload_to_oss, label, actor, false, false)
            .await
    }

    pub async fn create_backup(
        &self,
        upload_to_oss: bool,
        label: Option<String>,
        actor: &str,
        encrypt: bool,
        automatic: bool,
    ) -> Result<ControlPlaneBackupInfo, KernelError> {
        let key = if encrypt || automatic {
            Some(vault::key().map_err(KernelError::InvalidConfig)?)
        } else {
            None
        };
        self.write_backup(upload_to_oss, label, actor, key, automatic)
            .await
    }

    pub(super) async fn write_backup(
        &self,
        upload_to_oss: bool,
        label: Option<String>,
        actor: &str,
        key: Option<[u8; 32]>,
        automatic: bool,
    ) -> Result<ControlPlaneBackupInfo, KernelError> {
        if self.supervisor.is_some() {
            return Err(KernelError::ExecutionDenied);
        }
        let _writer = self.inner.operations.writer.lock().await;
        let store = self.inner.store.as_ref().ok_or_else(|| {
            KernelError::InvalidConfig(
                "control-plane backup requires an active SQLite store".into(),
            )
        })?;
        let (db_bytes, audit_records_vec) = {
            let _schedule = self.inner.schedule_lock.lock().unwrap();
            if !store.backup_source && !self.flush_governance() {
                return Err(KernelError::InvalidConfig(
                    "审计文件不可写，请先恢复审计并补记".into(),
                ));
            }
            (store.snapshot_to_bytes()?, self.inner.audit.records())
        };
        let (_, graphs_total, processes_total) = SqliteStateStore::inspect_snapshot(&db_bytes)?;
        let audit_bytes = serialize_audit_jsonl(&audit_records_vec)?;
        let audit_head_hash = audit_records_vec
            .last()
            .map(|r| r.entry_hash.clone())
            .unwrap_or_else(|| aimp_supervisor::GENESIS_HASH.to_string());

        let mut payload_files: Vec<(String, Vec<u8>)> = vec![
            ("aimp-state.db".into(), db_bytes),
            ("aimp-audit.jsonl".into(), audit_bytes),
        ];

        let schedules_json = serde_json::to_vec_pretty(&self.inner.schedules.list())
            .map_err(crate::StoreError::from)?;
        payload_files.push(("aimp-schedules.json".into(), schedules_json));

        if let Some(ov_path) = self.inner.overrides_path.read().unwrap().clone() {
            if ov_path.try_exists().map_err(crate::StoreError::from)? {
                let ov_bytes = std::fs::read(&ov_path).map_err(crate::StoreError::from)?;
                let ov: super::RuntimeOverrides =
                    serde_json::from_slice(&ov_bytes).map_err(crate::StoreError::from)?;
                payload_files.push((
                    "aimp.overrides.json".into(),
                    serde_json::to_vec(&ov).map_err(crate::StoreError::from)?,
                ));
            }
        }

        let entries: Vec<BackupEntryHash> = payload_files
            .iter()
            .map(|(path, data)| BackupEntryHash {
                path: path.clone(),
                size_bytes: data.len() as u64,
                sha256: sha256_hex(data),
            })
            .collect();

        let backup_id = Uuid::new_v4();
        let created_at = Utc::now();
        let accounts_total = self
            .inner
            .accounts
            .read()
            .unwrap()
            .as_ref()
            .map_or(0, |m| m.len());

        let clean_label = label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(48).collect::<String>());

        let manifest = ControlPlaneBackupManifest {
            version: 1,
            backup_id,
            created_at,
            label: clean_label.clone(),
            audit_head_hash,
            audit_records: audit_records_vec.len(),
            graphs_total,
            processes_total,
            accounts_total,
            entries,
        };
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| KernelError::InvalidConfig(format!("manifest encode failed: {e}")))?;
        payload_files.insert(0, ("manifest.json".into(), manifest_bytes));

        let zip_bytes = build_zip_archive(&payload_files);
        drop(payload_files);
        let verified = verify_backup_archive_bytes("snapshot.zip", &zip_bytes);
        if !verified.ok {
            return Err(KernelError::InvalidConfig(verified.errors.join(", ")));
        }
        let encrypted = key.is_some();
        let archive = if let Some(k) = key {
            let sealed = vault::seal(zip_bytes, &k).map_err(KernelError::InvalidConfig)?;
            let check = vault::open(&sealed, &k).map_err(KernelError::InvalidConfig)?;
            if sha256_hex(&check) != verified.sha256 {
                return Err(KernelError::InvalidConfig("加密后校验失败".into()));
            }
            sealed
        } else {
            zip_bytes
        };
        let zip_sha = sha256_hex(&archive);
        let suffix = if encrypted { "aimpbak" } else { "zip" };
        let prefix = if automatic { "auto-" } else { "" };
        let filename = format!(
            "aimp-backup-{prefix}{}-{}.{suffix}",
            created_at.format("%Y%m%d-%H%M%S"),
            &backup_id.simple().to_string()[..8]
        );

        let dir = self.backup_directory();
        std::fs::create_dir_all(&dir).map_err(|e| {
            KernelError::InvalidConfig(format!("failed to create backup directory: {e}"))
        })?;
        let local_path = dir.join(&filename);
        let mut staged = tempfile::NamedTempFile::new_in(&dir).map_err(crate::StoreError::from)?;
        staged
            .write_all(&archive)
            .and_then(|()| staged.as_file().sync_all())
            .map_err(crate::StoreError::from)?;
        staged
            .persist_noclobber(&local_path)
            .map_err(|e| crate::StoreError::from(e.error))?;

        let oss_uri = if upload_to_oss {
            let key = format!("_aimp_backups/{filename}");
            match self
                .object_store()
                .put_object(
                    &key,
                    &archive,
                    if encrypted {
                        "application/octet-stream"
                    } else {
                        "application/zip"
                    },
                )
                .await
            {
                Ok(uri) => Some(uri),
                Err(err) => {
                    tracing::warn!(%filename, %err, "control-plane backup NAS/OSS mirror upload failed");
                    None
                }
            }
        } else {
            None
        };

        let info = ControlPlaneBackupInfo {
            readable: true,
            encrypted,
            automatic,
            backup_id,
            filename: filename.clone(),
            created_at,
            label: clean_label,
            size_bytes: archive.len() as u64,
            sha256: zip_sha.clone(),
            audit_records: audit_records_vec.len(),
            graphs_total,
            processes_total,
            oss_uri: oss_uri.clone(),
            local_path: local_path.display().to_string(),
        };

        *self.inner.latest_backup.write().unwrap() = Some(info.clone());

        let event = AuditEvent::ControlPlaneBackupCreated {
            backup_id,
            filename,
            size_bytes: info.size_bytes,
            sha256: zip_sha,
            uploaded_to_oss: oss_uri
                .as_deref()
                .is_some_and(|uri| uri.starts_with("oss://")),
        };
        if !store.backup_source {
            self.persist_governance(&[], &[], actor, &event)?;
        }

        Ok(info)
    }

    pub fn list_control_plane_backups(&self) -> Vec<ControlPlaneBackupInfo> {
        let dir = self.backup_directory();
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let Some(filename) = path
                .file_name()
                .and_then(|s| s.to_str())
                .map(ToString::to_string)
            else {
                continue;
            };
            if safe_backup_filename(&filename).is_err() {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let sha256 = sha256_hex(&bytes);
            let encrypted = vault::encrypted(&bytes);
            let manifest = vault::decode(&filename, &bytes)
                .ok()
                .and_then(|zip| read_zip_archive(&zip).ok())
                .and_then(|items| items.into_iter().find(|(k, _)| k == "manifest.json"))
                .and_then(|(_, data)| {
                    serde_json::from_slice::<ControlPlaneBackupManifest>(&data).ok()
                });
            if let Some(m) = manifest {
                out.push(ControlPlaneBackupInfo {
                    readable: true,
                    encrypted,
                    automatic: filename.starts_with("aimp-backup-auto-"),
                    backup_id: m.backup_id,
                    filename,
                    created_at: m.created_at,
                    label: m.label,
                    size_bytes: bytes.len() as u64,
                    sha256,
                    audit_records: m.audit_records,
                    graphs_total: m.graphs_total,
                    processes_total: m.processes_total,
                    oss_uri: None,
                    local_path: path.display().to_string(),
                });
            } else if encrypted || filename.ends_with(".aimpbak") {
                // Keep ciphertext downloadable after key rotation. Never use these
                // placeholder counters as a verified snapshot or retention receipt.
                out.push(ControlPlaneBackupInfo {
                    readable: false,
                    encrypted: true,
                    automatic: filename.starts_with("aimp-backup-auto-"),
                    backup_id: Uuid::nil(),
                    filename,
                    created_at: entry
                        .metadata()
                        .and_then(|m| m.modified())
                        .map(DateTime::<Utc>::from)
                        .unwrap_or_default(),
                    label: None,
                    size_bytes: bytes.len() as u64,
                    sha256,
                    audit_records: 0,
                    graphs_total: 0,
                    processes_total: 0,
                    oss_uri: None,
                    local_path: path.display().to_string(),
                });
            }
        }
        out.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        out
    }

    pub fn latest_control_plane_backup(&self) -> Option<ControlPlaneBackupInfo> {
        if let Some(cached) = self.inner.latest_backup.read().unwrap().clone() {
            if std::fs::symlink_metadata(&cached.local_path)
                .is_ok_and(|m| m.is_file() && m.len() == cached.size_bytes)
            {
                return Some(cached);
            }
        }
        let latest = self
            .list_control_plane_backups()
            .into_iter()
            .find(|b| b.readable);
        *self.inner.latest_backup.write().unwrap() = latest.clone();
        latest
    }

    pub fn read_control_plane_backup_bytes(&self, filename: &str) -> Result<Vec<u8>, KernelError> {
        let safe = safe_backup_filename(filename)?;
        let path = self.backup_directory().join(safe);
        if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
            return Err(KernelError::InvalidConfig(
                "backup missing or unsafe".into(),
            ));
        }
        std::fs::read(&path)
            .map_err(|_| KernelError::InvalidConfig(format!("backup '{safe}' not found")))
    }

    pub fn verify_control_plane_backup(
        &self,
        filename: &str,
    ) -> Result<ControlPlaneBackupVerifyReport, KernelError> {
        let safe = safe_backup_filename(filename)?;
        let bytes = self.read_control_plane_backup_bytes(safe)?;
        Ok(verify_backup_archive_bytes(safe, &bytes))
    }
}
