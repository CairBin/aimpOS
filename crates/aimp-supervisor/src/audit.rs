use aimp_proto::{AuditEvent, AuditRecord};
use chrono::Utc;
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use thiserror::Error;
use uuid::Uuid;

pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

#[derive(Debug, Error)]
pub enum AuditError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("audit chain broken at seq {seq}: expected {expected}, found {actual}")]
    BrokenChain {
        seq: u64,
        expected: String,
        actual: String,
    },
}

struct LedgerInner {
    path: Option<PathBuf>,
    next_seq: u64,
    last_hash: String,
    records: Vec<AuditRecord>,
}

/// Append-only SHA-256 hash-chained audit ledger for tamper-evident observability and replay.
#[derive(Clone)]
pub struct AuditLedger {
    inner: Arc<Mutex<LedgerInner>>,
}

impl AuditLedger {
    pub fn in_memory() -> Self {
        Self {
            inner: Arc::new(Mutex::new(LedgerInner {
                path: None,
                next_seq: 1,
                last_hash: GENESIS_HASH.to_string(),
                records: Vec::new(),
            })),
        }
    }

    pub fn open_file(path: impl AsRef<Path>) -> Result<Self, AuditError> {
        let path_buf = path.as_ref().to_path_buf();
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let existing = if path_buf.exists() {
            Self::verify_file(&path_buf)?
        } else {
            Vec::new()
        };

        let next_seq = existing.last().map(|r| r.seq + 1).unwrap_or(1);
        let last_hash = existing
            .last()
            .map(|r| r.entry_hash.clone())
            .unwrap_or_else(|| GENESIS_HASH.to_string());

        Ok(Self {
            inner: Arc::new(Mutex::new(LedgerInner {
                path: Some(path_buf),
                next_seq,
                last_hash,
                records: existing,
            })),
        })
    }

    pub fn compute_hash(
        prev_hash: &str,
        seq: u64,
        timestamp_rfc3339: &str,
        graph_id: Option<Uuid>,
        task_id: Option<&str>,
        actor: &str,
        event: &AuditEvent,
    ) -> Result<String, AuditError> {
        let event_json = serde_json::to_string(event)?;
        let mut hasher = Sha256::new();
        hasher.update(prev_hash.as_bytes());
        hasher.update(b"|");
        hasher.update(seq.to_string().as_bytes());
        hasher.update(b"|");
        hasher.update(timestamp_rfc3339.as_bytes());
        hasher.update(b"|");
        if let Some(gid) = graph_id {
            hasher.update(gid.to_string().as_bytes());
        }
        hasher.update(b"|");
        if let Some(tid) = task_id {
            hasher.update(tid.as_bytes());
        }
        hasher.update(b"|");
        hasher.update(actor.as_bytes());
        hasher.update(b"|");
        hasher.update(event_json.as_bytes());

        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(hex)
    }

    pub fn append(
        &self,
        graph_id: Option<Uuid>,
        task_id: Option<String>,
        actor: impl Into<String>,
        event: AuditEvent,
    ) -> Result<AuditRecord, AuditError> {
        let actor = actor.into();
        let mut guard = self.inner.lock().unwrap();
        let seq = guard.next_seq;
        let timestamp = Utc::now();
        let prev_hash = guard.last_hash.clone();
        let entry_hash = Self::compute_hash(
            &prev_hash,
            seq,
            &timestamp.to_rfc3339(),
            graph_id,
            task_id.as_deref(),
            &actor,
            &event,
        )?;

        let record = AuditRecord {
            seq,
            timestamp,
            graph_id,
            task_id,
            actor,
            event,
            prev_hash,
            entry_hash: entry_hash.clone(),
        };

        if let Some(path) = &guard.path {
            let mut file = OpenOptions::new().create(true).append(true).open(path)?;
            let line = serde_json::to_string(&record)?;
            writeln!(file, "{line}")?;
            file.flush()?;
        }

        guard.next_seq += 1;
        guard.last_hash = entry_hash;
        guard.records.push(record.clone());
        Ok(record)
    }

    /// Used for replay of durable governance events carrying unique revision IDs.
    pub fn contains_event(&self, event: &AuditEvent) -> bool {
        self.inner
            .lock()
            .unwrap()
            .records
            .iter()
            .rev()
            .any(|r| &r.event == event)
    }

    pub fn records(&self) -> Vec<AuditRecord> {
        self.inner.lock().unwrap().records.clone()
    }

    pub fn replay_task(&self, task_id: &str) -> Vec<AuditRecord> {
        self.inner
            .lock()
            .unwrap()
            .records
            .iter()
            .filter(|r| r.task_id.as_deref() == Some(task_id))
            .cloned()
            .collect()
    }

    pub fn verify_records(records: &[AuditRecord]) -> Result<usize, AuditError> {
        let mut expected_prev = GENESIS_HASH.to_string();
        for (idx, record) in records.iter().enumerate() {
            let expected_seq = (idx + 1) as u64;
            if record.seq != expected_seq {
                return Err(AuditError::BrokenChain {
                    seq: record.seq,
                    expected: format!("seq={expected_seq}"),
                    actual: format!("seq={}", record.seq),
                });
            }
            if record.prev_hash != expected_prev {
                return Err(AuditError::BrokenChain {
                    seq: record.seq,
                    expected: expected_prev,
                    actual: record.prev_hash.clone(),
                });
            }
            let recomputed = Self::compute_hash(
                &record.prev_hash,
                record.seq,
                &record.timestamp.to_rfc3339(),
                record.graph_id,
                record.task_id.as_deref(),
                &record.actor,
                &record.event,
            )?;
            if record.entry_hash != recomputed {
                return Err(AuditError::BrokenChain {
                    seq: record.seq,
                    expected: recomputed,
                    actual: record.entry_hash.clone(),
                });
            }
            expected_prev = record.entry_hash.clone();
        }
        Ok(records.len())
    }

    pub fn verify_file(path: impl AsRef<Path>) -> Result<Vec<AuditRecord>, AuditError> {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        let mut records = Vec::new();
        for line in reader.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            records.push(serde_json::from_str::<AuditRecord>(&line)?);
        }
        Self::verify_records(&records)?;
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn hash_chain_verifies_and_detects_tampering() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("audit.jsonl");
        let ledger = AuditLedger::open_file(&path).unwrap();

        ledger
            .append(
                None,
                Some("t1".into()),
                "kernel",
                AuditEvent::GraphSubmitted {
                    title: "demo".into(),
                    unit_count: 2,
                },
            )
            .unwrap();
        ledger
            .append(
                None,
                Some("t1".into()),
                "supervisor",
                AuditEvent::WorktreeCreated {
                    branch: "aimp/t1".into(),
                    path: "/tmp/wt1".into(),
                },
            )
            .unwrap();

        let verified = AuditLedger::verify_file(&path).unwrap();
        assert_eq!(verified.len(), 2);

        // Tamper with a single word in the JSONL file.
        let raw = std::fs::read_to_string(&path).unwrap();
        let tampered = raw.replace("aimp/t1", "aimp/hacked");
        std::fs::write(&path, tampered).unwrap();

        let err = AuditLedger::verify_file(&path).unwrap_err();
        assert!(matches!(err, AuditError::BrokenChain { seq: 2, .. }));
    }
}
