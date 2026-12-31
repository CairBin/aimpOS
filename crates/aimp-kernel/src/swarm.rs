use aimp_proto::{
    AcceptanceSpec, AutonomyMode, BudgetLimit, IrValidationError, LockMode, ModelTier,
    ResourceClaim, ResourceKind, RuntimeKind, RuntimeSpec, TaskGraph, TaskUnit, WorkerKind,
    WorktreeSpec,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// High-level Swarm / Agent compiler input translated into formal `TaskGraph` IR.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SwarmCompileRequest {
    pub title: String,
    #[serde(default)]
    pub autonomy: AutonomyMode,
    pub tasks: Vec<SwarmTaskDraft>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SwarmTaskDraft {
    pub id: String,
    #[serde(default)]
    pub name: Option<String>,
    pub description: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default = "default_tier")]
    pub model_tier: ModelTier,
    #[serde(default = "default_true")]
    pub allow_escalation: bool,
    #[serde(default = "default_runtime")]
    pub runtime_kind: RuntimeKind,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub cpus: Option<f32>,
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub gpus: Option<String>,
    #[serde(default)]
    pub wsl_distro: Option<String>,
    #[serde(default)]
    pub wsl_wrapper: Option<String>,
    #[serde(default)]
    pub workdir: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub system_prompt: Option<String>,
    #[serde(default)]
    pub coding_agent: bool,
    #[serde(default)]
    pub max_turns: Option<u32>,
    #[serde(default)]
    pub cli_program: Option<String>,
    #[serde(default)]
    pub cli_args: Vec<String>,
    #[serde(default)]
    pub lock_paths: Vec<String>,
    #[serde(default)]
    pub read_paths: Vec<String>,
    #[serde(default)]
    pub worktree_repo: Option<String>,
    #[serde(default)]
    pub worktree_repo_url: Option<String>,
    #[serde(default)]
    pub worktree_base_branch: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub verify_commands: Vec<String>,
    #[serde(default)]
    pub required_labels: BTreeMap<String, String>,
    #[serde(default)]
    pub max_tokens: Option<u64>,
    #[serde(default)]
    pub max_duration_secs: Option<u64>,
    #[serde(default)]
    pub autonomy: Option<AutonomyMode>,
}

fn default_tier() -> ModelTier {
    ModelTier::Weak
}

fn default_true() -> bool {
    true
}

fn default_runtime() -> RuntimeKind {
    RuntimeKind::HostProcess
}

/// Compiles a high-level Swarm / external Agent task specification into a validated
/// `TaskGraph` IR ready for OS kernel scheduling.
pub fn compile_swarm_request(req: SwarmCompileRequest) -> Result<TaskGraph, IrValidationError> {
    compile_swarm_request_with_defaults(req, &BudgetLimit::default(), 12)
}

/// Compiles a Swarm request using operator-configured default execution budgets and turn limits
/// whenever individual drafts do not specify explicit overrides.
pub fn compile_swarm_request_with_defaults(
    req: SwarmCompileRequest,
    default_budget: &BudgetLimit,
    default_max_turns: u32,
) -> Result<TaskGraph, IrValidationError> {
    let mut units = Vec::with_capacity(req.tasks.len());

    for draft in req.tasks {
        let runtime = match draft.runtime_kind {
            RuntimeKind::Docker => RuntimeSpec::Docker {
                image: draft
                    .image
                    .unwrap_or_else(|| "ubuntu:24.04".to_string()),
                cpus: draft.cpus,
                memory_mb: draft.memory_mb,
                gpus: draft.gpus,
                workdir: draft.workdir,
                env: BTreeMap::new(),
                mounts: Vec::new(),
            },
            RuntimeKind::Wsl => RuntimeSpec::Wsl {
                distro: draft.wsl_distro,
                wrapper_cmd: draft.wsl_wrapper,
                workdir: draft.workdir,
                env: BTreeMap::new(),
            },
            RuntimeKind::HostProcess => RuntimeSpec::HostProcess {
                workdir: draft.workdir,
                env: BTreeMap::new(),
            },
            RuntimeKind::Mock => RuntimeSpec::Mock,
        };

        let worker = if let Some(program) = draft.cli_program {
            WorkerKind::CliAgent {
                program,
                args: draft.cli_args,
                approval_patterns: Vec::new(),
                initial_prompt: draft.prompt,
            }
        } else if draft.coding_agent {
            WorkerKind::CodingAgent {
                system_prompt: draft
                    .system_prompt
                    .unwrap_or_else(|| "You are an autonomous AIMP coding engineer.".to_string()),
                prompt: draft.prompt.unwrap_or_else(|| draft.description.clone()),
                max_turns: draft.max_turns.unwrap_or(default_max_turns),
            }
        } else if let Some(command) = draft.command {
            WorkerKind::ShellCommand { command }
        } else {
            WorkerKind::LlmApi {
                system_prompt: draft
                    .system_prompt
                    .unwrap_or_else(|| "You are an AIMP cluster coding worker.".to_string()),
                prompt: draft.prompt.unwrap_or_else(|| draft.description.clone()),
            }
        };

        let mut resource_claims = Vec::new();
        for path in draft.lock_paths {
            resource_claims.push(ResourceClaim {
                kind: ResourceKind::FilePath,
                key: path,
                mode: LockMode::Exclusive,
                ttl_secs: 180,
            });
        }
        for path in draft.read_paths {
            resource_claims.push(ResourceClaim {
                kind: ResourceKind::FilePath,
                key: path,
                mode: LockMode::Shared,
                ttl_secs: 180,
            });
        }

        let git_worktree = if draft.worktree_repo.is_some() || draft.worktree_repo_url.is_some() {
            Some(WorktreeSpec {
                repo_path: draft.worktree_repo.unwrap_or_default(),
                base_branch: draft
                    .worktree_base_branch
                    .unwrap_or_else(|| "main".to_string()),
                branch_name: format!("aimp/{}", draft.id),
                repo_url: draft.worktree_repo_url,
            })
        } else {
            None
        };

        let mut budget = default_budget.clone();
        if let Some(mt) = draft.max_tokens {
            budget.max_tokens = mt;
        }
        if let Some(md) = draft.max_duration_secs {
            budget.max_duration_secs = md;
        }

        units.push(TaskUnit {
            id: draft.id.clone(),
            name: draft.name.unwrap_or_else(|| draft.id.clone()),
            description: draft.description,
            depends_on: draft.depends_on,
            model_tier: draft.model_tier,
            allow_escalation: draft.allow_escalation,
            runtime,
            worker,
            resource_claims,
            budget,
            acceptance: AcceptanceSpec {
                criteria: draft.acceptance_criteria,
                verify_commands: draft.verify_commands,
                require_supervisor_approval: true,
                autonomy: draft.autonomy.unwrap_or(req.autonomy),
            },
            git_worktree,
            required_labels: draft.required_labels,
        });
    }

    let graph = TaskGraph::new(req.title, units);
    graph.validate()?;
    Ok(graph)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_swarm_draft_into_validated_task_graph() {
        let req = SwarmCompileRequest {
            title: "swarm-refactor".into(),
            autonomy: AutonomyMode::Supervised,
            tasks: vec![
                SwarmTaskDraft {
                    id: "analyze".into(),
                    name: Some("Analyze".into()),
                    description: "Inspect architecture".into(),
                    depends_on: vec![],
                    model_tier: ModelTier::Strong,
                    allow_escalation: false,
                    runtime_kind: RuntimeKind::Mock,
                    image: None,
                    cpus: None,
                    memory_mb: None,
                    gpus: None,
                    wsl_distro: None,
                    wsl_wrapper: None,
                    workdir: None,
                    command: None,
                    prompt: Some("Analyze module boundaries".into()),
                    system_prompt: None,
                    coding_agent: false,
                    max_turns: None,
                    cli_program: None,
                    cli_args: vec![],
                    lock_paths: vec![],
                    read_paths: vec!["src/".into()],
                    worktree_repo: None,
                    worktree_repo_url: None,
                    worktree_base_branch: None,
                    acceptance_criteria: vec!["Clear plan".into()],
                    verify_commands: vec![],
                    required_labels: BTreeMap::new(),
                    max_tokens: None,
                    max_duration_secs: None,
                    autonomy: None,
                },
                SwarmTaskDraft {
                    id: "implement".into(),
                    name: None,
                    description: "Implement worker".into(),
                    depends_on: vec!["analyze".into()],
                    model_tier: ModelTier::Weak,
                    allow_escalation: true,
                    runtime_kind: RuntimeKind::Docker,
                    image: Some("rust:1.85".into()),
                    cpus: Some(2.0),
                    memory_mb: Some(2048),
                    gpus: None,
                    wsl_distro: None,
                    wsl_wrapper: None,
                    workdir: Some("/repo".into()),
                    command: Some("cargo test".into()),
                    prompt: None,
                    system_prompt: None,
                    coding_agent: false,
                    max_turns: None,
                    cli_program: None,
                    cli_args: vec![],
                    lock_paths: vec!["src/worker.rs".into()],
                    read_paths: vec![],
                    worktree_repo: Some("/repo".into()),
                    worktree_repo_url: None,
                    worktree_base_branch: None,
                    acceptance_criteria: vec![],
                    verify_commands: vec![],
                    required_labels: BTreeMap::new(),
                    max_tokens: Some(16_000),
                    max_duration_secs: Some(120),
                    autonomy: None,
                },
            ],
        };

        let graph = compile_swarm_request(req).unwrap();
        assert_eq!(graph.units.len(), 2);
        assert_eq!(graph.units[1].resource_claims.len(), 1);
        assert_eq!(graph.units[1].resource_claims[0].mode, LockMode::Exclusive);
        assert_eq!(
            graph.units[1].git_worktree.as_ref().unwrap().branch_name,
            "aimp/implement"
        );
    }
}
