use crate::engine::PendingHumanApproval;
use crate::milestone::MilestoneProject;
use aimp_proto::{NodeInfo, ProcessId, ProcessRecord, TaskGraph, TaskUnit};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRecord {
    #[serde(default)]
    pub owner_id: Option<String>,
    pub timestamp: DateTime<Utc>,
    pub graph_id: Option<Uuid>,
    pub task_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub tier: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
    pub estimated_cost_usd: f64,
}

pub struct PersistedSnapshot {
    pub pending_approvals: HashMap<Uuid, PendingHumanApproval>,
    pub milestones: HashMap<Uuid, MilestoneProject>,
    pub archived_graphs: HashSet<Uuid>,
    pub graphs: HashMap<Uuid, TaskGraph>,
    pub processes: HashMap<ProcessId, ProcessRecord>,
    pub task_units: HashMap<ProcessId, TaskUnit>,
    pub nodes_history: Vec<NodeInfo>,
    pub usage_records: Vec<UsageRecord>,
    pub worker_permits: Vec<(String, i64)>,
}

/// WAL-backed SQLite persistence layer for the AIMP Kernel OS state machine & cost ledger.
#[derive(Clone)]
pub struct SqliteStateStore {
    path_label: String,
    conn: Arc<Mutex<Connection>>,
}

impl SqliteStateStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path_buf: PathBuf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(&path_buf)?;
        Self::init_schema(&conn)?;
        Ok(Self {
            path_label: path_buf.display().to_string(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(&conn)?;
        Ok(Self {
            path_label: ":memory:".to_string(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn path_label(&self) -> &str {
        &self.path_label
    }

    /// Returns total on-disk bytes of the SQLite database (+ WAL sidecar if present), or 0 for in-memory.
    pub fn db_file_size_bytes(&self) -> u64 {
        if self.path_label.contains("memory") {
            return 0;
        }
        let main_sz = std::fs::metadata(&self.path_label)
            .map(|m| m.len())
            .unwrap_or(0);
        let wal_sz = std::fs::metadata(format!("{}-wal", self.path_label))
            .map(|m| m.len())
            .unwrap_or(0);
        main_sz + wal_sz
    }

    /// Checkpoints WAL and runs SQLite VACUUM to physically reclaim disk pages after offloading outputs.
    pub fn vacuum(&self) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
        Ok(())
    }

    fn init_schema(conn: &Connection) -> Result<(), StoreError> {
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS graphs (
                graph_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS archived_graphs (
                graph_id TEXT PRIMARY KEY REFERENCES graphs(graph_id)
            );

            CREATE TABLE IF NOT EXISTS processes (
                process_id TEXT PRIMARY KEY,
                graph_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                state TEXT NOT NULL,
                attempt INTEGER NOT NULL,
                record_json TEXT NOT NULL,
                task_unit_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_processes_graph ON processes(graph_id);

            CREATE TABLE IF NOT EXISTS nodes_history (
                node_id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                info_json TEXT NOT NULL,
                last_seen TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS usage_ledger (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp TEXT NOT NULL,
                graph_id TEXT,
                task_id TEXT,
                provider TEXT NOT NULL,
                model TEXT NOT NULL,
                tier TEXT NOT NULL,
                prompt_tokens INTEGER NOT NULL,
                completion_tokens INTEGER NOT NULL,
                latency_ms INTEGER NOT NULL,
                estimated_cost_usd REAL NOT NULL,
                owner_id TEXT
            );
            ",
        )?;

        // v3 tracked only graph IDs. Backfill once, so a future graph cannot claim
        // unrelated planning calls merely by reusing an unsubmitted preview's UUID.
        let tx = conn.unchecked_transaction()?;
        let has_owner: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('usage_ledger') WHERE name='owner_id')",
            [],
            |row| row.get(0),
        )?;
        if !has_owner {
            tx.execute_batch(
                "ALTER TABLE usage_ledger ADD COLUMN owner_id TEXT;
                 UPDATE usage_ledger SET owner_id = (
                     SELECT json_extract(payload_json, '$.owner_id') FROM graphs
                     WHERE graphs.graph_id = usage_ledger.graph_id
                 );",
            )?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS worker_permits (
                owner_id TEXT NOT NULL,
                granted_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS worker_permits_time ON worker_permits(granted_ms);
            CREATE TABLE IF NOT EXISTS pending_approvals (
                request_id TEXT PRIMARY KEY,
                process_id TEXT NOT NULL UNIQUE REFERENCES processes(process_id),
                payload_json TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS milestone_projects (
                project_id TEXT PRIMARY KEY,
                allow_execution INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );",
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES ('schema_version', '6')",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A graph, its owner and its initial processes become durable together.
    pub fn save_submission(
        &self,
        graph: &TaskGraph,
        records: &[ProcessRecord],
    ) -> Result<(), StoreError> {
        self.save_stage_submission(graph, records, None)
    }

    pub(crate) fn save_stage_submission(
        &self,
        graph: &TaskGraph,
        records: &[ProcessRecord],
        project: Option<&MilestoneProject>,
    ) -> Result<(), StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(project) = project {
            Self::upsert_project(&tx, project)?;
        }
        tx.execute(
            "INSERT INTO graphs (graph_id, title, payload_json, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![graph.graph_id.to_string(), graph.title, serde_json::to_string(graph)?, graph.created_at.to_rfc3339()],
        )?;
        for (record, unit) in records.iter().zip(&graph.units) {
            tx.execute(
                "INSERT INTO processes
                 (process_id, graph_id, task_id, state, attempt, record_json, task_unit_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    record.process_id.to_string(),
                    record.graph_id.to_string(),
                    record.task_id,
                    format!("{:?}", record.state),
                    record.attempt,
                    serde_json::to_string(record)?,
                    serde_json::to_string(unit)?,
                    record.updated_at.to_rfc3339(),
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn upsert_project(conn: &Connection, project: &MilestoneProject) -> Result<(), StoreError> {
        conn.execute(
            "INSERT INTO milestone_projects (project_id,allow_execution,payload_json)
             VALUES (?1,?2,?3) ON CONFLICT(project_id) DO UPDATE SET
             allow_execution=excluded.allow_execution,payload_json=excluded.payload_json",
            params![
                project.project_id.to_string(),
                project.allow_execution,
                serde_json::to_string(project)?
            ],
        )?;
        Ok(())
    }

    pub(crate) fn save_project(&self, project: &MilestoneProject) -> Result<(), StoreError> {
        Self::upsert_project(&self.conn.lock().unwrap(), project)
    }

    pub fn mark_archived(&self, id: Uuid) -> Result<(), StoreError> {
        self.conn.lock().unwrap().execute(
            "INSERT OR IGNORE INTO archived_graphs (graph_id) VALUES (?1)",
            [id.to_string()],
        )?;
        Ok(())
    }

    pub fn update_process_record(&self, record: &ProcessRecord) -> Result<(), StoreError> {
        self.save_process_and_approval(record, None)
    }

    pub(crate) fn save_process_and_approval(
        &self,
        record: &ProcessRecord,
        pending: Option<&PendingHumanApproval>,
    ) -> Result<(), StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        if let Some(approval) = pending {
            tx.execute(
                "INSERT INTO pending_approvals (request_id,process_id,payload_json) VALUES (?1,?2,?3)",
                params![approval.request_id.to_string(), record.process_id.to_string(), serde_json::to_string(approval)?],
            )?;
        } else if record.state != aimp_proto::ProcessState::WaitingApproval {
            tx.execute(
                "DELETE FROM pending_approvals WHERE process_id=?1",
                [record.process_id.to_string()],
            )?;
        }
        let record_json = serde_json::to_string(record)?;
        let state = format!("{:?}", record.state);
        let updated = tx.execute(
            "UPDATE processes
             SET state = ?2, attempt = ?3, record_json = ?4, updated_at = ?5
             WHERE process_id = ?1",
            params![
                record.process_id.to_string(),
                state,
                record.attempt,
                record_json,
                record.updated_at.to_rfc3339()
            ],
        )?;
        if updated != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows.into());
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_node_snapshot(&self, info: &NodeInfo) -> Result<(), StoreError> {
        let info_json = serde_json::to_string(info)?;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT OR REPLACE INTO nodes_history (node_id, name, info_json, last_seen)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                info.node_id,
                info.name,
                info_json,
                info.last_heartbeat.to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub(crate) fn record_worker_permit(&self, owner: &str, now_ms: i64) -> Result<(), StoreError> {
        let mut conn = self.conn.lock().unwrap();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM worker_permits WHERE granted_ms <= ?1", [now_ms - 60_000])?;
        tx.execute("INSERT INTO worker_permits(owner_id, granted_ms) VALUES (?1, ?2)", params![owner, now_ms])?;
        tx.commit()?;
        Ok(())
    }

    pub fn record_usage(&self, rec: &UsageRecord) -> Result<(), StoreError> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO usage_ledger
             (timestamp, graph_id, task_id, provider, model, tier, prompt_tokens, completion_tokens, latency_ms, estimated_cost_usd, owner_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                rec.timestamp.to_rfc3339(),
                rec.graph_id.map(|u| u.to_string()),
                rec.task_id,
                rec.provider,
                rec.model,
                rec.tier,
                rec.prompt_tokens as i64,
                rec.completion_tokens as i64,
                rec.latency_ms as i64,
                rec.estimated_cost_usd,
                rec.owner_id
            ],
        )?;
        Ok(())
    }

    pub(crate) fn node_registry(&self) -> Result<Option<String>, StoreError> {
        use rusqlite::OptionalExtension;
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT value FROM meta WHERE key = 'node_registry_v1'",
            [],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn save_node_registry(&self, data: &str) -> Result<(), StoreError> {
        self.conn.lock().unwrap().execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('node_registry_v1', ?1)",
            [data],
        )?;
        Ok(())
    }

    pub(crate) fn account_directory(&self) -> Result<Option<String>, StoreError> {
        use rusqlite::OptionalExtension;
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT value FROM meta WHERE key = 'supervisor_directory_v1'",
            [],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn save_account_directory(&self, data: &str) -> Result<(), StoreError> {
        self.conn.lock().unwrap().execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('supervisor_directory_v1', ?1)",
            [data],
        )?;
        Ok(())
    }

    pub(crate) fn supervisor_groups(&self) -> Result<Option<String>, StoreError> {
        use rusqlite::OptionalExtension;
        Ok(self.conn.lock().unwrap().query_row(
            "SELECT value FROM meta WHERE key = 'supervisor_groups_v1'",
            [],
            |row| row.get(0),
        ).optional()?)
    }

    pub(crate) fn save_supervisor_groups(&self, data: &str) -> Result<(), StoreError> {
        self.conn.lock().unwrap().execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('supervisor_groups_v1', ?1)",
            [data],
        )?;
        Ok(())
    }

    pub fn load_all(&self) -> Result<PersistedSnapshot, StoreError> {
        let conn = self.conn.lock().unwrap();

        let mut graphs = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT payload_json FROM graphs")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let raw = row?;
                let g: TaskGraph = serde_json::from_str(&raw)?;
                graphs.insert(g.graph_id, g);
            }
        }

        let mut processes = HashMap::new();
        let mut task_units = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT record_json, task_unit_json FROM processes")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (rec_raw, unit_raw) = row?;
                let rec: ProcessRecord = serde_json::from_str(&rec_raw)?;
                let unit: TaskUnit = serde_json::from_str(&unit_raw)?;
                let pid = rec.process_id;
                processes.insert(pid, rec);
                task_units.insert(pid, unit);
            }
        }

        let mut nodes_history = Vec::new();
        {
            let mut stmt = conn.prepare("SELECT info_json FROM nodes_history")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            for row in rows {
                let raw = row?;
                let info: NodeInfo = serde_json::from_str(&raw)?;
                nodes_history.push(info);
            }
        }

        let mut usage_records = Vec::new();
        {
            let mut stmt = conn.prepare(
                "SELECT timestamp, graph_id, task_id, provider, model, tier, prompt_tokens, completion_tokens, latency_ms, estimated_cost_usd, owner_id
                 FROM usage_ledger ORDER BY id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let ts_str: String = row.get(0)?;
                let gid_str: Option<String> = row.get(1)?;
                let timestamp = DateTime::parse_from_rfc3339(&ts_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now());
                let graph_id = gid_str.and_then(|s| Uuid::parse_str(&s).ok());
                Ok(UsageRecord {
                    timestamp,
                    graph_id,
                    task_id: row.get(2)?,
                    provider: row.get(3)?,
                    model: row.get(4)?,
                    tier: row.get(5)?,
                    prompt_tokens: row.get::<_, i64>(6)?.max(0) as u64,
                    completion_tokens: row.get::<_, i64>(7)?.max(0) as u64,
                    latency_ms: row.get::<_, i64>(8)?.max(0) as u64,
                    estimated_cost_usd: row.get(9)?,
                    owner_id: row.get(10)?,
                })
            })?;
            for row in rows {
                usage_records.push(row?);
            }
        }

        let mut archived_graphs = HashSet::new();
        let mut stmt = conn.prepare("SELECT graph_id FROM archived_graphs")?;
        for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
            if let Ok(id) = Uuid::parse_str(&row?) {
                archived_graphs.insert(id);
            }
        }
        let mut pending_approvals = HashMap::new();
        let mut stmt = conn.prepare("SELECT payload_json FROM pending_approvals")?;
        for row in stmt.query_map([], |row| row.get::<_, String>(0))? {
            let mut pending: PendingHumanApproval = serde_json::from_str(&row?)?;
            if processes.get(&pending.process_id).is_some_and(|p| {
                p.state == aimp_proto::ProcessState::WaitingApproval
                    && p.graph_id == pending.graph_id
                    && p.task_id == pending.task_id
            }) {
                // The original WebSocket and its in-memory reply channel are gone.
                pending.detached = true;
                pending_approvals.insert(pending.request_id, pending);
            }
        }
        let mut milestones = HashMap::new();
        let mut stmt =
            conn.prepare("SELECT payload_json,allow_execution FROM milestone_projects")?;
        for row in stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })? {
            let (payload, allowed) = row?;
            let mut project: MilestoneProject = serde_json::from_str(&payload)?;
            project.allow_execution = allowed;
            milestones.insert(project.project_id, project);
        }
        let mut stmt = conn.prepare(
            "SELECT owner_id, granted_ms FROM worker_permits WHERE granted_ms > ?1 ORDER BY granted_ms"
        )?;
        let worker_permits = stmt.query_map([Utc::now().timestamp_millis() - 60_000], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?.collect::<Result<Vec<_>, _>>()?;
        Ok(PersistedSnapshot {
            worker_permits,
            pending_approvals,
            milestones,
            archived_graphs,
            graphs,
            processes,
            task_units,
            nodes_history,
            usage_records,
        })
    }
}
