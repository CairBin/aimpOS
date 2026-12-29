import React, { useState } from 'react';
import { Archive, FileArchive, Layers, Plus, Rocket, Search } from 'lucide-react';
import { useNavigate, useSearchParams } from 'react-router-dom';
import { apiJson, downloadWithAuth, fmtDateTime, isSmokeTestGraph } from '../api/client';
import { StatusPill } from '../components/StatusPill';
import { useAimp } from '../context/AimpContext';
import type { GraphSummary } from '../types';

const DEFAULT_SWARM_JSON = JSON.stringify(
  {
    title: 'rust-module-build',
    autonomy: 'full_auto',
    tasks: [
      {
        id: 'implement_core',
        name: '核心模块实现',
        description: '生成最小可运行的 Rust crate 结构与单元测试',
        model_tier: 'weak',
        runtime_kind: 'host_process',
        prompt: '请输出 Rust crate 结构、源代码与单元测试。',
      },
    ],
  },
  null,
  2
);

function overallState(g: GraphSummary): string {
  if (g.processes.some((p) => p.state === 'failed' || p.state === 'killed')) return 'failed';
  if (g.processes.some((p) => p.state === 'paused_quota')) return 'paused_quota';
  if (g.processes.some((p) => p.state === 'waiting_approval')) return 'waiting_approval';
  if (g.processes.some((p) => ['running', 'scheduled', 'migrating'].includes(p.state))) return 'running';
  if (g.total_units > 0 && g.completed_units >= g.total_units) return 'completed';
  return 'pending';
}

export const TasksPage: React.FC = () => {
  const { auth, graphs, hideDemoGraphs, setHideDemoGraphs, setSelectedGraphId, canWrite, refreshAll } = useAimp();
  const [searchParams] = useSearchParams();
  const navigate = useNavigate();

  const [composerOpen, setComposerOpen] = useState(searchParams.get('new') === '1');
  const [composerMode, setComposerMode] = useState<'goal' | 'milestone' | 'swarm'>('goal');
  const [goal, setGoal] = useState('');
  const [title, setTitle] = useState('');
  const [workspaceDir, setWorkspaceDir] = useState('');
  const [autonomy, setAutonomy] = useState<'full_auto' | 'supervised'>('full_auto');
  const [maxSquads, setMaxSquads] = useState(4);
  const [milestonesCount, setMilestonesCount] = useState(3);
  const [swarmJson, setSwarmJson] = useState(DEFAULT_SWARM_JSON);
  const [submitting, setSubmitting] = useState(false);
  const [statusMsg, setStatusMsg] = useState('');
  const [actionError, setActionError] = useState('');
  const [busyId, setBusyId] = useState('');

  const [query, setQuery] = useState('');
  const [stateFilter, setStateFilter] = useState<'all' | 'active' | 'done' | 'paused'>('all');

  const filtered = graphs.filter((g) => {
    if (hideDemoGraphs && isSmokeTestGraph(g.title)) return false;
    const st = overallState(g);
    if (stateFilter === 'active' && !['running', 'waiting_approval', 'pending'].includes(st)) return false;
    if (stateFilter === 'done' && st !== 'completed') return false;
    if (stateFilter === 'paused' && st !== 'paused_quota') return false;
    if (query.trim()) {
      const q = query.trim().toLowerCase();
      if (!`${g.title} ${g.graph_id} ${g.owner_id || 'system'}`.toLowerCase().includes(q)) return false;
    }
    return true;
  });

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setSubmitting(true);
    setStatusMsg('');
    try {
      if (composerMode === 'goal') {
        if (!goal.trim()) throw new Error('请输入目标描述');
        const res = await apiJson<{ graph_id: string; title: string; compiled_units: number }>(
          '/api/v1/goals/plan-and-run',
          {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
              goal: goal.trim(),
              title: title.trim() || undefined,
              workspace_dir: workspaceDir.trim() || undefined,
              autonomy,
              max_squads: maxSquads,
              auto_dispatch: true,
            }),
          }
        );
        setSelectedGraphId(res.graph_id);
        setStatusMsg(`已启动「${res.title}」（${res.compiled_units} 个小组）`);
        setGoal('');
        await refreshAll();
        navigate('/overview');
      } else if (composerMode === 'milestone') {
        if (!goal.trim()) throw new Error('请输入大型项目目标');
        const res = await apiJson<{ title: string; stages: unknown[] }>('/api/v1/milestones/start', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            goal: goal.trim(),
            title: title.trim() || undefined,
            workspace_dir: workspaceDir.trim() || undefined,
            autonomy,
            milestones_count: milestonesCount,
            squads_per_milestone: maxSquads,
          }),
        });
        setStatusMsg(`已启动多里程碑项目「${res.title}」（共 ${res.stages.length} 阶段）`);
        setGoal('');
        await refreshAll();
      } else {
        const parsed = JSON.parse(swarmJson);
        const res = await apiJson<{ graph_id: string; compiled_units: number }>('/api/v1/swarm/compile-submit', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(parsed),
        });
        setSelectedGraphId(res.graph_id);
        setStatusMsg(`已编译提交 Swarm DAG（${res.compiled_units} 个单元）`);
        await refreshAll();
        navigate('/overview');
      }
    } catch (err) {
      setStatusMsg(`提交失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setSubmitting(false);
    }
  };

  const graphAction = async (gid: string, action: 'archive' | 'download') => {
    if (busyId) return;
    if (action === 'archive' && !window.confirm('归档后该任务会从当前列表移除。确定归档吗？')) return;
    setBusyId(gid);
    setActionError('');
    try {
      if (action === 'archive') {
        await apiJson(`/api/v1/graphs/${gid}/archive`, { method: 'POST' });
        await refreshAll();
      } else {
        await downloadWithAuth(`/api/v1/graphs/${gid}/bundle.zip`, `aimp_${gid.slice(0, 8)}_deliverables.zip`);
      }
    } catch (e) {
      setActionError(e instanceof Error ? e.message : '操作失败，请重试');
    } finally {
      setBusyId('');
    }
  };

  return (
    <div className="space-y-5">
      {/* Header & Search */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-1 flex-wrap items-center gap-2">
          <div className="relative min-w-[min(100%,240px)] flex-1 max-w-md">
            <Search className="pointer-events-none absolute top-4 left-3 h-4 w-4 text-slate-400" />
            <input
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              aria-label="搜索任务" placeholder="搜索标题、ID 或账号..."
              className="ui-input pl-10"
            />
          </div>
          <div className="inline-flex flex-wrap rounded-xl border border-slate-200 bg-white p-1 text-sm dark:border-slate-700 dark:bg-slate-900">
            {(
              [
                ['all', '全部'],
                ['active', '运行中'],
                ['done', '已完成'],
                ['paused', '额度休眠'],
              ] as const
            ).map(([k, lbl]) => (
              <button
                key={k}
                type="button"
                aria-pressed={stateFilter === k} onClick={() => setStateFilter(k)}
                className={`min-h-11 rounded-lg px-2.5 py-2 font-semibold transition ${
                  stateFilter === k
                    ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/20 dark:text-blue-300'
                    : 'text-slate-500 hover:text-slate-900 dark:text-slate-400'
                }`}
              >
                {lbl}
              </button>
            ))}
          </div>
          <label className="inline-flex min-h-11 cursor-pointer items-center gap-2 text-sm text-slate-600 dark:text-slate-400">
            <input
              type="checkbox"
              checked={hideDemoGraphs}
              onChange={(e) => setHideDemoGraphs(e.target.checked)}
            />
            隐藏测试图
          </label>
        </div>

        {canWrite && (
          <button
            type="button"
            onClick={() => setComposerOpen((v) => !v)}
            className="ui-primary min-h-12 max-sm:w-full"
          >
            <Plus className="h-4 w-4" />
            {composerOpen ? '收起任务下发器' : '新建目标 / 派发任务'}
          </button>
        )}
      </div>

      {/* Goal / Milestone / Swarm Composer */}
      {composerOpen && canWrite && (
        <section className="rounded-2xl border border-blue-200 bg-white p-5 shadow-xs dark:border-blue-500/30 dark:bg-slate-900">
          <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
            <div className="grid w-full gap-1 rounded-xl border border-slate-200 bg-slate-50 p-1 text-sm sm:w-auto sm:grid-cols-3 dark:border-slate-700 dark:bg-slate-950">
              <button
                type="button"
                onClick={() => setComposerMode('goal')}
                className={`inline-flex min-h-11 items-center justify-center gap-2 rounded-lg px-3 py-2 font-semibold ${composerMode === 'goal' ? 'bg-white shadow-xs dark:bg-slate-800' : 'text-slate-500'}`}
              >
                <Rocket className="h-3.5 w-3.5" />
                一句话目标
              </button>
              <button
                type="button"
                onClick={() => setComposerMode('milestone')}
                className={`inline-flex min-h-11 items-center justify-center gap-2 rounded-lg px-3 py-2 font-semibold ${composerMode === 'milestone' ? 'bg-white shadow-xs dark:bg-slate-800' : 'text-slate-500'}`}
              >
                <Layers className="h-3.5 w-3.5" />
                多里程碑大型项目
              </button>
              <button
                type="button"
                onClick={() => setComposerMode('swarm')}
                className={`min-h-11 rounded-lg px-3 py-2 font-semibold ${composerMode === 'swarm' ? 'bg-white shadow-xs dark:bg-slate-800' : 'text-slate-500'}`}
              >
                Swarm JSON 编排
              </button>
            </div>
            {composerMode !== 'swarm' && (
              <div className="flex flex-wrap gap-1.5">
                <button
                  type="button"
                  onClick={() => {
                    setTitle('Rust 音频混音库原型');
                    setGoal('用 Rust 编写一个结构清晰的音频混音 crate，包含 Cargo.toml、src/lib.rs、基础单元测试与架构说明文档');
                  }}
                  className="ui-btn px-3"
                >
                  示例：Rust 工程
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setTitle('竞品架构深度调研');
                    setGoal('针对分布式多智能体编排框架做深度技术调研，输出架构对比矩阵、风险清单与落地路线图');
                  }}
                  className="ui-btn px-3"
                >
                  示例：技术调研
                </button>
              </div>
            )}
          </div>

          <form onSubmit={handleSubmit} className="space-y-3">
            {composerMode === 'swarm' ? (
              <textarea
                rows={10}
                value={swarmJson}
                onChange={(e) => setSwarmJson(e.target.value)}
                className="w-full rounded-xl border border-slate-300 bg-slate-950 p-3 font-mono text-xs text-slate-100 outline-none focus:border-blue-500 dark:border-slate-700"
              />
            ) : (
              <>
                <textarea
                  rows={3}
                  value={goal}
                  onChange={(e) => setGoal(e.target.value)}
                  placeholder="描述你的目标（Rust 工程、Python 工具、逆向重构、架构报告或游戏模块），00 总控会自动拆成多专业小组并行推进..."
                  className="w-full rounded-xl border border-slate-300 bg-slate-50 p-3 text-xs outline-none focus:border-blue-500 dark:border-slate-700 dark:bg-slate-950"
                />
                <div className="grid gap-3 md:grid-cols-4">
                  <div>
                    <label className="mb-1 block text-[11px] font-semibold text-slate-500">项目名称（可选）</label>
                    <input
                      value={title}
                      onChange={(e) => setTitle(e.target.value)}
                      placeholder="留空自动命名"
                      className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-semibold text-slate-500">
                      本地产出目录（可选，多文件写盘）
                    </label>
                    <input
                      disabled={!auth?.can_execute}
                      value={workspaceDir}
                      onChange={(e) => setWorkspaceDir(e.target.value)}
                      placeholder={auth?.can_execute ? '如 E:/work/my-crate' : '当前账号只允许模型任务'}
                      className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-semibold text-slate-500">自治模式</label>
                    <select
                      value={autonomy}
                      onChange={(e) => setAutonomy(e.target.value as 'full_auto' | 'supervised')}
                      className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
                    >
                      <option value="full_auto">全自动免确认（推荐）</option>
                      <option value="supervised">关键节点人工审批</option>
                    </select>
                  </div>
                  <div className="grid grid-cols-2 gap-2">
                    <div>
                      <label className="mb-1 block text-[11px] font-semibold text-slate-500">小组数</label>
                      <input
                        type="number"
                        min={1}
                        max={8}
                        value={maxSquads}
                        onChange={(e) => setMaxSquads(Number(e.target.value))}
                        className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
                      />
                    </div>
                    {composerMode === 'milestone' && (
                      <div>
                        <label className="mb-1 block text-[11px] font-semibold text-slate-500">阶段数</label>
                        <input
                          type="number"
                          min={2}
                          max={5}
                          value={milestonesCount}
                          onChange={(e) => setMilestonesCount(Number(e.target.value))}
                          className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
                        />
                      </div>
                    )}
                  </div>
                </div>
              </>
            )}

            <div className="flex flex-wrap items-center justify-between gap-3 pt-2">
              <span role="status" className="ui-muted break-all">{statusMsg}</span>
              <button
                type="submit"
                disabled={submitting}
                className="ui-primary max-sm:w-full"
              >
                {submitting ? '正在规划与派发...' : '启动执行'}
              </button>
            </div>
          </form>
        </section>
      )}

      {actionError && <div role="alert" className="ui-warning flex items-center justify-between gap-3">
        <span className="min-w-0 break-words">{actionError}</span>
        <button type="button" className="ui-btn" onClick={() => setActionError('')}>关闭</button>
      </div>}
      <section className="overflow-hidden rounded-2xl border border-slate-200 bg-white shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="overflow-x-auto">
          <table className="task-table w-full border-collapse text-left text-sm">
            <thead>
              <tr className="border-b border-slate-200 bg-slate-50 text-[11px] font-bold text-slate-500 dark:border-slate-800 dark:bg-slate-950">
                <th className="px-4 py-3">任务名称 / ID</th>
                <th className="px-4 py-3">状态与进度</th>
                <th className="px-4 py-3">真实文件产物</th>
                <th className="px-4 py-3">创建时间</th>
                <th className="px-4 py-3 text-right">操作</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {filtered.map((g) => {
                const st = overallState(g);
                const filesN = g.processes.reduce((a, p) => a + (p.artifact_files?.length || 0), 0);
                return (
                  <tr
                    key={g.graph_id}
                    className="transition hover:bg-slate-50/80 dark:hover:bg-slate-800/40"
                  >
                    <td className="px-4 py-3">
                      <button
                        type="button"
                        onClick={() => {
                          setSelectedGraphId(g.graph_id);
                          navigate('/overview');
                        }}
                        className="text-left font-semibold break-all text-slate-900 hover:text-blue-600 dark:text-slate-100 dark:hover:text-blue-400"
                      >
                        {g.title}
                      </button>
                      <div className="mt-1 font-mono text-xs break-all text-slate-500 dark:text-slate-400">
                        #{g.graph_id.slice(0, 8)} · {g.autonomy} · {g.owner_id || '系统 / 管理员'}
                      </div>
                    </td>
                    <td className="px-4 py-3">
                      <div className="flex items-center gap-2">
                        <StatusPill state={st} />
                        <span className="font-mono text-xs text-slate-500">
                          {g.completed_units}/{g.total_units} 小组
                        </span>
                      </div>
                    </td>
                    <td className="px-4 py-3 font-mono text-xs">
                      {filesN > 0 ? (
                        <span className="rounded bg-blue-50 px-2 py-0.5 font-semibold text-blue-700 dark:bg-blue-500/15 dark:text-blue-300">
                          {filesN} 个真实文件
                        </span>
                      ) : (
                        <span className="text-slate-400">文本报告</span>
                      )}
                    </td>
                    <td className="px-4 py-3 font-mono text-xs text-slate-500">
                      {fmtDateTime(g.created_at)}
                    </td>
                    <td className="px-4 py-3 text-right">
                      <div className="inline-flex flex-wrap items-center gap-3 whitespace-nowrap" aria-busy={busyId === g.graph_id}>
                        <button
                          type="button"
                          onClick={() => {
                            setSelectedGraphId(g.graph_id);
                            navigate('/overview');
                          }}
                          className="ui-btn px-3"
                        >
                          查看进度
                        </button>
                        <button
                          type="button"
                          disabled={!!busyId}
                          aria-label="下载任务图压缩包"
                          onClick={() => void graphAction(g.graph_id, 'download')}
                          className="ui-btn px-3 text-blue-700 dark:text-blue-300"
                        >
                          <FileArchive className="h-3 w-3" />
                          .zip
                        </button>
                        {canWrite && (
                          <button
                            type="button"
                            disabled={!!busyId}
                            aria-label="归档任务图"
                            onClick={() => void graphAction(g.graph_id, 'archive')}
                            title="归档任务图"
                            className="ui-icon border border-slate-200 dark:border-slate-700"
                          >
                            <Archive className="h-3.5 w-3.5" />
                          </button>
                        )}
                      </div>
                    </td>
                  </tr>
                );
              })}
              {!filtered.length && (
                <tr>
                  <td colSpan={5} className="py-12 text-center text-xs text-slate-500">
                    暂无符合条件的任务图。
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </section>
    </div>
  );
};
