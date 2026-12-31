use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IrValidationError {
    #[error("task graph contains duplicate task id: {0}")]
    DuplicateTaskId(String),
    #[error("task '{task_id}' depends on unknown task '{dependency}'")]
    UnknownDependency { task_id: String, dependency: String },
    #[error("task graph contains a dependency cycle involving: {0:?}")]
    CycleDetected(Vec<String>),
    #[error("task graph has no tasks")]
    EmptyGraph,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    #[default]
    Weak,
    Medium,
    Strong,
}

impl ModelTier {
    pub fn escalate(self) -> Option<Self> {
        match self {
            ModelTier::Weak => Some(ModelTier::Medium),
            ModelTier::Medium => Some(ModelTier::Strong),
            ModelTier::Strong => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    Docker,
    Wsl,
    #[default]
    HostProcess,
    Mock,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeMount {
    pub host_path: String,
    pub container_path: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RuntimeSpec {
    Docker {
        image: String,
        #[serde(default)]
        cpus: Option<f32>,
        #[serde(default)]
        memory_mb: Option<u64>,
        #[serde(default)]
        gpus: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default)]
        mounts: Vec<VolumeMount>,
    },
    Wsl {
        #[serde(default)]
        distro: Option<String>,
        /// Optional container wrapper command such as `wslc`
        #[serde(default)]
        wrapper_cmd: Option<String>,
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    HostProcess {
        #[serde(default)]
        workdir: Option<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
    },
    Mock,
}

impl RuntimeSpec {
    pub fn kind(&self) -> RuntimeKind {
        match self {
            RuntimeSpec::Docker { .. } => RuntimeKind::Docker,
            RuntimeSpec::Wsl { .. } => RuntimeKind::Wsl,
            RuntimeSpec::HostProcess { .. } => RuntimeKind::HostProcess,
            RuntimeSpec::Mock => RuntimeKind::Mock,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerKind {
    LlmApi {
        system_prompt: String,
        prompt: String,
    },
    CodingAgent {
        system_prompt: String,
        prompt: String,
        #[serde(default = "default_max_turns")]
        max_turns: u32,
    },
    CliAgent {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        approval_patterns: Vec<String>,
        #[serde(default)]
        initial_prompt: Option<String>,
    },
    ShellCommand {
        command: String,
    },
}

fn default_max_turns() -> u32 {
    8
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    FilePath,
    GitBranch,
    Gpu,
    Port,
    ModelQuota,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockMode {
    Shared,
    Exclusive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceClaim {
    pub kind: ResourceKind,
    pub key: String,
    pub mode: LockMode,
    #[serde(default = "default_ttl_secs")]
    pub ttl_secs: u64,
}

fn default_ttl_secs() -> u64 {
    120
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLimit {
    pub max_tokens: u64,
    pub max_duration_secs: u64,
    pub max_retries: u32,
    pub max_rejections: u32,
    pub max_repeated_actions: u32,
}

impl Default for BudgetLimit {
    fn default() -> Self {
        Self {
            // 0 = unlimited per-task token cap; loop safety relies on behavior-based stall /
            // repeated-action / turn-limit guards, while account monthly limits govern spend.
            max_tokens: 0,
            max_duration_secs: 1800,
            max_retries: 3,
            max_rejections: 3,
            max_repeated_actions: 3,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyMode {
    /// Supervisor may escalate uncertain/non-trivial actions to a human operator.
    #[default]
    Supervised,
    /// Full autonomous execution: deterministic PolicyGuard still blocks dangerous actions,
    /// while the supervisor resolves all non-destructive decisions without human confirmation.
    FullAuto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceSpec {
    #[serde(default)]
    pub criteria: Vec<String>,
    #[serde(default)]
    pub verify_commands: Vec<String>,
    #[serde(default = "default_true")]
    pub require_supervisor_approval: bool,
    #[serde(default)]
    pub autonomy: AutonomyMode,
}

fn default_true() -> bool {
    true
}

impl Default for AcceptanceSpec {
    fn default() -> Self {
        Self {
            criteria: Vec::new(),
            verify_commands: Vec::new(),
            require_supervisor_approval: true,
            autonomy: AutonomyMode::Supervised,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeSpec {
    pub repo_path: String,
    pub base_branch: String,
    pub branch_name: String,
    /// Optional Git remote URL (HTTPS, SSH, or `file://`) for cross-machine nodes that do not share local disk.
    #[serde(default)]
    pub repo_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskUnit {
    pub id: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub depends_on: Vec<String>,
    pub model_tier: ModelTier,
    #[serde(default = "default_true")]
    pub allow_escalation: bool,
    pub runtime: RuntimeSpec,
    pub worker: WorkerKind,
    #[serde(default)]
    pub resource_claims: Vec<ResourceClaim>,
    #[serde(default)]
    pub budget: BudgetLimit,
    #[serde(default)]
    pub acceptance: AcceptanceSpec,
    #[serde(default)]
    pub git_worktree: Option<WorktreeSpec>,
    #[serde(default)]
    pub required_labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskGraph {
    /// Assigned by the kernel at submission. Legacy and system graphs have no supervisor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<String>,
    pub graph_id: Uuid,
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub units: Vec<TaskUnit>,
}

impl TaskGraph {
    pub fn new(title: impl Into<String>, units: Vec<TaskUnit>) -> Self {
        Self {
            owner_id: None,
            graph_id: Uuid::new_v4(),
            title: title.into(),
            created_at: Utc::now(),
            units,
        }
    }

    /// Validates DAG integrity and returns a valid topological execution order.
    pub fn topological_order(&self) -> Result<Vec<String>, IrValidationError> {
        if self.units.is_empty() {
            return Err(IrValidationError::EmptyGraph);
        }

        let mut ids = HashSet::new();
        for unit in &self.units {
            if !ids.insert(unit.id.clone()) {
                return Err(IrValidationError::DuplicateTaskId(unit.id.clone()));
            }
        }

        let mut indegree: HashMap<String, usize> =
            self.units.iter().map(|u| (u.id.clone(), 0)).collect();
        let mut adjacency: HashMap<String, Vec<String>> =
            self.units.iter().map(|u| (u.id.clone(), Vec::new())).collect();

        for unit in &self.units {
            for dep in &unit.depends_on {
                if !ids.contains(dep) {
                    return Err(IrValidationError::UnknownDependency {
                        task_id: unit.id.clone(),
                        dependency: dep.clone(),
                    });
                }
                adjacency.entry(dep.clone()).or_default().push(unit.id.clone());
                *indegree.entry(unit.id.clone()).or_insert(0) += 1;
            }
        }

        let mut queue: VecDeque<String> = self
            .units
            .iter()
            .filter(|u| indegree[&u.id] == 0)
            .map(|u| u.id.clone())
            .collect();

        let mut order = Vec::with_capacity(self.units.len());
        while let Some(curr) = queue.pop_front() {
            order.push(curr.clone());
            if let Some(neighbors) = adjacency.get(&curr) {
                for next in neighbors {
                    let deg = indegree.get_mut(next).unwrap();
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(next.clone());
                    }
                }
            }
        }

        if order.len() != self.units.len() {
            let mut stuck: Vec<String> = indegree
                .into_iter()
                .filter(|(_, d)| *d > 0)
                .map(|(id, _)| id)
                .collect();
            stuck.sort();
            return Err(IrValidationError::CycleDetected(stuck));
        }

        Ok(order)
    }

    pub fn validate(&self) -> Result<(), IrValidationError> {
        self.topological_order().map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_unit(id: &str, deps: &[&str]) -> TaskUnit {
        TaskUnit {
            id: id.to_string(),
            name: id.to_string(),
            description: format!("task {id}"),
            depends_on: deps.iter().map(|s| s.to_string()).collect(),
            model_tier: ModelTier::Weak,
            allow_escalation: true,
            runtime: RuntimeSpec::Mock,
            worker: WorkerKind::ShellCommand {
                command: "echo ok".into(),
            },
            resource_claims: vec![],
            budget: BudgetLimit::default(),
            acceptance: AcceptanceSpec::default(),
            git_worktree: None,
            required_labels: BTreeMap::new(),
        }
    }

    #[test]
    fn topological_sort_valid_dag() {
        let graph = TaskGraph::new(
            "build pipeline",
            vec![
                sample_unit("plan", &[]),
                sample_unit("impl_a", &["plan"]),
                sample_unit("impl_b", &["plan"]),
                sample_unit("merge", &["impl_a", "impl_b"]),
            ],
        );
        let order = graph.topological_order().unwrap();
        assert_eq!(order[0], "plan");
        assert_eq!(order[3], "merge");
    }

    #[test]
    fn detects_dependency_cycle() {
        let graph = TaskGraph::new(
            "cyclic",
            vec![sample_unit("a", &["b"]), sample_unit("b", &["a"])],
        );
        assert_eq!(
            graph.topological_order(),
            Err(IrValidationError::CycleDetected(vec![
                "a".into(),
                "b".into()
            ]))
        );
    }

    #[test]
    fn model_tier_escalates_cleanly() {
        assert_eq!(ModelTier::Weak.escalate(), Some(ModelTier::Medium));
        assert_eq!(ModelTier::Medium.escalate(), Some(ModelTier::Strong));
        assert_eq!(ModelTier::Strong.escalate(), None);
    }
}
