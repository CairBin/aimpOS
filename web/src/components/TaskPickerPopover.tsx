import React, { useEffect, useRef, useState } from 'react';
import { ChevronDown, Search } from 'lucide-react';
import { fmtTime, isSmokeTestGraph } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type { GraphSummary } from '../types';
import { StatusPill } from './StatusPill';

function graphState(g: GraphSummary): string {
  if (g.processes.some((p) => p.state === 'failed' || p.state === 'killed')) return 'failed';
  if (g.processes.some((p) => p.state === 'paused_quota')) return 'paused_quota';
  if (g.processes.some((p) => p.state === 'waiting_approval')) return 'waiting_approval';
  if (g.processes.some((p) => ['running', 'scheduled', 'migrating'].includes(p.state))) return 'running';
  if (g.total_units > 0 && g.completed_units >= g.total_units) return 'completed';
  return 'pending';
}

function realFileCount(g: GraphSummary): number {
  return g.processes.reduce((acc, p) => acc + (p.artifact_files?.length || 0), 0);
}

export const TaskPickerPopover: React.FC = () => {
  const { graphs, selectedGraphId, setSelectedGraphId, hideDemoGraphs, setHideDemoGraphs } = useAimp();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<'all' | 'active' | 'done' | 'files'>('all');
  const wrapRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const onDocClick = (e: MouseEvent) => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setOpen(false);
    };
    document.addEventListener('click', onDocClick);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('click', onDocClick);
      document.removeEventListener('keydown', onKey);
    };
  }, []);

  const current =
    selectedGraphId === 'all' ? null : graphs.find((g) => g.graph_id === selectedGraphId) || graphs[0] || null;

  const filtered = graphs.filter((g) => {
    if (hideDemoGraphs && isSmokeTestGraph(g.title)) return false;
    const st = graphState(g);
    if (filter === 'active' && !['running', 'waiting_approval', 'paused_quota', 'pending'].includes(st)) return false;
    if (filter === 'done' && st !== 'completed') return false;
    if (filter === 'files' && realFileCount(g) === 0) return false;
    if (query.trim()) {
      const q = query.trim().toLowerCase();
      const hay = `${g.title} ${g.graph_id} ${g.processes.map((p) => p.task_id).join(' ')}`.toLowerCase();
      if (!hay.includes(q)) return false;
    }
    return true;
  });

  const curState = current ? graphState(current) : 'pending';
  const dotClass =
    curState === 'completed'
      ? 'bg-emerald-500'
      : curState === 'failed'
        ? 'bg-red-500'
        : ['waiting_approval', 'paused_quota'].includes(curState)
          ? 'bg-amber-500'
          : 'bg-blue-500';

  return (
    <div ref={wrapRef} className="relative min-w-0 max-sm:w-full">
      <button
        id="taskPickerBtn"
        aria-expanded={open}
        aria-controls={open ? 'taskPickerMenu' : undefined}
        type="button"
        onClick={() => setOpen((o) => !o)}
        className="flex min-h-12 w-full sm:min-w-[255px] sm:max-w-[420px] items-center gap-2 rounded-xl border border-slate-200 bg-white px-4 text-sm font-medium text-slate-800 shadow-2xs transition hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-100"
      >
        <span className={`h-2 w-2 shrink-0 rounded-full ${dotClass}`} />
        <span className="flex-1 truncate text-left">
          {selectedGraphId === 'all'
            ? `全部任务汇总 (${graphs.length})`
            : current
              ? current.title
              : '暂无任务图'}
        </span>
        <span className="rounded-full bg-slate-100 px-1.5 py-0.5 font-mono text-[10.5px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
          {selectedGraphId === 'all'
            ? `${graphs.length} 图`
            : current
              ? `${current.completed_units}/${current.total_units}`
              : '0/0'}
        </span>
        <ChevronDown className="h-3.5 w-3.5 shrink-0 text-slate-400" />
      </button>

      {open && (
        <div
          id="taskPickerMenu"
          className="absolute top-14 left-0 z-20 max-h-[min(66dvh,36rem)] w-full overflow-auto sm:w-[460px] rounded-2xl border border-slate-200 bg-white shadow-2xl dark:border-slate-700 dark:bg-slate-900"
        >
          <div className="space-y-2 border-b border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-950/70">
            <div className="relative">
              <Search className="pointer-events-none absolute top-4 left-3 size-4 text-slate-400" />
              <input
                id="taskPickerSearch"
                type="search"
                autoFocus
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder="搜索任务名称、ID 或小组名..."
                className="w-full rounded-xl border border-slate-200 bg-white min-h-12 py-2 pr-3 pl-10 text-sm outline-none focus:border-blue-500 dark:border-slate-700 dark:bg-slate-900"
              />
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex flex-wrap gap-1">
                {(
                  [
                    ['all', '全部'],
                    ['active', '进行中'],
                    ['done', '已完成'],
                    ['files', '含真实文件'],
                  ] as const
                ).map(([k, lbl]) => (
                  <button
                    key={k}
                    type="button"
                    onClick={() => setFilter(k)}
                    className={`rounded-full border px-2.5 min-h-11 py-2 text-xs font-semibold transition ${
                      filter === k
                        ? 'border-blue-300 bg-blue-50 text-blue-700 dark:border-blue-500/40 dark:bg-blue-500/20 dark:text-blue-300'
                        : 'border-slate-200 bg-white text-slate-500 hover:text-slate-800 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-400'
                    }`}
                  >
                    {lbl}
                  </button>
                ))}
              </div>
              <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-slate-500">
                <input
                  type="checkbox"
                  checked={hideDemoGraphs}
                  onChange={(e) => setHideDemoGraphs(e.target.checked)}
                />
                隐藏测试图
              </label>
            </div>
          </div>

          <div className="space-y-1 p-2">
            {filtered.length ? (
              filtered.map((g) => {
                const st = graphState(g);
                const filesN = realFileCount(g);
                const isSel = selectedGraphId === g.graph_id;
                return (
                  <button
                    key={g.graph_id}
                    type="button"
                    onClick={() => {
                      setSelectedGraphId(g.graph_id);
                      setOpen(false);
                    }}
                    className={`w-full rounded-xl border px-3 py-2.5 text-left transition ${
                      isSel
                        ? 'border-blue-300 bg-blue-50/70 dark:border-blue-500/40 dark:bg-blue-500/15'
                        : 'border-transparent hover:border-slate-200 hover:bg-slate-50 dark:hover:border-slate-800 dark:hover:bg-slate-800/50'
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="truncate text-xs font-semibold text-slate-900 dark:text-slate-100">
                        {g.title}
                      </span>
                      <StatusPill
                        state={st}
                        labelOverride={st === 'completed' ? `${g.completed_units}/${g.total_units} 完成` : undefined}
                      />
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-2 font-mono text-[10.5px] text-slate-500">
                      <span>{fmtTime(g.created_at)}</span>
                      <span>#{g.graph_id.slice(0, 8)}</span>
                      <span>{g.total_units} 小组</span>
                      {filesN > 0 && (
                        <span className="rounded bg-violet-100 px-1.5 py-0.2 text-[10px] font-semibold text-violet-700 dark:bg-violet-500/20 dark:text-violet-300">
                          {filesN} 真实文件
                        </span>
                      )}
                    </div>
                  </button>
                );
              })
            ) : (
              <div className="py-8 text-center text-xs text-slate-500">
                没有匹配的任务（可清空搜索或取消勾选「隐藏测试图」）
              </div>
            )}
          </div>

          <div className="sticky bottom-0 flex flex-wrap items-center justify-between gap-2 border-t border-slate-200 bg-slate-50 px-3 py-2 dark:border-slate-800 dark:bg-slate-950">
            <button
              type="button"
              onClick={() => {
                setSelectedGraphId('all');
                setOpen(false);
              }}
              className="rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900"
            >
              查看全部任务汇总
            </button>
            <span className="font-mono text-xs text-slate-500">
              显示 {filtered.length} / {graphs.length}
            </span>
          </div>
        </div>
      )}
    </div>
  );
};
