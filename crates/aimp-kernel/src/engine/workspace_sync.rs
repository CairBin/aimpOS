use super::*;
use aimp_proto::{WorkspaceBlob, WorkspaceImage, WorkspaceState};
use sha2::{Digest, Sha256};

type Project = (String, String);

/// Rebuilt from the same process records as resource reservations, including after restart.
/// Project ownership is taken from the graph, never from the worker or its filesystem.
#[derive(Default)]
pub(super) struct WorkspaceSchedule {
    heads: HashMap<Project, WorkspaceState>,
    busy: HashSet<Project>,
}

impl WorkspaceSchedule {
    pub fn observe(&mut self, owner: &str, process: &ProcessRecord) {
        let Some(state) = &process.workspace else {
            return;
        };
        let key = (owner.to_owned(), state.project.clone());
        if process.state == ProcessState::Completed {
            if self
                .heads
                .get(&key)
                .is_none_or(|prev| prev.generation < state.generation)
            {
                self.heads.insert(key, state.clone());
            }
        } else if occupies_slot(process.state) && process.node_id.is_some() {
            self.busy.insert(key);
        }
    }

    pub fn busy(&self, key: &Project) -> bool {
        self.busy.contains(key)
    }

    pub fn assign(&mut self, key: Project, process: &mut ProcessRecord) -> bool {
        let current = self
            .heads
            .get(&key)
            .cloned()
            .unwrap_or_else(|| WorkspaceState {
                project: key.1.clone(),
                generation: 0,
                head: None,
                checkpoint: None,
            });
        self.busy.insert(key);
        if let Some(previous) = process
            .workspace
            .as_ref()
            .filter(|s| s.checkpoint.is_some())
        {
            // A private pause must never overwrite a newer version published by another task.
            return previous.project == current.project && previous.head == current.head;
        }
        process.workspace = Some(current);
        true
    }
}

pub(super) fn blob_key_for(blob: &WorkspaceBlob) -> String {
    blob.object_key
        .clone()
        .unwrap_or_else(|| format!("_aimp_workspaces/v1/{}.json", blob.id.simple()))
}

fn user_blob_key(owner_id: Option<&str>, id: Uuid) -> String {
    match owner_id {
        Some(uid) if !uid.trim().is_empty() => {
            format!("users/{uid}/workspaces/v1/{}.json", id.simple())
        }
        _ => format!("_aimp_workspaces/v1/{}.json", id.simple()),
    }
}

pub(super) struct StagedSnapshot {
    pub attempt: u32,
    blob: WorkspaceBlob,
    store: Arc<dyn ObjectStore>,
    engine: KernelEngine,
    committed: bool,
    _permit: Option<quota::StoragePermit>,
}

impl StagedSnapshot {
    pub fn apply(&self, workspace: &mut WorkspaceState, state: ProcessState) {
        if state == ProcessState::Completed {
            workspace.generation += 1;
            workspace.head = Some(self.blob.clone());
            workspace.checkpoint = None;
        } else {
            workspace.checkpoint = Some(self.blob.clone());
        }
    }

    /// Only forget the previous revision after the new process record has committed.
    pub fn finish(mut self, old: &WorkspaceState, published: bool) {
        self.committed = true;
        let mut retired = Vec::new();
        retired.extend(old.checkpoint.clone());
        if published {
            retired.extend(old.head.clone());
        }
        self.retire(retired);
    }

    fn retire(&self, retired: Vec<WorkspaceBlob>) {
        if !retired.is_empty() {
            let store = self.store.clone();
            let engine = self.engine.clone();
            tokio::spawn(async move {
                let _maintenance = engine.inner.storage_maintenance.lock().await;
                for blob in retired {
                    if let Err(err) = store.delete_object(&blob_key_for(&blob)).await {
                        warn!(snapshot = %blob.id, "workspace cleanup failed: {err}");
                        continue;
                    }
                    // Superseded generations remain in history, but a deleted head
                    // must not keep charging quota after the next publish or restart.
                    let _schedule = engine.inner.schedule_lock.lock().unwrap();
                    let mut processes = engine.inner.processes.write().unwrap();
                    for p in processes.values_mut().filter(|p| p.state.is_terminal()) {
                        let Some(ws) = &p.workspace else { continue };
                        if ws.head.as_ref().is_none_or(|b| b.id != blob.id) {
                            continue;
                        }
                        let mut updated = p.clone();
                        updated.workspace.as_mut().unwrap().head = None;
                        if let Some(db) = &engine.inner.store {
                            if let Err(err) = db.update_process_record(&updated) {
                                warn!(snapshot = %blob.id, "retired snapshot still billed: {err}");
                                continue;
                            }
                        }
                        *p = updated;
                    }
                }
                engine.schedule_ready_tasks();
            });
        }
    }
}

impl Drop for StagedSnapshot {
    fn drop(&mut self) {
        // The worker may have been killed or replaced while the upload was in progress.
        if !self.committed {
            self.retire(vec![self.blob.clone()]);
        }
    }
}

impl KernelEngine {
    /// Do network I/O outside the scheduler lock. A late download must never start
    /// a cancelled task, or a previous attempt after reconnect.
    pub(super) fn send_workspace_dispatch(
        &self,
        process: ProcessRecord,
        valid_base: bool,
        tx: mpsc::UnboundedSender<KernelToNode>,
        mut dispatch: KernelToNode,
    ) {
        let engine = self.clone();
        tokio::spawn(async move {
            let pid = process.process_id;
            let node = process.node_id.as_deref().unwrap();
            let workspace = process.workspace.as_ref().unwrap();
            let image = if valid_base {
                engine.restore_workspace(workspace, process.attempt).await
            } else {
                Err("workspace changed since quota pause; review and submit a new task")
            };
            {
                let _schedule = engine.inner.schedule_lock.lock().unwrap();
                let processes = engine.inner.processes.read().unwrap();
                if !processes.get(&pid).is_some_and(|p| {
                    p.node_id == process.node_id
                        && p.attempt == process.attempt
                        && matches!(p.state, ProcessState::Scheduled | ProcessState::Migrating)
                }) {
                    return;
                }
                if let Ok(image) = image {
                    if let KernelToNode::DispatchTask {
                        workspace_image, ..
                    } = &mut dispatch
                    {
                        *workspace_image = Some(image);
                    }
                    let _ = tx.send(dispatch);
                    return;
                }
            }
            engine.handle_process_update(
                node,
                pid,
                ProcessState::Failed,
                None,
                None,
                None,
                Some(image.unwrap_err().to_owned()),
            );
        });
    }

    async fn restore_workspace(
        &self,
        workspace: &WorkspaceState,
        attempt: u32,
    ) -> Result<WorkspaceImage, &'static str> {
        let Some(blob) = workspace.checkpoint.as_ref().or(workspace.head.as_ref()) else {
            if workspace.generation != 0 {
                return Err("workspace reference is missing");
            }
            return Ok(WorkspaceImage {
                attempt,
                files: Vec::new(),
            });
        };
        let store = self.object_store();
        let bytes = tokio::time::timeout(
            std::time::Duration::from_secs(45),
            store.get_object(&blob_key_for(blob)),
        )
        .await
        .map_err(|_| "workspace download timed out")?
        .map_err(|_| "workspace snapshot unavailable; check the Kernel object store")?;
        if format!("{:x}", Sha256::digest(&bytes)) != blob.sha256 {
            return Err("workspace snapshot checksum mismatch");
        }
        let mut image: WorkspaceImage =
            serde_json::from_slice(&bytes).map_err(|_| "invalid workspace snapshot")?;
        image.decode()?;
        image.attempt = attempt;
        Ok(image)
    }

    pub(super) async fn stage_workspace(
        &self,
        owner_id: Option<&str>,
        image: WorkspaceImage,
    ) -> Result<StagedSnapshot, &'static str> {
        image.decode()?;
        let serialized = serde_json::to_vec(&image).map_err(|_| "cannot encode workspace")?;
        let size = serialized.len() as u64;
        let permit = self
            .reserve_storage(owner_id, size, "workspace_snapshot")
            .map_err(|_| "storage quota exceeded (max_storage_bytes)")?;
        let id = Uuid::new_v4();
        let key = user_blob_key(owner_id, id);
        let blob = WorkspaceBlob {
            id,
            sha256: format!("{:x}", Sha256::digest(&serialized)),
            bytes: size,
            files: image.files.len(),
            object_key: Some(key.clone()),
        };
        let store = self.object_store();
        tokio::time::timeout(
            std::time::Duration::from_secs(45),
            store.put_object(&key, &serialized, "application/json"),
        )
        .await
        .map_err(|_| "workspace upload timed out")?
        .map_err(|_| "workspace upload failed; previous version preserved")?;
        Ok(StagedSnapshot {
            attempt: image.attempt,
            blob,
            store,
            engine: self.clone(),
            committed: false,
            _permit: permit,
        })
    }
}
