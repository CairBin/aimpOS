import React, { useState } from 'react';
import {
  AlertTriangle,
  Archive,
  CheckCircle2,
  FileArchive,
  GitBranch,
  Plus,
  RotateCcw,
  Sparkles,
  Terminal,
} from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { apiFetch, apiJson, downloadWithAuth, fmtTime } from '../api/client';
import { StatusPill, TierBadge } from '../components/StatusPill';
import { useAimp } from '../context/AimpContext';

export const OverviewPage: React.FC = () => {
  const {
    overview,
    nodes,
    graphs,
    approvals,
    costs,
    selectedGraphId,
    setSelectedGraphId,
    openProcessDrawer,
    canWrite,
    refreshAll,
  } = useAimp();
  const navigate = useNavigate();

  const [followUpOpen, setFollowUpOpen] = useState(false);
  const [followUpText, setFollowUpText] = useState('');
  const [followUpBusy, setFollowUpBusy] = useState(false);
  const [flash, setFlash] = useState('');

  const activeGraph =
    selectedGraphId === 'all'
      ? graphs[0] || null
      : graphs.find((g) => g.graph_id === selectedGraphId) || graphs[0] || null;
  const scopedGraphs = selectedGraphId === 'all' ? graphs : activeGraph ? [activeGraph] : [];

  const scopedItems = scopedGraphs.flatMap((g) => {
    const uMap = new Map(g.units.map((u) => [u.id, u]));
    return g.processes.map((p) => ({ graph: g, proc: p, unit: uMap.get(p.task_id) || null }));
  });

  const totalTasks = scopedItems.length;
  const doneCount = scopedItems.filter((x) => x.proc.state === 'completed').length;
  const pausedCount =
    overview?.paused_quota_processes ||
    scopedItems.filter((x) => x.proc.state === 'paused_quota').length;
  const pct = totalTasks ? Math.round((doneCount / totalTasks) * 100) : 0;

  const issues: Array<{ kind: 'approval' | 'error' | 'quota' | 'warn'; pid?: string; text: string }> = [];
  approvals.forEach((a) =>
    issues.push({ kind: 'approval', pid: a.process_id, text: `待审批 [${a.task_id}] ${a.action_kind}: ${a.reason}` })
  );
  scopedItems.forEach(({ proc }) => {
    if (proc.state === 'paused_quota') {
      issues.push({
        kind: 'quota',
        pid: proc.process_id,
        text: `额度休眠 [${proc.task_id}] ${proc.resume_after ? `预计 ${fmtTime(proc.resume_after)} 自动续跑` : '待余额恢复'}`,
      });
    } else if (['failed', 'killed', 'orphaned'].includes(proc.state)) {
      issues.push({
        kind: 'error',
        pid: proc.process_id,
        text: `执行异常 [${proc.task_id}] ${(proc.error || proc.state).slice(0, 80)}`,
      });
    }
  });
  if (!nodes.length) {
    issues.push({ kind: 'warn', text: '集群暂无在线计算节点，请启动 aimp node join 或 --with-local-node' });
  }

  const handleWakeAll = async () => {
    await apiFetch('/api/v1/quota/resume-all', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ reason: 'manual resume from Overview' }),
    });
    setFlash('已唤醒全部额度休眠任务，调度器正在重新派发');
    await refreshAll();
  };

  const handleArchive = async () => {
    if (!activeGraph) return;
    await apiFetch(`/api/v1/graphs/${activeGraph.graph_id}/archive`, { method: 'POST' });
    setFlash(`已归档任务图「${activeGraph.title}」`);
    await refreshAll();
  };

  const submitFollowUp = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeGraph || !followUpText.trim()) return;
    setFollowUpBusy(true);
    try {
      const res = await apiJson<{ graph_id: string; title: string }>(
        `/api/v1/graphs/${activeGraph.graph_id}/follow-up`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ instruction: followUpText.trim(), auto_dispatch: true }),
        }
      );
      setFollowUpOpen(false);
      setFollowUpText('');
      setSelectedGraphId(res.graph_id);
      setFlash(`已派生增量版本「${res.title}」并启动执行`);
      await refreshAll();
    } catch (err) {
      setFlash(`迭代失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setFollowUpBusy(false);
    }
  };

  return (
    <div className="space-y-5">
      {flash && (
        <div className="flex items-center justify-between rounded-xl border border-blue-200 bg-blue-50 px-4 py-2.5 text-xs font-medium text-blue-800 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-200">
          <span>{flash}</span>
          <button onClick={() => setFlash('')} className="text-blue-500 hover:underline">
            关闭
          </button>
        </div>
      )}

      {/* Top Hero Card */}
      <section className="overflow-hidden rounded-2xl border border-slate-200 bg-white shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="grid divide-y divide-slate-200 lg:grid-cols-3 lg:divide-x lg:divide-y-0 dark:divide-slate-800">
          {/* Col 1: 00 Supervisor */}
          <div className="space-y-2 p-5">
            <div className="flex items-center justify-between">
              <span className="text-xs font-bold text-slate-500">00 总控与监管者</span>
              <StatusPill
                state={overview?.supervisor_llm_active ? 'completed' : 'pending'}
                labelOverride={overview?.supervisor_llm_active ? '实时强模型' : '策略兜底'}
              />
            </div>
            <div className="font-mono text-sm font-bold text-slate-900 dark:text-slate-100">
              {overview?.supervisor_model || '-'}
            </div>
            <p className="text-xs leading-relaxed text-slate-500 dark:text-slate-400">
              在线节点 {overview?.nodes_online || 0} · 累计 {(costs?.total_tokens || 0).toLocaleString()} tokens ($
              {(costs?.total_estimated_cost_usd || 0).toFixed(4)}) · SHA-256 审计 {overview?.audit_records || 0} 条（
              {overview?.audit_verified === false ? '异常' : '链路完整'}）
            </p>
          </div>

          {/* Col 2: Current Project Progress */}
          <div className="space-y-2.5 p-5">
            <div className="flex items-center justify-between gap-2">
              <span className="text-xs font-bold text-slate-500">当前项目进度</span>
              {activeGraph && (
                <span className="rounded-full bg-slate-100 px-2 py-0.5 text-[10.5px] font-semibold text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                  {activeGraph.autonomy === 'full_auto' ? '全自动免确认' : '人工审批'}
                </span>
              )}
            </div>
            <div className="truncate text-base font-bold text-slate-900 dark:text-slate-100">
              {activeGraph
                ? selectedGraphId === 'all'
                  ? `全部任务图汇总 (${graphs.length})`
                  : activeGraph.title
                : '等待下达首个目标'}
            </div>
            <div className="h-2 w-full overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800">
              <div
                className={`h-full rounded-full transition-all duration-300 ${pct === 100 && totalTasks > 0 ? 'bg-emerald-500' : 'bg-blue-600'}`}
                style={{ width: `${pct}%` }}
              />
            </div>
            <div className="flex justify-between font-mono text-[11px] text-slate-500">
              <span>
                {doneCount}/{totalTasks} 小组完成 ({pct}%)
              </span>
              <span>{activeGraph ? fmtTime(activeGraph.created_at) : '-'}</span>
            </div>
          </div>

          {/* Col 3: Open Issues */}
          <div className="space-y-2 p-5">
            <div className="flex items-center justify-between">
              <span className="text-xs font-bold text-slate-500">待处理与告警</span>
              <span
                className={`rounded-full px-2 py-0.5 font-mono text-[11px] font-bold ${
                  issues.length
                    ? 'bg-amber-100 text-amber-700 dark:bg-amber-500/20 dark:text-amber-300'
                    : 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300'
                }`}
              >
                {issues.length}
              </span>
            </div>
            {issues.length ? (
              <ul className="space-y-1.5">
                {issues.slice(0, 3).map((it, idx) => (
                  <li key={idx}>
                    <button
                      type="button"
                      onClick={() => (it.pid ? openProcessDrawer(it.pid) : navigate('/cluster'))}
                      className="flex w-full items-start gap-2 rounded-lg bg-slate-50 px-2.5 py-1.5 text-left text-xs text-slate-700 hover:bg-slate-100 dark:bg-slate-950 dark:text-slate-300 dark:hover:bg-slate-800"
                    >
                      <AlertTriangle
                        className={`mt-0.5 h-3.5 w-3.5 shrink-0 ${it.kind === 'error' ? 'text-red-500' : 'text-amber-500'}`}
                      />
                      <span className="line-clamp-2">{it.text}</span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : (
              <div className="flex items-center gap-2 rounded-xl bg-emerald-50/70 px-3 py-2.5 text-xs text-emerald-700 dark:bg-emerald-500/10 dark:text-emerald-300">
                <CheckCircle2 className="h-4 w-4 shrink-0" />
                当前无阻塞或待审批事项，集群运行平稳。
              </div>
            )}
          </div>
        </div>

        {/* Clean Action Bar */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-200 bg-slate-50/80 px-5 py-3 dark:border-slate-800 dark:bg-slate-950/60">
          <div className="flex flex-wrap items-center gap-2">
            {activeGraph && selectedGraphId !== 'all' && (
              <button
                type="button"
                onClick={() =>
                  downloadWithAuth(
                    `/api/v1/graphs/${activeGraph.graph_id}/bundle.zip`,
                    `aimp_${activeGraph.graph_id.slice(0, 8)}_deliverables.zip`
                  )
                }
                className="inline-flex items-center gap-1.5 rounded-xl border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-semibold text-blue-700 hover:bg-blue-100 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
              >
                <FileArchive className="h-3.5 w-3.5" />
                下载整套产物 (.zip)
              </button>
            )}
            {canWrite && activeGraph && selectedGraphId !== 'all' && (
              <>
                <button
                  type="button"
                  onClick={() => setFollowUpOpen((v) => !v)}
                  className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900"
                >
                  <Sparkles className="h-3.5 w-3.5 text-violet-500" />
                  继续迭代 (v2)
                </button>
                <button
                  type="button"
                  onClick={handleArchive}
                  className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 bg-white px-3 py-1.5 text-xs font-semibold text-slate-600 hover:border-slate-400 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                >
                  <Archive className="h-3.5 w-3.5" />
                  归档
                </button>
              </>
            )}
            {canWrite && pausedCount > 0 && (
              <button
                type="button"
                onClick={handleWakeAll}
                className="inline-flex items-center gap-1.5 rounded-xl bg-amber-500 px-3 py-1.5 text-xs font-semibold text-white hover:bg-amber-600"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                立即恢复休眠任务 ({pausedCount})
              </button>
            )}
          </div>

          {canWrite && (
            <button
              type="button"
              onClick={() => navigate('/tasks?new=1')}
              className="inline-flex items-center gap-1.5 rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-semibold text-white shadow-xs hover:bg-blue-700"
            >
              <Plus className="h-3.5 w-3.5" />
              新建目标 / 派发任务
            </button>
          )}
        </div>

        {followUpOpen && activeGraph && (
          <form
            onSubmit={submitFollowUp}
            className="space-y-2.5 border-t border-slate-200 bg-blue-50/40 p-4 dark:border-slate-800 dark:bg-blue-950/20"
          >
            <div className="text-xs font-bold">
              基于「{activeGraph.title}」的已交付成果派生下一版本
            </div>
            <textarea
              rows={2}
              value={followUpText}
              onChange={(e) => setFollowUpText(e.target.value)}
              placeholder="输入增量修改需求，例如：补充错误处理、新增性能基准测试并修复边界问题..."
              className="w-full rounded-xl border border-slate-300 bg-white p-2.5 text-xs outline-none focus:border-blue-500 dark:border-slate-700 dark:bg-slate-900"
            />
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setFollowUpOpen(false)}
                className="rounded-lg border border-slate-300 px-3 py-1 text-xs font-semibold dark:border-slate-700"
              >
                取消
              </button>
              <button
                type="submit"
                disabled={followUpBusy}
                className="rounded-lg bg-blue-600 px-3.5 py-1 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-60"
              >
                {followUpBusy ? '规划中...' : '启动增量迭代'}
              </button>
            </div>
          </form>
        )}
      </section>

      {/* Squad Card Grid */}
      {scopedItems.length ? (
        <section className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
          {scopedItems.map(({ proc, unit }, idx) => {
            const realFiles = proc.artifact_files?.length || 0;
            const snippet = (
              proc.error ||
              (proc.state === 'completed'
                ? proc.output || proc.checkpoint?.summary
                : proc.checkpoint?.summary || proc.output) ||
              unit?.description ||
              '等待上游依赖完成...'
            )
              .replace(/\s+/g, ' ')
              .trim();
            return (
              <article
                key={proc.process_id}
                onClick={() => openProcessDrawer(proc.process_id)}
                className="group cursor-pointer rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs transition hover:-translate-y-0.5 hover:border-blue-400 hover:shadow-md dark:border-slate-800 dark:bg-slate-900 dark:hover:border-blue-500/60"
              >
                <div className="mb-2.5 flex items-start justify-between gap-2">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-slate-100 font-mono text-[11px] font-bold text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                      {String(idx + 1).padStart(2, '0')}
                    </span>
                    <div className="min-w-0">
                      <h3 className="truncate font-mono text-xs font-bold text-slate-900 group-hover:text-blue-600 dark:text-slate-100 dark:group-hover:text-blue-400">
                        {proc.task_id}
                      </h3>
                      <div className="truncate text-[11px] text-slate-500">{unit?.name || proc.task_id}</div>
                    </div>
                  </div>
                  <StatusPill state={proc.state} />
                </div>

                <p className="line-clamp-3 min-h-[3.2rem] text-xs leading-relaxed text-slate-600 dark:text-slate-400">
                  {snippet}
                </p>

                <div className="mt-3 flex flex-wrap items-center justify-between gap-2 border-t border-slate-100 pt-2.5 dark:border-slate-800">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <TierBadge tier={proc.active_tier} />
                    {unit?.has_worktree && (
                      <span className="inline-flex items-center gap-1 rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                        <GitBranch className="h-3 w-3" />
                        Worktree
                      </span>
                    )}
                    {realFiles > 0 && (
                      <span className="rounded bg-blue-50 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-blue-700 dark:bg-blue-500/15 dark:text-blue-300">
                        {realFiles} 真实文件
                      </span>
                    )}
                  </div>
                  <span className="inline-flex items-center gap-1 font-mono text-[10.5px] text-slate-400">
                    <Terminal className="h-3 w-3" />
                    {fmtTime(proc.updated_at)}
                  </span>
                </div>
              </article>
            );
          })}
        </section>
      ) : (
        <div className="rounded-2xl border border-dashed border-slate-300 bg-white p-12 text-center dark:border-slate-700 dark:bg-slate-900">
          <p className="text-sm font-semibold text-slate-700 dark:text-slate-300">暂无任务小组</p>
          <p className="mt-1 text-xs text-slate-500">前往「任务中心」下达自然语言目标或提交 Swarm DAG 任务图。</p>
        </div>
      )}
    </div>
  );
};
