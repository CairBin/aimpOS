use crate::swarm::{
    compile_swarm_request_with_defaults, SwarmCompileRequest, SwarmTaskDraft,
};
use aimp_model::{ChatMessage, LlmProvider, LlmRequest};
use aimp_proto::{AutonomyMode, BudgetLimit, ModelTier, ProcessRecord, RuntimeKind, TaskGraph};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::Arc;
use uuid::Uuid;

fn default_full_auto() -> AutonomyMode {
    AutonomyMode::FullAuto
}

fn default_true() -> bool {
    true
}

/// High-level natural-language goal submitted to AIMP's built-in `00` Master Planner.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalPlanRequest {
    pub goal: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default = "default_full_auto")]
    pub autonomy: AutonomyMode,
    #[serde(default)]
    pub max_squads: Option<usize>,
    #[serde(default)]
    pub workspace_dir: Option<String>,
    #[serde(default = "default_true")]
    pub auto_dispatch: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedSquadSummary {
    pub id: String,
    pub name: String,
    pub description: String,
    pub depends_on: Vec<String>,
    pub model_tier: ModelTier,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalPlanResponse {
    pub graph_id: Uuid,
    pub title: String,
    pub autonomy: AutonomyMode,
    pub planner_mode: String,
    pub plan_summary: String,
    pub compiled_units: usize,
    pub squads: Vec<PlannedSquadSummary>,
    pub processes: Vec<ProcessRecord>,
}

#[derive(Debug, Clone)]
pub struct PlannedGoalArtifact {
    pub graph: TaskGraph,
    pub planner_mode: String,
    pub plan_summary: String,
    pub usage: Option<PlannerUsage>,
}

#[derive(Debug, Clone)]
pub struct PlannerUsage {
    pub provider: String,
    pub model: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
}

impl From<&aimp_model::LlmResponse> for PlannerUsage {
    fn from(resp: &aimp_model::LlmResponse) -> Self {
        Self {
            provider: resp.provider.clone(),
            model: resp.model.clone(),
            prompt_tokens: resp.prompt_tokens,
            completion_tokens: resp.completion_tokens,
            latency_ms: resp.latency_ms,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawPlannerOutput {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    plan_summary: Option<String>,
    #[serde(default)]
    tasks: Vec<RawPlannedTask>,
}

#[derive(Debug, Deserialize)]
struct RawPlannedTask {
    id: String,
    #[serde(default)]
    name: Option<String>,
    description: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default)]
    model_tier: Option<ModelTier>,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    acceptance_criteria: Vec<String>,
    #[serde(default)]
    verify_commands: Vec<String>,
    #[serde(default)]
    lock_paths: Vec<String>,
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

fn sanitize_task_id(raw: &str, idx: usize) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            out.push(ch.to_ascii_lowercase());
        } else if ch.is_whitespace() && !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        format!("squad_{:02}", idx + 1)
    } else {
        out.chars().take(32).collect()
    }
}

fn looks_chinese(text: &str) -> bool {
    text.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

fn build_fallback_plan(req: &GoalPlanRequest, max_squads: usize) -> (String, String, Vec<SwarmTaskDraft>) {
    let zh = looks_chinese(&req.goal);
    let title = req
        .title
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| {
            let clean: String = req.goal.trim().chars().take(36).collect();
            if clean.is_empty() {
                if zh {
                    "全自动多小组目标计划".into()
                } else {
                    "Autonomous Goal Plan".into()
                }
            } else {
                clean
            }
        });

    let plan_summary = if zh {
        format!(
            "00 总控已自动将目标拆解为多阶段并行小组（规划定标 → 并行执行 → 终局验收汇总），自治模式：{:?}。",
            req.autonomy
        )
    } else {
        format!(
            "00 Master Planner decomposed the goal into staged parallel squads (direction -> parallel execution -> final synthesis) under {:?} autonomy.",
            req.autonomy
        )
    };

    let mut tasks = Vec::new();
    let base_prompt = req.goal.trim();

    tasks.push(SwarmTaskDraft {
        id: "direction_spec".into(),
        name: Some(if zh { "总控规划与规格定标".into() } else { "Direction & Spec".into() }),
        description: if zh {
            "强模型制定整体框架、核心规范与各小组交付标准".into()
        } else {
            "Strong model defines architecture, scope, and squad deliverables".into()
        },
        depends_on: vec![],
        model_tier: ModelTier::Strong,
        allow_escalation: false,
        runtime_kind: RuntimeKind::HostProcess,
        system_prompt: Some(if zh {
            "你是 AIMP 01 总控规划小组。请输出结构清晰的 Markdown 总体方案、模块边界与验收标准。".into()
        } else {
            "You are AIMP Squad 01 (Master Direction). Output a crisp Markdown specification and acceptance criteria.".into()
        }),
        prompt: Some(if zh {
            format!("请针对以下目标制定清晰的执行规格与分工要点：\n\n{base_prompt}")
        } else {
            format!("Create a concise execution specification and breakdown for this goal:\n\n{base_prompt}")
        }),
        acceptance_criteria: vec![if zh {
            "包含清晰的总体框架与可执行验收标准".into()
        } else {
            "Contains clear scope and acceptance criteria".into()
        }],
        autonomy: Some(req.autonomy),
        ..SwarmTaskDraft::default()
    });

    let parallel_count = max_squads.saturating_sub(2).clamp(1, 4);
    let mut parallel_ids = Vec::new();

    for i in 0..parallel_count {
        let id = format!("squad_{:02}", i + 2);
        parallel_ids.push(id.clone());
        let (name, desc, role_prompt) = match i {
            0 => (
                if zh { "核心设计与主干产出".into() } else { "Core Design & Build".into() },
                if zh { "基于总控规格产出核心内容/结构/实现".into() } else { "Produce core deliverable from direction spec".into() },
                if zh {
                    format!("结合上游总控规格，负责核心主干方案与实质内容产出，目标：{base_prompt}")
                } else {
                    format!("Using the upstream direction spec, produce the core deliverable for: {base_prompt}")
                },
            ),
            1 => (
                if zh { "细节深化与交互/体验设计".into() } else { "Detail & Experience".into() },
                if zh { "补充细粒度设定、交互流程、案例或可执行素材".into() } else { "Elaborate details, scenarios, and concrete artifacts".into() },
                if zh {
                    format!("结合上游总控规格，补充具体场景细节、交互体验或可运行素材，目标：{base_prompt}")
                } else {
                    format!("Using the upstream direction spec, craft detailed scenarios, assets, or UX for: {base_prompt}")
                },
            ),
            _ => (
                if zh { format!("专项拓展组 {}", i + 1) } else { format!("Specialist Squad {}", i + 1) },
                if zh { "补充质量校验清单、边界风险与优化建议".into() } else { "Add QA checklist, edge cases, and refinements".into() },
                if zh {
                    format!("结合上游总控规格，补充风险排查、验收清单与进阶优化方案，目标：{base_prompt}")
                } else {
                    format!("Using the upstream direction spec, provide QA checks and refinements for: {base_prompt}")
                },
            ),
        };
        tasks.push(SwarmTaskDraft {
            id,
            name: Some(name),
            description: desc,
            depends_on: vec!["direction_spec".into()],
            model_tier: ModelTier::Weak,
            allow_escalation: true,
            runtime_kind: RuntimeKind::HostProcess,
            system_prompt: Some(if zh {
                "你是 AIMP 专业执行小组。请输出详实、可直接交付的 Markdown 成果。".into()
            } else {
                "You are an AIMP specialist execution squad. Produce concrete, ready-to-use Markdown deliverables.".into()
            }),
            prompt: Some(role_prompt),
            acceptance_criteria: vec![if zh {
                "产出具体详实、与总控规格一致".into()
            } else {
                "Concrete deliverable aligned with direction spec".into()
            }],
            autonomy: Some(req.autonomy),
            ..SwarmTaskDraft::default()
        });
    }

    tasks.push(SwarmTaskDraft {
        id: "final_delivery".into(),
        name: Some(if zh { "总控验收与终局汇总".into() } else { "Final Synthesis & QA".into() }),
        description: if zh {
            "整合全部小组交付物、核验完整性并输出最终成品".into()
        } else {
            "Integrate all squad outputs, verify quality, and emit final deliverable".into()
        },
        depends_on: parallel_ids,
        model_tier: ModelTier::Strong,
        allow_escalation: false,
        runtime_kind: RuntimeKind::HostProcess,
        system_prompt: Some(if zh {
            "你是 AIMP 终局验收与汇总专家。请整合所有上游小组的交付物，去重补漏，输出结构完整、可直接使用的最终成果。如果目标要求可交互网页/小游戏原型，请直接给出完整的单文件 <!DOCTYPE html> 代码块。".into()
        } else {
            "You are AIMP Final Synthesis & QA Lead. Merge all upstream deliverables into a polished final output. If an interactive web demo or game prototype is requested, include a complete self-contained <!DOCTYPE html> block.".into()
        }),
        prompt: Some(if zh {
            format!("请验收并汇总全部上游小组产物，形成最终可交付成果，原始目标：{base_prompt}")
        } else {
            format!("Verify and synthesize all upstream squad deliverables into the final package for: {base_prompt}")
        }),
        acceptance_criteria: vec![if zh {
            "完整覆盖原始目标并融合所有小组交付".into()
        } else {
            "Fully satisfies the original goal integrating all squads".into()
        }],
        autonomy: Some(req.autonomy),
        ..SwarmTaskDraft::default()
    });

    (title, plan_summary, tasks)
}

fn normalize_planned_tasks(
    raw_tasks: Vec<RawPlannedTask>,
    req: &GoalPlanRequest,
    max_squads: usize,
) -> Vec<SwarmTaskDraft> {
    let zh = looks_chinese(&req.goal);
    let mut seen_ids = HashSet::new();
    let mut id_remap = std::collections::HashMap::new();
    let mut drafts: Vec<SwarmTaskDraft> = Vec::new();

    let workspace = req
        .workspace_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let file_split = workspace.is_some();

    for (idx, rt) in raw_tasks.into_iter().take(max_squads).enumerate() {
        let mut clean_id = sanitize_task_id(&rt.id, idx);
        while seen_ids.contains(&clean_id) {
            clean_id = format!("{clean_id}_{}", idx + 1);
        }
        seen_ids.insert(clean_id.clone());
        id_remap.insert(rt.id.clone(), clean_id.clone());

        let tier = rt.model_tier.unwrap_or(if idx == 0 {
            ModelTier::Strong
        } else {
            ModelTier::Weak
        });

        let lock_paths = if file_split && rt.lock_paths.is_empty() {
            vec![format!("{clean_id}.md")]
        } else {
            rt.lock_paths
        };

        drafts.push(SwarmTaskDraft {
            id: clean_id.clone(),
            name: rt.name.filter(|s| !s.trim().is_empty()).or(Some(clean_id)),
            description: rt.description,
            depends_on: rt.depends_on,
            model_tier: tier,
            allow_escalation: tier != ModelTier::Strong,
            runtime_kind: RuntimeKind::HostProcess,
            workdir: workspace.map(ToString::to_string),
            coding_agent: file_split,
            max_turns: None,
            system_prompt: rt.system_prompt.or_else(|| {
                Some(if zh {
                    "你是 AIMP 多智能体工作室的专业执行小组，请直接输出精炼、高质量、可交付的成果。".into()
                } else {
                    "You are a specialist squad in AIMP Multi-Agent Studio. Output crisp, concise, concrete deliverables.".into()
                })
            }),
            prompt: Some(rt.prompt.unwrap_or_else(|| {
                if zh {
                    format!("请围绕目标完成本组任务：{}", req.goal)
                } else {
                    format!("Complete your squad mission for goal: {}", req.goal)
                }
            })),
            lock_paths,
            acceptance_criteria: rt.acceptance_criteria,
            verify_commands: rt.verify_commands,
            autonomy: Some(req.autonomy),
            ..SwarmTaskDraft::default()
        });
    }

    // Remap and sanitize dependencies: only allow dependencies pointing to earlier squads
    // to guarantee a strict, cycle-free DAG!
    let mut earlier_ids = HashSet::new();
    for draft in &mut drafts {
        let mut valid_deps = Vec::new();
        for dep in &draft.depends_on {
            let mapped = id_remap
                .get(dep)
                .cloned()
                .unwrap_or_else(|| sanitize_task_id(dep, 0));
            if earlier_ids.contains(&mapped) && !valid_deps.contains(&mapped) {
                valid_deps.push(mapped);
            }
        }
        draft.depends_on = valid_deps;
        earlier_ids.insert(draft.id.clone());
    }

    // If multiple leaf squads exist and we still have room (or even at cap, ensure a crisp synthesis),
    // verify the last squad integrates leaves if it has no dependencies yet.
    if drafts.len() >= 2 {
        let referenced: HashSet<String> = drafts
            .iter()
            .flat_map(|d| d.depends_on.iter().cloned())
            .collect();
        let leaves: Vec<String> = drafts
            .iter()
            .filter(|d| !referenced.contains(&d.id))
            .map(|d| d.id.clone())
            .collect();
        if leaves.len() > 1 {
            let synth_id = if seen_ids.contains("final_delivery") {
                "master_synthesis".to_string()
            } else {
                "final_delivery".to_string()
            };
            drafts.push(SwarmTaskDraft {
                id: synth_id.clone(),
                name: Some(if zh {
                    "总控验收与终局汇总".into()
                } else {
                    "Final Synthesis & QA".into()
                }),
                description: if zh {
                    "验收并汇总各并行小组交付物，输出最终可直接使用成品".into()
                } else {
                    "Verify and synthesize all parallel squad deliverables into the final package"
                        .into()
                },
                depends_on: leaves,
                model_tier: ModelTier::Medium,
                allow_escalation: true,
                runtime_kind: RuntimeKind::HostProcess,
                workdir: workspace.map(ToString::to_string),
                coding_agent: file_split,
                max_turns: if file_split { Some(12) } else { None },
                lock_paths: if file_split {
                    vec!["FINAL_DELIVERY.md".into()]
                } else {
                    vec![]
                },
                system_prompt: Some(if zh {
                    "你是 AIMP 00 总控终局汇总专家。请整合所有上游小组的交付物，输出完整、清晰、可直接交付的最终成品；若目标需要可交互网页/游戏原型，请包含完整单文件 <!DOCTYPE html> 代码。".into()
                } else {
                    "You are AIMP 00 Master Synthesis Lead. Integrate all upstream squad outputs into a cohesive final deliverable; if an interactive web prototype/game is requested, include a complete single-file <!DOCTYPE html>.".into()
                }),
                prompt: Some(if zh {
                    format!("请验收并整合所有上游小组产物，交付完整成品，原始目标：{}", req.goal)
                } else {
                    format!("Verify and integrate all upstream squad deliverables for: {}", req.goal)
                }),
                acceptance_criteria: vec![if zh {
                    "完整整合所有小组交付并满足原始目标".into()
                } else {
                    "Integrates all squad outputs and meets original goal".into()
                }],
                autonomy: Some(req.autonomy),
                ..SwarmTaskDraft::default()
            });
        }
    }

    drafts
}

/// Plans a high-level natural-language goal into a validated multi-squad `TaskGraph`
/// using the strong model (`00 Master Planner`), with deterministic fallback if offline.
pub async fn plan_goal_into_graph(
    req: &GoalPlanRequest,
    strong_provider: Option<Arc<dyn LlmProvider>>,
    planner_model: &str,
) -> Result<PlannedGoalArtifact, String> {
    plan_goal_into_graph_with_defaults(
        req,
        strong_provider,
        planner_model,
        &BudgetLimit::default(),
        12,
    )
    .await
}

/// Same as [`plan_goal_into_graph`], injecting Kernel-configured default task budgets and
/// `CodingAgent` turn limits into every generated squad unit.
pub async fn plan_goal_into_graph_with_defaults(
    req: &GoalPlanRequest,
    strong_provider: Option<Arc<dyn LlmProvider>>,
    planner_model: &str,
    default_budget: &BudgetLimit,
    default_max_turns: u32,
) -> Result<PlannedGoalArtifact, String> {
    if req.goal.trim().is_empty() {
        return Err("goal must not be empty".into());
    }
    let max_squads = req.max_squads.unwrap_or(4).clamp(2, 8);
    let zh = looks_chinese(&req.goal);

    let mut usage = None;
    if let Some(provider) = strong_provider {
        let has_workspace = req
            .workspace_dir
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        let workspace_rule = if has_workspace {
            "   - FILE-SPLIT MODE IS ACTIVE (workspace_dir is provided): assign each squad non-overlapping file paths in `lock_paths` (e.g. `SPEC.md`, `map.js`, `npcs.js`, `index.html`) so parallel CodingAgents write modular small files on disk without collisions.\n"
        } else {
            "   - Keep deliverables crisp and within compact token budgets (Stage 1 SPEC <= 1000 words / <= 1400 Chinese chars pinning hard schemas & contracts without fluff; Stage 2 squads concise; Stage 3 single-file HTML <= 320 lines so it renders instantaneously without hitting token limits).\n"
        };
        let system = format!(
            concat!(
                "You are `00 Master Planner` of AIMP Multi-Agent OS.\n",
                "Convert the user's goal (game production, research report, product design, content studio, or software engineering) ",
                "into a multi-stage parallel squad DAG.\n",
                "Rules:\n",
                "1. Match the user's language for title, plan_summary, name, description, system_prompt, and prompt.\n",
                "2. Use ASCII snake_case task `id`s (e.g. `direction_spec`, `map_design`, `story_script`, `final_delivery`).\n",
                "3. Design 3 stages whenever possible:\n",
                "   - Stage 1 (model_tier: \"strong\"): condensed hard SPEC contract (data schemas, IDs, interfaces, zero fluff; no depends_on).\n",
                "   - Stage 2 (model_tier: \"weak\", 2+ squads in PARALLEL depending on Stage 1): specialized production squads.\n",
                "   - Stage 3 (model_tier: \"medium\", depending on all Stage 2 squads): `final_delivery` that synthesizes clean outputs into a polished deliverable.\n",
                "     If the goal involves a playable mini-game, UI, or interactive demo, instruct `final_delivery` to output a complete, self-contained ```html <!DOCTYPE html> ... </html> ``` (clean, modular, <= 320 lines) so the user can preview/play it immediately.\n",
                "{}",
                "4. Respond ONLY with a single JSON object matching:\n",
                "{{\n",
                "  \"title\": \"short project title\",\n",
                "  \"plan_summary\": \"1-2 sentence overview of squad choreography\",\n",
                "  \"tasks\": [\n",
                "    {{\n",
                "      \"id\": \"direction_spec\",\n",
                "      \"name\": \"Display Name\",\n",
                "      \"description\": \"1-line squad mission\",\n",
                "      \"depends_on\": [],\n",
                "      \"model_tier\": \"strong\",\n",
                "      \"lock_paths\": [],\n",
                "      \"system_prompt\": \"role instructions\",\n",
                "      \"prompt\": \"concrete deliverable instructions\",\n",
                "      \"acceptance_criteria\": [\"criterion 1\"]\n",
                "    }}\n",
                "  ]\n",
                "}}"
            ),
            workspace_rule
        );

        let user_prompt = format!(
            "Goal:\n{}\n\nConstraints:\n- Target squad count: {} (including Stage 1 direction and final synthesis)\n- Autonomy Mode: {:?}\n- Workspace Dir (optional context): {}\n- Output strictly valid JSON only.",
            req.goal.trim(),
            max_squads,
            req.autonomy,
            req.workspace_dir.as_deref().unwrap_or("<none - deliver rich Markdown / HTML / code directly>")
        );

        let llm_req = LlmRequest {
            model: planner_model.to_string(),
            tier: ModelTier::Strong,
            messages: vec![ChatMessage::system(system), ChatMessage::user(user_prompt)],
            temperature: Some(0.2),
            max_tokens: Some(3072),
        };

        if let Ok(resp) = provider.complete(&llm_req).await {
            usage = Some(PlannerUsage::from(&resp));
            let json_slice = extract_json_object(&resp.content);
            if let Ok(parsed) = serde_json::from_str::<RawPlannerOutput>(json_slice) {
                if !parsed.tasks.is_empty() {
                    let title = req
                        .title
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or(parsed.title.filter(|s| !s.trim().is_empty()))
                        .unwrap_or_else(|| req.goal.trim().chars().take(36).collect());
                    let plan_summary = parsed.plan_summary.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| {
                        if zh {
                            format!("00 总控已由 {} 自主规划完成。", resp.model)
                        } else {
                            format!("Planned autonomously by 00 Master Planner ({}).", resp.model)
                        }
                    });
                    let drafts = normalize_planned_tasks(parsed.tasks, req, max_squads);
                    let swarm_req = SwarmCompileRequest {
                        title,
                        autonomy: req.autonomy,
                        tasks: drafts,
                    };
                    if let Ok(graph) = compile_swarm_request_with_defaults(
                        swarm_req,
                        default_budget,
                        default_max_turns,
                    ) {
                        return Ok(PlannedGoalArtifact {
                            graph,
                            planner_mode: format!("live_llm:{}", resp.model),
                            plan_summary,
                            usage,
                        });
                    }
                }
            }
        }
    }

    let (title, plan_summary, drafts) = build_fallback_plan(req, max_squads);
    let swarm_req = SwarmCompileRequest {
        title,
        autonomy: req.autonomy,
        tasks: drafts,
    };
    let graph = compile_swarm_request_with_defaults(swarm_req, default_budget, default_max_turns)
        .map_err(|e| e.to_string())?;
    Ok(PlannedGoalArtifact {
        graph,
        planner_mode: "deterministic_fallback".into(),
        plan_summary,
        usage,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aimp_model::MockLlmProvider;

    #[tokio::test]
    async fn planner_compiles_game_goal_with_live_mock_llm_into_valid_full_auto_dag() {
        let mock = Arc::new(MockLlmProvider::new("mock-planner", |_| {
            Ok(r#"{
              "title": "未白镇像素样段",
              "plan_summary": "拆分为总体设定、地图与剧情并行、终局 HTML 原型汇总 4 个小组",
              "tasks": [
                {
                  "id": "creative_direction",
                  "name": "主策划与世界观",
                  "description": "制定小镇背景与玩法规范",
                  "depends_on": [],
                  "model_tier": "strong",
                  "prompt": "输出小镇核心设定"
                },
                {
                  "id": "map_design",
                  "name": "地图与场景组",
                  "description": "设计网格地图与地标",
                  "depends_on": ["creative_direction"],
                  "model_tier": "weak",
                  "prompt": "设计 12x12 小镇地图"
                },
                {
                  "id": "story_npc",
                  "name": "剧情与 NPC 组",
                  "description": "设计 3 名 NPC 对话与支线",
                  "depends_on": ["creative_direction"],
                  "model_tier": "weak",
                  "prompt": "编写 3 名 NPC 对话"
                },
                {
                  "id": "final_delivery",
                  "name": "总控验收与可玩网页打包",
                  "description": "整合地图与对话输出单文件 HTML 可玩样段",
                  "depends_on": ["map_design", "story_npc"],
                  "model_tier": "strong",
                  "prompt": "整合为完整单文件 HTML"
                }
              ]
            }"#.into())
        }));

        let req = GoalPlanRequest {
            goal: "制作一个复古像素风小镇可交互游戏样段，全程免确认自动完成".into(),
            title: None,
            autonomy: AutonomyMode::FullAuto,
            max_squads: Some(4),
            workspace_dir: None,
            auto_dispatch: true,
        };

        let planned = plan_goal_into_graph(&req, Some(mock), "deepseek-chat")
            .await
            .unwrap();
        assert_eq!(planned.graph.title, "未白镇像素样段");
        assert_eq!(planned.graph.units.len(), 4);
        assert!(planned
            .graph
            .units
            .iter()
            .all(|u| u.acceptance.autonomy == AutonomyMode::FullAuto));
        assert!(planned.planner_mode.starts_with("live_llm:"));
    }

    #[tokio::test]
    async fn planner_enables_file_split_coding_agent_when_workspace_dir_set() {
        let mock = Arc::new(MockLlmProvider::new("mock-filesplit", |_| {
            Ok(r#"{
              "title": "modular-game",
              "tasks": [
                {"id": "spec", "description": "Write SPEC.md", "model_tier": "strong", "lock_paths": ["SPEC.md"]},
                {"id": "map_mod", "description": "Write map.js", "depends_on": ["spec"], "model_tier": "weak", "lock_paths": ["map.js"]},
                {"id": "final_delivery", "description": "Assemble index.html", "depends_on": ["map_mod"], "model_tier": "medium", "lock_paths": ["index.html"]}
              ]
            }"#.into())
        }));
        let req = GoalPlanRequest {
            goal: "Build modular web game".into(),
            title: None,
            autonomy: AutonomyMode::FullAuto,
            max_squads: Some(4),
            workspace_dir: Some("C:/tmp/demo-game".into()),
            auto_dispatch: false,
        };
        let planned = plan_goal_into_graph(&req, Some(mock), "deepseek-chat")
            .await
            .unwrap();
        assert_eq!(planned.graph.units.len(), 3);
        assert!(planned
            .graph
            .units
            .iter()
            .all(|u| matches!(u.worker, aimp_proto::WorkerKind::CodingAgent { .. })));
        assert_eq!(planned.graph.units[1].resource_claims[0].key, "map.js");
    }
}
