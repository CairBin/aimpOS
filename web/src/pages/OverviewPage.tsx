import React, { useState } from 'react';
import {
  AlertTriangle,
  Boxes,
  Cpu,
  ShieldCheck,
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
import { apiJson, downloadWithAuth, fmtTime } from '../api/client';
import { StatusPill, TierBadge } from '../components/StatusPill';
import { TaskPickerPopover } from '../components/TaskPickerPopover';
import { useAimp } from '../context/AimpContext';

export const OverviewPage: React.FC = () => {
  const {
    overview,
    auth,
    nodes,
    connected,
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
  const [actionBusy, setActionBusy] = useState(false);
  const [failed, setFailed] = useState(false);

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
  approvals.filter(a => selectedGraphId === 'all' || a.graph_id === activeGraph?.graph_id).forEach((a) =>
    issues.push({ kind: 'approval', pid: a.process_id, text: `${a.detached ? '待确认重试' : '待审批'} [${a.task_id}] ${a.action_kind}: ${a.reason}` })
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
  if (nodes.length && nodes.every(node => node.maintenance)) {
    issues.push({ kind: 'warn', text: '当前在线节点均在维护中，新任务将等待恢复派发。' });
  } else if (overview?.nodes_online === 0) {
    issues.push({ kind: 'warn', text: auth?.role === 'supervisor' ? '没有可用节点，请联系管理员确认节点分配。' : '暂无在线节点，前往节点页查看接入方式。' });
  }

  const handleAction = async (action: 'wake' | 'archive') => {
    if (actionBusy || (action === 'archive' && !activeGraph)) return;
    if (action === 'archive' && !window.confirm('归档后该任务会从当前列表移除。确定归档吗？')) return;
    setActionBusy(true);
    setFailed(false);
    try {
      if (action === 'wake') {
        await apiJson('/api/v1/quota/resume-all', {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ reason: 'manual resume from Overview' }),
        });
        setFlash('已提交全部休眠任务的恢复请求');
      } else {
        await apiJson(`/api/v1/graphs/${activeGraph!.graph_id}/archive`, { method: 'POST' });
        setFlash(`已归档任务图「${activeGraph!.title}」`);
      }
      await refreshAll();
    } catch (err) {
      setFailed(true);
      setFlash(err instanceof Error ? err.message : '操作失败，请重试');
    } finally {
      setActionBusy(false);
    }
  };

  const downloadGraph = async (gid: string) => {
    setActionBusy(true);
    setFailed(false);
    setFlash('');
    try {
      await downloadWithAuth(`/api/v1/graphs/${gid}/bundle.zip`, `aimp_${gid.slice(0, 8)}_deliverables.zip`);
    } catch (e) {
      setFailed(true);
      setFlash(e instanceof Error ? e.message : '下载失败');
    } finally {
      setActionBusy(false);
    }
  };

  const submitFollowUp = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!activeGraph || !followUpText.trim()) return;
    setFollowUpBusy(true);
    setFailed(false);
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
      setFailed(true);
      setFlash(`迭代失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setFollowUpBusy(false);
    }
  };

  return (
    <div className="space-y-6">
      {!connected && <p role="status" className="ui-warning">{overview ? '同步中断，以下显示上次获取的数据。' : '正在获取集群状态…'}</p>}
      {flash && <div role={failed ? 'alert' : 'status'} className={`flex items-center justify-between gap-3 ${failed ? 'ui-warning' : 'ui-note'}`}>
        <span className="min-w-0 break-words">{flash}</span><button className="ui-btn" onClick={() => setFlash('')}>关闭</button>
      </div>}
      <div className="flex flex-wrap items-center justify-between gap-4">
        <TaskPickerPopover />
        {canWrite && <button type="button" onClick={() => navigate('/tasks?new=1')} className="ui-primary min-h-12 max-sm:w-full">
          <Plus className="size-5" />新建目标 / 派发任务
        </button>}
      </div>

      <section className="ui-panel" aria-label="项目进度和待处理事项">
        <div className="grid divide-y divide-slate-200 xl:grid-cols-[1.15fr_1fr] xl:divide-x xl:divide-y-0 dark:divide-slate-800">
          <div className="min-w-0 space-y-5 p-5 sm:p-7">
            <div className="flex items-center justify-between gap-2">
              <span className="ui-muted">当前项目进度</span>
              {activeGraph && selectedGraphId !== 'all' && <span className="text-sm text-blue-700 dark:text-blue-300">
                {activeGraph.autonomy === 'full_auto' ? '全自动免确认' : '人工审批'}
              </span>}
            </div>
            <h2 className="line-clamp-2 text-xl font-semibold break-words sm:text-2xl">
              {!activeGraph ? '等待下达首个目标' : selectedGraphId === 'all' ? `全部任务图汇总 (${graphs.length})` : activeGraph.title}
            </h2>
            <div>
              <div className="mb-3 flex items-baseline justify-between gap-2 tabular-nums">
                <span className="text-3xl font-semibold">{pct}<span className="ml-1 text-base">%</span></span>
                <span className="ui-muted">已完成 {doneCount} / {totalTasks} 个小组</span>
              </div>
              <div role="progressbar" aria-label="小组完成率" aria-valuenow={pct} className="h-2.5 overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800">
                <div className={`h-full rounded-full transition-[width] duration-300 ${pct === 100 ? 'bg-emerald-500' : 'bg-blue-600'}`} style={{ width: `${pct}%` }} />
              </div>
            </div>
            {activeGraph && selectedGraphId !== 'all' && <p className="ui-muted">创建于 {fmtTime(activeGraph.created_at)}</p>}
          </div>

          <div className="min-w-0 space-y-4 p-5 sm:p-7">
            <div className="flex items-center justify-between">
              <h2 className="font-semibold">待处理与告警</h2>
              <span className={`text-lg font-semibold tabular-nums ${issues.length ? 'text-amber-700 dark:text-amber-300' : 'text-slate-500'}`}>{issues.length}</span>
            </div>
            {issues.length ? (
              <ul className="max-h-52 divide-y divide-slate-100 overflow-y-auto dark:divide-slate-800">
                {issues.map((it, idx) => (
                  <li key={idx}>
                    <button type="button" onClick={() => it.pid ? openProcessDrawer(it.pid) : navigate('/cluster')}
                      className="flex min-h-12 w-full items-center gap-3 rounded-lg p-2 text-left text-sm hover:bg-slate-50 dark:hover:bg-slate-800">
                      <AlertTriangle className={`size-5 shrink-0 ${it.kind === 'error' ? 'text-red-500' : 'text-amber-500'}`} />
                      <span className="line-clamp-2 break-all">{it.text}</span>
                    </button>
                  </li>
                ))}
              </ul>
            ) : <div className="ui-muted flex items-center gap-3 py-5">
              <CheckCircle2 className="size-6 shrink-0 text-emerald-500" />
              {overview ? '当前视图没有阻塞或待审批事项' : '正在读取任务状态…'}
            </div>}
          </div>
        </div>
        {((activeGraph && selectedGraphId !== 'all') || (canWrite && pausedCount > 0)) && <div className="border-t border-slate-200 px-5 py-4 sm:px-7 dark:border-slate-800">
          <div className="flex flex-wrap items-center gap-2">
            {activeGraph && selectedGraphId !== 'all' && (
              <button
                type="button"
                disabled={actionBusy}
                onClick={() => void downloadGraph(activeGraph.graph_id)}
                className="inline-flex min-h-11 items-center gap-2 rounded-xl border border-blue-200 bg-blue-50 px-3 py-2.5 text-sm font-semibold text-blue-700 hover:bg-blue-100 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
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
                  className="inline-flex min-h-11 items-center gap-2 rounded-xl border border-slate-200 bg-white px-3 py-2.5 text-sm font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900"
                >
                  <Sparkles className="h-3.5 w-3.5 text-violet-500" />
                  继续迭代 (v2)
                </button>
                <button
                  type="button"
                  disabled={actionBusy} onClick={() => void handleAction('archive')}
                  className="inline-flex min-h-11 items-center gap-2 rounded-xl border border-slate-200 bg-white px-3 py-2.5 text-sm font-semibold text-slate-600 hover:border-slate-400 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                >
                  <Archive className="h-3.5 w-3.5" />
                  归档
                </button>
              </>
            )}
            {canWrite && pausedCount > 0 && (
              <button
                type="button"
                disabled={actionBusy} onClick={() => void handleAction('wake')}
                className="inline-flex items-center gap-1.5 rounded-xl min-h-11 bg-amber-700 px-3 py-2.5 text-sm font-semibold text-white hover:bg-amber-600"
              >
                <RotateCcw className="h-3.5 w-3.5" />
                恢复全部休眠任务 ({pausedCount})
              </button>
            )}
          </div>

        </div>}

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

      <section className="ui-panel" aria-label="运行概况">
        <dl className="grid grid-cols-2 gap-6 px-5 py-6 tabular-nums sm:px-7 md:grid-cols-4">
          {[
            ['在线节点', overview?.nodes_online],
            ['运行中', overview ? overview.processes_by_state.running ?? 0 : null],
            ['累计 Token', costs?.total_tokens.toLocaleString()],
            ['估算费用', costs ? `$${costs.total_estimated_cost_usd.toFixed(4)}` : null],
          ].map(([label, value]) => <div key={label} className="min-w-0">
            <dt className="ui-muted">{label}</dt><dd className="mt-2 text-xl font-semibold break-all sm:text-2xl">{value ?? '—'}</dd>
          </div>)}
        </dl>
        <div className="flex flex-wrap items-center gap-x-6 gap-y-2 border-t border-slate-200 px-5 py-3 text-sm text-slate-600 sm:px-7 dark:border-slate-800 dark:text-slate-300">
          <div className="flex min-w-0 flex-wrap items-center gap-2">
            <Cpu className="size-4" /><span className="break-all">{overview?.supervisor_model || '总控模型'}</span>
            {overview && <StatusPill state={overview.supervisor_llm_active ? 'completed' : 'pending'} labelOverride={overview.supervisor_llm_active ? '实时强模型' : '策略兜底'} />}
          </div>
          <button className="flex min-h-11 items-center gap-2 hover:text-blue-600" onClick={() => navigate('/audit')}>
            <ShieldCheck className={`size-4 ${overview?.audit_verified === false ? 'text-red-500' : ''}`} />
            SHA-256 审计 {overview && `${overview.audit_records} 条 · ${overview.audit_verified ? '完整' : '异常'}`}
          </button>
          <button className="flex min-h-11 items-center gap-2 font-medium text-blue-700 hover:underline sm:ml-auto dark:text-blue-300"
            onClick={() => navigate(auth?.protected && auth.role === 'admin' ? '/accounts' : '/cluster')}>
            <Boxes className="size-4" />{auth?.protected && auth.role === 'admin' ? '用户与节点' : '查看节点'}
          </button>
        </div>
      </section>
      {/* Squad Card Grid */}
      {scopedItems.length ? (
        <section className="grid gap-6 md:grid-cols-2 2xl:grid-cols-3">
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
                tabIndex={0}
                role="button"
                onKeyDown={e => {
                  if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); openProcessDrawer(proc.process_id); }
                }}
                onClick={() => openProcessDrawer(proc.process_id)}
                className="group cursor-pointer rounded-2xl border border-slate-200 bg-white p-5 transition-colors hover:border-blue-400 dark:border-slate-800 dark:bg-slate-900 dark:hover:border-blue-500/60"
              >
                <div className="mb-2.5 flex items-start justify-between gap-2">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="flex h-6 w-6 shrink-0 items-center justify-center rounded-lg bg-slate-100 font-mono text-[11px] font-bold text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                      {String(idx + 1).padStart(2, '0')}
                    </span>
                    <div className="min-w-0">
                      <h3 className="truncate font-mono text-sm font-bold text-slate-900 group-hover:text-blue-600 dark:text-slate-100 dark:group-hover:text-blue-400">
                        {proc.task_id}
                      </h3>
                      <div className="truncate text-[11px] text-slate-500">{unit?.name || proc.task_id}</div>
                    </div>
                  </div>
                  <StatusPill state={proc.state} />
                </div>

                <p className="line-clamp-3 min-h-[4rem] text-sm leading-relaxed text-slate-600 dark:text-slate-400">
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
