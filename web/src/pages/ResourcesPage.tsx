import { useCallback, useEffect, useState } from 'react';
import { Cpu, Database, ListChecks, RefreshCw, Search, Wallet } from 'lucide-react';
import { apiJson, fmtBytes, fmtDateTime } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type { UserResourceConsumption as Row } from '../types';

const number = (value: number) => value.toLocaleString('zh-CN');
const cost = (value: number) => 'US$ ' + value.toLocaleString('zh-CN', { maximumFractionDigits: 4 });
const finished = (r: Row) => r.completed_tasks + r.failed_tasks + r.killed_tasks;
const sum = (rows: Row[], measure: (r: Row) => number) => rows.reduce((n, r) => n + measure(r), 0);

function Usage({ label, value, limit, format = number }: {
  label: string; value: number; limit?: number | null; format?: (n: number) => string;
}) {
  const pct = limit != null && limit > 0 ? Math.round(value / limit * 100) : null;
  return <div className="min-w-0 space-y-2">
    <div className="flex flex-wrap items-baseline justify-between gap-1">
      <span className="ui-muted">{label}</span>
      <strong className="break-all text-sm">{format(value)}
        {limit != null && <span className="font-normal text-slate-500"> / {format(limit)}</span>}
      </strong>
    </div>
    {pct == null ? <div className="text-xs text-slate-500 dark:text-slate-400">{limit === 0 ? '上限为 0' : '未设上限'}</div> :
      <div className="flex items-center gap-3">
        <div className="h-2 flex-1 overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800">
          <div className={`h-full rounded-full ${pct >= 100 ? 'bg-red-500' : pct >= 80 ? 'bg-amber-500' : 'bg-blue-500'}`}
            style={{ width: Math.min(100, pct) + '%' }} />
        </div>
        <span className="text-xs font-semibold">{pct}%</span>
      </div>}
  </div>;
}

function UserCard({ row: r }: { row: Row }) {
  const tasks = finished(r);
  const segments = [
    { name: '完成', n: r.completed_tasks, color: 'bg-emerald-500' },
    { name: '失败', n: r.failed_tasks, color: 'bg-red-500' },
    { name: '终止', n: r.killed_tasks, color: 'bg-slate-400' },
  ];
  return <article className="ui-panel min-w-0 space-y-5 p-5 sm:p-6">
    <header className="flex flex-wrap items-start justify-between gap-3">
      <div className="min-w-0">
        <h3 className="break-all font-mono text-lg font-semibold">{r.user_id}</h3>
        <p className="ui-muted break-all">{r.group_id || '未分组'} · 优先级 {r.priority} · 预留 {r.reserved_slots} 槽</p>
      </div>
      <span className={r.enabled && !r.blocked_by ? 'text-sm text-emerald-700 dark:text-emerald-400' : 'text-sm text-amber-700 dark:text-amber-400'}>
        {!r.enabled ? '已停用' : r.blocked_by ? '配额受限' : '已启用'}
      </span>
    </header>
    {r.blocked_by && <p className="ui-warning break-all">{r.blocked_by}</p>}
    <div className="grid gap-x-7 gap-y-5 sm:grid-cols-2">
      <Usage label="使用槽位" value={r.active_processes} limit={r.max_concurrent} />
      <Usage label="存储" value={r.storage_used_bytes} limit={r.storage_limit_bytes} format={fmtBytes} />
      <Usage label="本月 Token" value={r.total_tokens} limit={r.monthly_tokens} />
      <Usage label="本月估算费用" value={r.estimated_cost_usd} limit={r.monthly_cost_usd} format={cost} />
    </div>
    <div className="space-y-3 border-t border-slate-200 pt-4 text-sm dark:border-slate-800">
      <div className="flex flex-wrap justify-between gap-2">
        <strong>本月已结束 {number(tasks)} 项</strong>
        <span>排队 {r.queued_processes} · 待批 {r.waiting_approval} · 暂停 {r.paused_quota}</span>
      </div>
      {tasks > 0 && <div className="flex h-2 overflow-hidden rounded-full">
        {segments.map(s => <div key={s.name} className={s.color} style={{ width: s.n / tasks * 100 + '%' }} />)}
      </div>}
      <div className="flex flex-wrap gap-x-5 gap-y-2">{segments.map(s =>
        <span className="inline-flex items-center gap-2" key={s.name}><i className={`size-2 rounded-full ${s.color}`} />{s.name} {number(s.n)}</span>)}</div>
    </div>
    <details className="border-t border-slate-200 dark:border-slate-800">
      <summary className="min-h-11 cursor-pointer pt-3 text-sm font-medium text-blue-700 dark:text-blue-400">资源明细 · {r.nodes_in_use} 个节点 · {number(r.model_calls)} 次模型调用</summary>
      <dl className="ui-muted space-y-3 pt-2">
        {[
          ['Docker 已分配', `${r.docker_allocated.cpu_millis / 1000} 核 · ${r.docker_allocated.memory_mb} MB · ${r.docker_allocated.gpus} GPU`],
          ['输入 / 输出 Token', `${number(r.prompt_tokens)} / ${number(r.completion_tokens)}`],
          ['交付物 / 工作区', `${fmtBytes(r.deliverable_bytes)} / ${fmtBytes(r.workspace_snapshot_bytes)}`],
        ].map(([label, value]) => <div className="flex flex-wrap justify-between gap-2" key={label}><dt>{label}</dt><dd>{value}</dd></div>)}
      </dl>
    </details>
  </article>;
}

export function ResourcesPage() {
  const { auth } = useAimp();
  const own = auth?.role === 'supervisor';
  const [rows, setRows] = useState<Row[]>([]);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [updated, setUpdated] = useState('');
  const [query, setQuery] = useState('');
  const [sort, setSort] = useState<'active_processes' | 'total_tokens' | 'storage_used_bytes' | 'tasks'>('active_processes');
  const refresh = useCallback(async () => {
    setBusy(true);
    try {
      const data = await apiJson<Row[]>('/api/v1/resources/users');
      setRows(data.filter(r => r.user_id !== '_system' && (!own || r.user_id === auth?.user_id)));
      setUpdated(new Date().toISOString());
      setError('');
    } catch (e) { setError(e instanceof Error ? e.message : '资源读取失败'); }
    finally { setBusy(false); }
  }, [auth?.user_id, own]);
  useEffect(() => {
    void refresh();
    const timer = setInterval(() => { if (!document.hidden) void refresh(); }, 15000);
    return () => clearInterval(timer);
  }, [refresh]);
  const measure = (r: Row) => sort === 'tasks' ? finished(r) : r[sort];
  const visible = rows.filter(r => [r.user_id, r.group_id || ''].some(t => t.toLowerCase().includes(query.toLowerCase().trim())))
    .sort((a,b) => measure(b) - measure(a) || a.user_id.localeCompare(b.user_id));
  const stats = [
    { name: '占用槽位', value: number(sum(visible, r => r.active_processes)), icon: Cpu },
    { name: '本月 Token', value: number(sum(visible, r => r.total_tokens)), icon: Wallet },
    { name: '当前存储', value: fmtBytes(sum(visible, r => r.storage_used_bytes)), icon: Database },
    { name: '本月已结束任务', value: number(sum(visible, finished)), icon: ListChecks },
  ];
  return <div className="space-y-5 tabular-nums">
    <section className="ui-panel space-y-6 p-5 sm:p-7">
      <div className="flex flex-wrap items-center justify-between gap-4">
        <div><h2 className="text-xl font-semibold">{own ? '我的资源' : 'Supervisor 资源用量'}</h2>
          <p className="ui-muted mt-1">{rows[0]?.month_utc || new Date().toISOString().slice(0,7)} UTC · {visible.length} 个用户{updated && ` · ${fmtDateTime(updated)} 更新`}</p>
        </div>
        <button className="ui-btn" onClick={() => void refresh()} disabled={busy}><RefreshCw className={`size-4 ${busy ? 'animate-spin' : ''}`} />刷新</button>
      </div>
      {!own && <div className="flex flex-wrap gap-3">
        <label className="relative min-w-0 flex-1 basis-56"><Search className="absolute left-3 top-3.5 size-4 text-slate-500"/>
          <input className="ui-input pl-10" aria-label="筛选用户或组" placeholder="搜索用户或组" value={query} onChange={e => setQuery(e.target.value)} /></label>
        <select className="ui-input sm:w-auto" aria-label="按用量排序" value={sort} onChange={e => setSort(e.target.value as typeof sort)}>
          <option value="active_processes">槽位从多到少</option><option value="total_tokens">Token 从多到少</option>
          <option value="storage_used_bytes">存储从多到少</option><option value="tasks">任务从多到少</option>
        </select>
      </div>}
      <div className="grid grid-cols-2 gap-5 lg:grid-cols-4">{stats.map(s => <div key={s.name}>
        <div className="ui-muted flex items-center gap-2"><s.icon className="size-4 text-blue-500"/>{s.name}</div>
        <div className="mt-2 break-all text-xl font-semibold tracking-tight sm:text-2xl">{updated ? s.value : '—'}</div>
      </div>)}</div>
    </section>
    {error && <p role="alert" className="ui-warning">{error}，请刷新重试。</p>}
    {updated && !visible.length && <p className="ui-panel p-7 text-center">{query ? '没有匹配的用户' : '暂无 Supervisor 账号记录'}</p>}
    <div className="grid gap-5 2xl:grid-cols-2">{visible.map(row => <UserCard key={row.user_id} row={row} />)}</div>
    <p className="ui-muted">槽位和存储显示当前用量。已结束任务按进程最后更新时间计入当月，费用只包含内核收到的模型用量。Docker 显示任务分配额度。</p>
  </div>;
}
