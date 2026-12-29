use super::*;

impl KernelEngine {
    /// Caller holds the scheduling lock, so no disconnect or kill can race this transition.
    pub(super) fn queue_approval(&self, request: PendingHumanApproval) -> Result<(), KernelError> {
        let mut pending = self.inner.pending_approvals.write().unwrap();
        if pending.contains_key(&request.request_id)
            || pending.values().any(|a| a.process_id == request.process_id)
        {
            return Err(KernelError::InvalidConfig("duplicate approval".into()));
        }
        let mut processes = self.inner.processes.write().unwrap();
        let process = processes
            .get_mut(&request.process_id)
            .ok_or(KernelError::ProcessNotFound(request.process_id))?;
        let mut next = process.clone();
        next.state = ProcessState::WaitingApproval;
        next.updated_at = Utc::now();
        if let Some(store) = &self.inner.store {
            store.save_process_and_approval(&next, Some(&request))?;
        }
        *process = next;
        pending.insert(request.request_id, request);
        Ok(())
    }

    pub fn decide_human_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
    ) -> Result<PendingHumanApproval, KernelError> {
        self.decide_reviewed_approval(request_id, verdict, false)
    }

    /// Check the state the operator saw while holding the same lock as disconnect.
    pub fn decide_reviewed_approval(
        &self,
        request_id: Uuid,
        verdict: SupervisionVerdict,
        expected_detached: bool,
    ) -> Result<PendingHumanApproval, KernelError> {
        let schedule = self.inner.schedule_lock.lock().unwrap();
        let mut pending = self.inner.pending_approvals.write().unwrap();
        let request = pending
            .get(&request_id)
            .filter(|a| self.can_access_graph(a.graph_id))
            .cloned()
            .ok_or(KernelError::ApprovalNotFound(request_id))?;
        if request.detached != expected_detached {
            return Err(KernelError::ApprovalSessionChanged);
        }
        let mut processes = self.inner.processes.write().unwrap();
        let process = processes
            .get_mut(&request.process_id)
            .filter(|p| p.state == ProcessState::WaitingApproval && p.graph_id == request.graph_id)
            .ok_or(KernelError::ApprovalNotFound(request_id))?;
        let mut next = process.clone();
        next.updated_at = Utc::now();
        if request.detached {
            // The process lost its PTY and approval channel. A new attempt must
            // pass the current account policy and request its own approvals.
            next.node_id = None;
            next.container_id = None;
            match &verdict {
                SupervisionVerdict::Approve { .. } => {
                    next.state = ProcessState::Pending;
                    next.error = None;
                }
                SupervisionVerdict::Reject { reason, .. } => {
                    next.state = ProcessState::Failed;
                    next.error = Some(reason.clone());
                }
                SupervisionVerdict::Terminate { reason } => {
                    next.state = ProcessState::Killed;
                    next.error = Some(reason.clone());
                }
                _ => {
                    return Err(KernelError::InvalidConfig(
                        "interrupted approval requires approve, reject or terminate".into(),
                    ))
                }
            }
        } else {
            next.state = ProcessState::Running;
        }
        if let Some(store) = &self.inner.store {
            store.update_process_record(&next)?;
        }
        *process = next.clone();
        pending.remove(&request_id);
        drop(processes);
        drop(pending);

        let _ = self.inner.audit.append(
            Some(request.graph_id),
            Some(request.task_id.clone()),
            self.actor("human-operator"),
            AuditEvent::SupervisionDecided {
                request_id,
                verdict: verdict.clone(),
            },
        );
        if next.state.is_terminal() {
            self.inner
                .supervisors
                .write()
                .unwrap()
                .remove(&format!("{}:{}", next.graph_id, next.task_id));
            let _ = self.inner.audit.append(
                Some(next.graph_id),
                Some(next.task_id.clone()),
                self.actor("human-operator"),
                AuditEvent::ProcessFinished {
                    process_id: next.process_id,
                    final_state: next.state,
                    summary: next.error.clone().unwrap_or_default(),
                },
            );
        }
        self.push_log(
            Some(request.process_id),
            Some(request.task_id.clone()),
            "human-operator",
            format!(
                "decided approval {request_id}, process state {:?}",
                next.state
            ),
        );
        if !request.detached {
            if let Some(node) = self.inner.nodes.read().unwrap().get(&request.node_id) {
                let _ = node.tx.send(KernelToNode::SupervisionReply {
                    request_id,
                    verdict,
                });
            }
        }
        drop(schedule);
        if request.detached {
            self.schedule_ready_tasks();
            self.maybe_advance_milestone(request.graph_id);
        }
        Ok(request)
    }
}

impl KernelEngine {
    pub(super) async fn plan_stage(&self, project: MilestoneProject) -> Result<(), KernelError> {
        let index = project.current_stage - 1;
        let stage = &project.stages[index];
        let context = project.stages[..index]
            .iter()
            .filter_map(|s| {
                s.summary
                    .as_ref()
                    .map(|v| format!("## {} Summary\n{v}", s.title))
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut goal = format!(
            "[Milestone {}/{} — {}]\nProject Goal: {}\nCurrent Milestone Objective: {}",
            project.current_stage,
            project.stages.len(),
            stage.title,
            project.goal.trim(),
            stage.objective
        );
        if !context.is_empty() {
            goal.push_str("\n\nClean Handoff From Completed Previous Milestones:\n");
            goal.push_str(&compact_upstream_output(&context, 6000));
        }
        let id = project.project_id;
        let request = GoalPlanRequest {
            goal,
            title: Some(format!("{} · {}", project.title, stage.title)),
            autonomy: project.autonomy,
            max_squads: Some(project.squads_per_milestone),
            workspace_dir: project.workspace_dir.clone(),
            auto_dispatch: true,
        };
        let response = self.plan_goal_for_stage(request, Some(project)).await?;
        self.push_log(
            None,
            Some("00_milestone".into()),
            "milestone",
            format!(
                "project {id} started M{} (graph={})",
                index + 1,
                response.graph_id
            ),
        );
        Ok(())
    }

    /// A final process update and the stage transition can be separated by a power loss.
    /// Reconcile only unfinished projects, and never repeat an already linked graph.
    pub(crate) fn reconcile_milestones(&self) {
        let active: Vec<_> = self
            .inner
            .milestones
            .read()
            .unwrap()
            .values()
            .filter(|p| p.status == MilestoneStatus::Running)
            .filter_map(|p| {
                p.stages
                    .get(p.current_stage.checked_sub(1)?)
                    .map(|s| (p.project_id, s.graph_id))
            })
            .collect();
        for (id, graph) in active {
            if let Some(gid) = graph {
                self.maybe_advance_milestone(gid);
            } else {
                self.start_pending_stage(id);
            }
        }
    }

    pub(super) fn maybe_advance_milestone(&self, finished: Uuid) {
        let is_active = |p: &MilestoneProject| {
            p.status == MilestoneStatus::Running
                && p.stages
                    .get(p.current_stage.saturating_sub(1))
                    .is_some_and(|s| {
                        s.graph_id == Some(finished) && s.status == MilestoneStatus::Running
                    })
        };
        let Some(id) = self
            .inner
            .milestones
            .read()
            .unwrap()
            .values()
            .find(|p| is_active(p))
            .map(|p| p.project_id)
        else {
            return;
        };
        let procs = self.graph_processes(finished);
        let failed = procs
            .iter()
            .find(|p| matches!(p.state, ProcessState::Failed | ProcessState::Killed));
        if procs.is_empty()
            || (failed.is_none() && !procs.iter().all(|p| p.state == ProcessState::Completed))
        {
            return;
        }
        let mut projects = self.inner.milestones.write().unwrap();
        let Some(current) = projects.get_mut(&id).filter(|p| is_active(p)) else {
            return;
        };
        let mut next = current.clone();
        let stage = &mut next.stages[next.current_stage - 1];
        if let Some(failure) = failed {
            let reason = format!(
                "{}: {}",
                failure.task_id,
                failure.error.as_deref().unwrap_or("failed")
            );
            stage.status = MilestoneStatus::Failed;
            stage.summary = Some(reason.clone());
            next.status = MilestoneStatus::Failed;
            next.error = Some(reason);
        } else {
            let context = procs
                .iter()
                .filter_map(|p| {
                    p.output.as_deref().map(|text| {
                        format!("### {}\n{}", p.task_id, compact_upstream_output(text, 1800))
                    })
                })
                .collect::<Vec<_>>()
                .join("\n\n");
            stage.status = MilestoneStatus::Completed;
            stage.summary = Some(compact_upstream_output(&context, 3600));
            if next.current_stage == next.stages.len() {
                next.status = MilestoneStatus::Completed;
            } else {
                next.current_stage += 1;
            }
        }
        next.updated_at = Utc::now();
        if let Some(store) = &self.inner.store {
            if let Err(err) = store.save_project(&next) {
                warn!(%id, "cannot persist milestone transition: {err}");
                return;
            }
        }
        *current = next;
        drop(projects);
        self.start_pending_stage(id);
    }

    fn start_pending_stage(&self, id: Uuid) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut projects = self.inner.milestones.write().unwrap();
        let Some(project) = projects
            .get_mut(&id)
            .filter(|p| p.status == MilestoneStatus::Running)
        else {
            return;
        };
        let Some(stage) = project
            .stages
            .get_mut(project.current_stage.saturating_sub(1))
        else {
            return;
        };
        if stage.graph_id.is_some() || stage.status != MilestoneStatus::Pending {
            return;
        }
        // Reserve in memory only. The durable record stays Pending until the new
        // graph, its processes and the stage link can commit together.
        stage.status = MilestoneStatus::Running;
        let project = project.clone();
        drop(projects);
        let mut engine = self.scoped(None);
        runtime.spawn(async move {
            let index = project.current_stage - 1;
            if let Some(owner) = &project.owner_id {
                let allowed = engine
                    .inner
                    .accounts
                    .read()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|accounts| {
                        accounts.get(owner).is_some_and(|a| a.enabled && a.config.allow_execution)
                    });
                engine.supervisor = Some(Supervisor {
                    id: owner.clone(),
                    allow_execution: project.allow_execution && allowed,
                });
            }
            if let Err(err) = engine.plan_stage(project).await {
                let mut projects = engine.inner.milestones.write().unwrap();
                let Some(project) = projects.get_mut(&id) else {
                    return;
                };
                if project.current_stage != index + 1 || project.stages[index].graph_id.is_some() {
                    return;
                }
                if matches!(
                    err,
                    KernelError::QuotaExceeded(_)
                        | KernelError::ExecutionDenied
                        | KernelError::Store(_)
                ) {
                    project.stages[index].status = MilestoneStatus::Pending;
                } else {
                    project.stages[index].status = MilestoneStatus::Failed;
                    project.status = MilestoneStatus::Failed;
                }
                project.updated_at = Utc::now();
                project.error = Some(err.to_string());
                if let Some(store) = &engine.inner.store {
                    if let Err(e) = store.save_project(project) {
                        warn!(%id, "cannot persist milestone error: {e}");
                    }
                }
            }
        });
    }
}

impl KernelEngine {
    /// The kernel may only forward the credential explicitly configured for this
    /// primary tier. Never borrow a supervisor key or implicitly select a host key.
    pub(super) fn worker_update(tier: ModelTier, slot: &ModelSlotConfig) -> Option<KernelToNode> {
        let api_key = if slot.provider == ProviderKind::Mock {
            None
        } else {
            Some(slot.explicit_api_key()?)
        };
        Some(KernelToNode::UpdateModelTier {
            tier,
            provider: format!("{:?}", slot.provider).to_lowercase(),
            model: slot.model.clone(),
            base_url: slot.base_url.clone(),
            api_key,
            max_rpm: slot.max_rpm,
        })
    }
}
