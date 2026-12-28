use crate::planner::PlannerUsage;
use aimp_model::{ChatMessage, LlmProvider, LlmRequest};
use aimp_proto::{AutonomyMode, ModelTier};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

fn default_full_auto() -> AutonomyMode {
    AutonomyMode::FullAuto
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MilestoneStartRequest {
    pub goal: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub milestones_count: Option<usize>,
    #[serde(default)]
    pub squads_per_milestone: Option<usize>,
    #[serde(default = "default_full_auto")]
    pub autonomy: AutonomyMode,
    #[serde(default)]
    pub workspace_dir: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    Pending,
    Running,
    Completed,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MilestoneStage {
    pub index: usize,
    pub title: String,
    pub objective: String,
    pub status: MilestoneStatus,
    pub graph_id: Option<Uuid>,
    pub summary: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MilestoneProject {
    #[serde(default)]
    pub owner_id: Option<String>,
    #[serde(skip)]
    pub(crate) allow_execution: bool,
    pub project_id: Uuid,
    pub title: String,
    pub goal: String,
    pub autonomy: AutonomyMode,
    pub squads_per_milestone: usize,
    pub workspace_dir: Option<String>,
    pub status: MilestoneStatus,
    pub current_stage: usize,
    pub stages: Vec<MilestoneStage>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub error: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawRoadmap {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    milestones: Vec<RawMilestoneItem>,
}

#[derive(Debug, Deserialize)]
struct RawMilestoneItem {
    title: String,
    objective: String,
}

fn extract_json_object(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if start < end {
            return &trimmed[start..=end];
        }
    }
    trimmed
}

fn looks_chinese(text: &str) -> bool {
    text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

fn fallback_roadmap(req: &MilestoneStartRequest, count: usize) -> (String, Vec<MilestoneStage>) {
    let zh = looks_chinese(&req.goal);
    let title = req
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| req.goal.trim().chars().take(36).collect());

    let templates: Vec<(&str, &str)> = if zh {
        vec![
            (
                "M1 总体架构与硬性 SPEC 契约",
                "确立核心系统边界、接口数据结构、目录规划与总体里程碑验收标准",
            ),
            (
                "M2 核心模块并行开发与内容生产",
                "基于 M1 契约并行产出核心功能模块、场景资产或主体分析内容",
            ),
            (
                "M3 联调测试、质量验收与终局交付",
                "整合前序里程碑干净产物，补齐测试与边界校验并输出最终可交付成品",
            ),
            (
                "M4 性能优化与扩展打磨",
                "针对瓶颈项优化性能、成本与交互体验并补全使用文档",
            ),
            (
                "M5 发布封版与运维手册",
                "完成最终发布校验清单、回滚方案与审计交付包",
            ),
        ]
    } else {
        vec![
            (
                "M1 Architecture & Hard SPEC Contract",
                "Define module boundaries, schemas, interfaces, and acceptance criteria",
            ),
            (
                "M2 Parallel Core Implementation",
                "Build core modules and domain deliverables in parallel against M1 SPEC",
            ),
            (
                "M3 Integration QA & Final Delivery",
                "Integrate clean outputs from previous milestones, verify quality, and package final delivery",
            ),
            (
                "M4 Optimization & Polish",
                "Refine performance, edge cases, and ergonomics",
            ),
            (
                "M5 Release Sign-off & Runbook",
                "Finalize release checklist, docs, and audit package",
            ),
        ]
    };

    let stages = templates
        .into_iter()
        .take(count)
        .enumerate()
        .map(|(i, (t, obj))| MilestoneStage {
            index: i + 1,
            title: t.to_string(),
            objective: format!("{obj} — {}", req.goal.trim()),
            status: MilestoneStatus::Pending,
            graph_id: None,
            summary: None,
        })
        .collect();

    (title, stages)
}

/// Plans a large project goal into 2..=5 ordered milestones so each milestone executes as a
/// clean, focused multi-squad DAG without context explosion.
pub async fn plan_milestone_roadmap(
    req: &MilestoneStartRequest,
    strong_provider: Option<Arc<dyn LlmProvider>>,
    planner_model: &str,
) -> Result<(String, Vec<MilestoneStage>, Option<PlannerUsage>), String> {
    if req.goal.trim().is_empty() {
        return Err("milestone goal must not be empty".into());
    }
    let count = req.milestones_count.unwrap_or(3).clamp(2, 5);

    let mut usage = None;
    if let Some(provider) = strong_provider {
        let system = concat!(
            "You are `00 Master Program Director` of AIMP Multi-Agent OS.\n",
            "Split a large project goal into ordered sequential Milestones (M1 -> M2 -> ... -> Mn) so each milestone runs as a clean multi-squad DAG.\n",
            "Match the user's language. Respond ONLY with valid JSON:\n",
            "{\n",
            "  \"title\": \"short project title\",\n",
            "  \"milestones\": [\n",
            "    {\"title\": \"M1 ...\", \"objective\": \"concrete milestone deliverable & exit criteria\"}\n",
            "  ]\n",
            "}"
        );
        let user = format!(
            "Large Project Goal:\n{}\n\nNumber of milestones: {}\nWorkspace Dir: {}",
            req.goal.trim(),
            count,
            req.workspace_dir.as_deref().unwrap_or("<none>")
        );
        let llm_req = LlmRequest {
            model: planner_model.to_string(),
            tier: ModelTier::Strong,
            messages: vec![ChatMessage::system(system), ChatMessage::user(user)],
            temperature: Some(0.2),
            max_tokens: Some(2048),
        };
        if let Ok(resp) = provider.complete(&llm_req).await {
            usage = Some(PlannerUsage::from(&resp));
            if let Ok(parsed) = serde_json::from_str::<RawRoadmap>(extract_json_object(&resp.content)) {
                if parsed.milestones.len() >= 2 {
                    let title = req
                        .title
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or(parsed.title.filter(|s| !s.trim().is_empty()))
                        .unwrap_or_else(|| req.goal.trim().chars().take(36).collect());
                    let stages = parsed
                        .milestones
                        .into_iter()
                        .take(count)
                        .enumerate()
                        .map(|(i, m)| MilestoneStage {
                            index: i + 1,
                            title: m.title,
                            objective: m.objective,
                            status: MilestoneStatus::Pending,
                            graph_id: None,
                            summary: None,
                        })
                        .collect();
                    return Ok((title, stages, usage));
                }
            }
        }
    }

    let (title, stages) = fallback_roadmap(req, count);
    Ok((title, stages, usage))
}
