import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Activity,
  BarChart3,
  Download,
  Filter,
  HardDrive,
  RefreshCw,
  ScrollText,
  Server,
  ShieldCheck,
  Terminal,
  Trash2,
} from 'lucide-react';
import { apiJson, fmtBytes, fmtTime } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type { AuditCenterSummary, AuditRecord } from '../types';

type AuditCategory = 'all' | 'permissions' | 'nodes' | 'resources' | 'storage' | 'tasks';

const categoryMeta: Record<AuditCategory, { label: string; color: string }> = {
  all: { label: '全部事件', color: 'bg-slate-100 text-slate-700 dark:bg-slate-800 dark:text-slate-200' },
  permissions: { label: '权限与配置', color: 'bg-violet-100 text-violet-700 dark:bg-violet-500/20 dark:text-violet-300' },
  nodes: { label: '节点操作', color: 'bg-blue-100 text-blue-700 dark:bg-blue-500/20 dark:text-blue-300' },
  resources: { label: '资源消耗', color: 'bg-amber-100 text-amber-800 dark:bg-amber-500/20 dark:text-amber-300' },
  storage: { label: '存储治理', color: 'bg-rose-100 text-rose-700 dark:bg-rose-500/20 dark:text-rose-300' },
  tasks: { label: '任务调度', color: 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300' },
};

const kindLabels: Record<string, { title: string; category: AuditCategory }> = {
  supervisor_account_changed: { title: 'Supervisor 账号权限变更', category: 'permissions' },
  permission_group_changed: { title: '用户组与权限模板变更', category: 'permissions' },
  config_changed: { title: '系统配置热更新', category: 'permissions' },
  node_policy_changed: { title: '节点注册/策略/维护操作', category: 'nodes' },
  node_offline: { title: '计算节点离线', category: 'nodes' },
  model_invoked: { title: '模型调用与 Token 消耗', category: 'resources' },
  model_escalated: { title: '模型档位升级', category: 'resources' },
  storage_quota_exceeded: { title: 'NAS 存储配额超限拦截', category: 'storage' },
  user_storage_purged: { title: '用户存储空间清理', category: 'storage' },
  storage_reconciled: { title: 'NAS 自动对账与孤立清理', category: 'storage' },
  control_plane_backup_created: { title: '控制面备份快照创建', category: 'storage' },
  graph_submitted: { title: '任务图提交', category: 'tasks' },
  task_scheduled: { title: '任务调度派发', category: 'tasks' },
  process_spawned: { title: '进程启动', category: 'tasks' },
  process_finished: { title: '进程终态完结', category: 'tasks' },
  task_migrated: { title: '任务跨节点迁移', category: 'tasks' },
  lease_acquired: { title: '资源租约获取', category: 'tasks' },
  lease_denied: { title: '资源租约冲突拒绝', category: 'tasks' },
  lease_released: { title: '资源租约释放', category: 'tasks' },
  supervision_requested: { title: '人工审批请求', category: 'tasks' },
  supervision_decided: { title: '审批决议落盘', category: 'tasks' },
};

function summarizeEvent(ev: Record<string, unknown>): string {
  const kind = String(ev.kind || '');
  switch (kind) {
    case 'supervisor_account_changed':
      return `用户 ${ev.user_id} · 动作 ${ev.action} · ${ev.enabled ? '启用' : '停用'}`;
    case 'permission_group_changed': {
      const users = Array.isArray(ev.affected_users) ? ev.affected_users.join(', ') : '';
      return `组 ${ev.group_id} · 动作 ${ev.action}${users ? ` · 影响用户: ${users}` : ''}`;
    }
    case 'config_changed':
      return `[${ev.section}] ${ev.summary}`;
    case 'node_policy_changed':
      return `节点 ${ev.name} · 动作 ${ev.action} · 模式 ${ev.mode}`;
    case 'node_offline':
      return `节点 ${ev.node_id} 离线 · 孤儿进程 ${ev.orphaned_processes}`;
    case 'storage_quota_exceeded':
      return `用户 ${ev.user_id} (${ev.resource}) 已用 ${fmtBytes(Number(ev.used_bytes || 0))} + 写入 ${fmtBytes(Number(ev.incoming_bytes || 0))} > 上限 ${fmtBytes(Number(ev.limit_bytes || 0))}`;
    case 'user_storage_purged':
      return `用户 ${ev.user_id} 已删除 ${ev.deleted_objects} 个对象，释放 ${fmtBytes(Number(ev.reclaimed_bytes || 0))}${ev.failed_objects ? `，另有 ${ev.failed_objects} 个删除失败` : ''}`;
    case 'storage_reconciled':
      return `扫描 ${ev.scanned_objects} 对象 · 孤立 ${ev.orphaned_objects} · 缺失 ${ev.missing_references} · 清理 ${ev.pruned_objects}（释放 ${fmtBytes(Number(ev.reclaimed_bytes || 0))}）`;
    case 'control_plane_backup_created':
      return `备份 ${ev.filename}（${fmtBytes(Number(ev.size_bytes || 0))}）${ev.uploaded_to_oss ? ' · 已同步至 NAS/OSS' : ''}`;
    case 'model_invoked':
      return `${ev.provider}/${ev.model} (${ev.tier}) · prompt ${ev.prompt_tokens} + completion ${ev.completion_tokens} tok · ${ev.latency_ms}ms`;
    default:
      return JSON.stringify(ev).slice(0, 220);
  }
}

export const AuditPage: React.FC = () => {
  const { logs, wsConnected, clearLogs } = useAimp();
  const [tab, setTab] = useState<'governance' | 'consumption' | 'logs'>('governance');

  const [summary, setSummary] = useState<AuditCenterSummary | null>(null);
  const [records, setRecords] = useState<AuditRecord[]>([]);
  const [category, setCategory] = useState<AuditCategory>('all');
  const [actorFilter, setActorFilter] = useState('');
  const [userFilter, setUserFilter] = useState('');
  const [searchText, setSearchText] = useState('');
  const [expandedSeq, setExpandedSeq] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);

  const [logFilter, setLogFilter] = useState('');

  const [exporting, setExporting] = useState(false);
  const [notice, setNotice] = useState('');
  const request = useRef<AbortController>();
  const filters = new URLSearchParams();
  if (category !== 'all') filters.set('category', category);
  if (actorFilter.trim()) filters.set('actor', actorFilter.trim());
  if (userFilter.trim()) filters.set('user_id', userFilter.trim());
  if (searchText.trim()) filters.set('q', searchText.trim());
  const query = filters.toString();

  const fetchAuditCenter = useCallback(async () => {
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    const { signal } = controller;
    setLoading(true);
    setNotice('');
    try {
      const sum = await apiJson<AuditCenterSummary>('/api/v1/audit/summary', { signal });
      const list = await apiJson<AuditRecord[]>(`/api/v1/audit?limit=200&${query}`, { signal });
      if (signal.aborted) return;
      setSummary(sum);
      setRecords(list);
    } catch {
      if (signal.aborted) return;
      setRecords([]);
      setSummary(null);
      setNotice('审计记录加载失败，请检查连接后刷新。');
    } finally {
      if (!signal.aborted) setLoading(false);
    }
  }, [query]);

  useEffect(() => {
    setRecords([]);
    setLoading(true);
    const timer = window.setTimeout(() => void fetchAuditCenter(), 180);
    return () => {
      clearTimeout(timer);
      request.current?.abort();
    };
  }, [fetchAuditCenter]);

  const displayedAudit = records.slice().reverse();

  const filteredLogs = logs.filter((l) => {
    if (!logFilter.trim()) return true;
    const q = logFilter.trim().toLowerCase();
    return `${l.stream} ${l.task_id || ''} ${l.line}`.toLowerCase().includes(q);
  });

  const exportFile = async (format: 'json' | 'csv') => {
    setExporting(true);
    setNotice('');
    try {
      // The timeline is capped; an export uses the complete filtered API result.
      const rows = await apiJson<AuditRecord[]>(`/api/v1/audit?${query}`);
      if (!Array.isArray(rows)) throw new Error();
      download(rows, format);
      setNotice(`已导出 ${rows.length} 条记录。`);
    } catch {
      setNotice('导出失败，请重新尝试。');
    } finally {
      setExporting(false);
    }
  };

  const download = (rows: AuditRecord[], format: 'json' | 'csv') => {
    let content = '';
    let mime = 'application/json;charset=utf-8';
    let ext = 'json';
    if (format === 'json') {
      content = JSON.stringify(rows, null, 2);
    } else {
      mime = 'text/csv;charset=utf-8';
      ext = 'csv';
      const esc = (v: unknown) => {
        const value = String(v ?? '');
        const safe = /^\s*[=+@-]/.test(value) ? "'" + value : value;
        return `"${safe.replace(/"/g, '""')}"`;
      };
      const header = ['seq', 'timestamp', 'actor', 'kind', 'summary', 'task_id', 'entry_hash', 'graph_id', 'prev_hash', 'event_json'].join(',');
      const lines = rows.map((r) => [
        r.seq,
        r.timestamp,
        r.actor,
        String(r.event.kind || ''),
        summarizeEvent(r.event),
        r.task_id || '',
        r.entry_hash,
        r.graph_id || '',
        r.prev_hash,
        JSON.stringify(r.event),
      ].map(esc).join(','));
      content = `\uFEFF${header}\n${lines.join('\n')}`;
    }
    const blob = new Blob([content], { type: mime });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `aimp-audit-${category}-${new Date().toISOString().slice(0, 19).replace(/[:T]/g, '-')}.${ext}`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const verified = summary?.audit_verified;

  return (
    <div className="space-y-5">
      {summary?.audit_pending && (
        <div role="alert" className="ui-warning">部分管理操作已保存，正在等待写入审计文件。请检查磁盘和写入权限，恢复后刷新以补记。</div>
      )}
      {/* Top KPI Cards */}
      <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-5">
        <div className="rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between text-xs text-slate-500">
            <span>防篡改哈希链</span>
            <ShieldCheck className={`h-4 w-4 ${verified ? 'text-emerald-500' : 'text-red-500'}`} />
          </div>
          <div className={`mt-1.5 text-lg font-bold ${verified ? 'text-emerald-700 dark:text-emerald-300' : 'text-red-600'}`}>
            {verified == null ? '等待校验' : verified ? '校验完整' : '发现异常'}
          </div>
          <div className="mt-0.5 font-mono text-[11px] text-slate-400">总事件 {summary?.total_events ?? records.length}</div>
        </div>

        {[
          { key: 'permissions' as const, label: '权限与配置变更', val: summary?.counts.permissions ?? 0, icon: ShieldCheck, color: 'text-violet-600' },
          { key: 'nodes' as const, label: '节点运维操作', val: summary?.counts.nodes ?? 0, icon: Server, color: 'text-blue-600' },
          { key: 'resources' as const, label: '模型资源消耗', val: summary?.counts.resources ?? 0, icon: Activity, color: 'text-amber-600' },
          { key: 'storage' as const, label: 'NAS 存储治理', val: summary?.counts.storage ?? 0, icon: HardDrive, color: 'text-rose-600' },
        ].map(({ key, label, val, icon: Icon, color }) => (
          <button
            key={key}
            type="button"
            onClick={() => { setTab('governance'); setCategory(key); }}
            className={`rounded-2xl border p-4 text-left shadow-2xs transition ${
              tab === 'governance' && category === key
                ? 'border-blue-500 bg-blue-50/40 dark:bg-blue-500/10'
                : 'border-slate-200 bg-white hover:border-blue-300 dark:border-slate-800 dark:bg-slate-900'
            }`}
          >
            <div className="flex items-center justify-between text-xs text-slate-500">
              <span>{label}</span>
              <Icon className={`h-4 w-4 ${color}`} />
            </div>
            <div className="mt-1.5 text-2xl font-bold tabular-nums">{val}</div>
            <div className="mt-0.5 text-[11px] text-slate-400">点击按分类筛选</div>
          </button>
        ))}
      </div>

      {/* Mode Switcher */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-slate-200 bg-white px-4 py-3 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="inline-flex flex-wrap rounded-xl bg-slate-100 p-1 dark:bg-slate-950">
          {[
            ['governance', '系统管理审计', ScrollText],
            ['consumption', '用户资源消耗账单', BarChart3],
            ['logs', '实时集群日志流', Terminal],
          ].map(([key, label, Icon]) => {
            const Cmp = Icon as React.FC<{ className?: string }>;
            const active = tab === key;
            return (
              <button
                key={key as string}
                type="button"
                onClick={() => setTab(key as typeof tab)}
                className={`inline-flex min-h-11 items-center gap-2 rounded-lg px-3.5 py-1.5 text-sm font-semibold transition ${
                  active
                    ? 'bg-white text-blue-700 shadow-xs dark:bg-slate-800 dark:text-blue-300'
                    : 'text-slate-600 dark:text-slate-400'
                }`}
              >
                <Cmp className="h-3.5 w-3.5" />
                {label as string}
              </button>
            );
          })}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {tab === 'governance' && (
            <>
              <button
                type="button"
                disabled={exporting || loading || !summary || summary.audit_pending}
                onClick={() => void exportFile('csv')}
                className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-slate-200 px-3 text-sm font-semibold disabled:opacity-50 hover:bg-slate-50 dark:border-slate-700 dark:hover:bg-slate-800"
              >
                <Download className="h-3.5 w-3.5" />导出 CSV
              </button>
              <button
                type="button"
                disabled={exporting || loading || !summary || summary.audit_pending}
                onClick={() => void exportFile('json')}
                className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-slate-200 px-3 text-sm font-semibold disabled:opacity-50 hover:bg-slate-50 dark:border-slate-700 dark:hover:bg-slate-800"
              >
                <Download className="h-3.5 w-3.5" />导出 JSON
              </button>
            </>
          )}
          <button
            type="button"
            onClick={() => void fetchAuditCenter()}
            disabled={loading}
            className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-slate-200 px-3 text-sm font-semibold disabled:opacity-50 hover:bg-slate-50 dark:border-slate-700 dark:hover:bg-slate-800"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />刷新
          </button>
        </div>
      </div>

      {/* Tab 1: Governance Audit Timeline */}
      {tab === 'governance' && (
        <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex flex-wrap items-center gap-1.5">
              <Filter className="mr-1 h-4 w-4 text-slate-400" />
              {(Object.keys(categoryMeta) as AuditCategory[]).map((cat) => (
                <button
                  key={cat}
                  type="button"
                  onClick={() => setCategory(cat)}
                  className={`min-h-11 rounded-xl px-3 py-1 text-sm font-semibold transition ${
                    category === cat
                      ? 'bg-blue-600 text-white'
                      : 'bg-slate-100 text-slate-600 hover:bg-slate-200 dark:bg-slate-800 dark:text-slate-300'
                  }`}
                >
                  {categoryMeta[cat].label}
                </button>
              ))}
            </div>
            <div className="flex flex-wrap items-center gap-2">
              <input
                value={userFilter}
                onChange={(e) => setUserFilter(e.target.value)}
                placeholder="按用户 ID 过滤"
                className="min-h-11 w-36 max-w-full rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm dark:border-slate-700 dark:bg-slate-950"
              />
              <input
                value={actorFilter}
                onChange={(e) => setActorFilter(e.target.value)}
                placeholder="按操作者过滤"
                className="min-h-11 w-36 max-w-full rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm dark:border-slate-700 dark:bg-slate-950"
              />
              <input
                value={searchText}
                onChange={(e) => setSearchText(e.target.value)}
                placeholder="搜索事件关键词..."
                className="min-h-11 w-52 max-w-full rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm dark:border-slate-700 dark:bg-slate-950"
              />
            </div>
          </div>

          <div role="status" className="flex flex-wrap justify-between gap-2 text-sm text-slate-600 dark:text-slate-300">
            <span>{loading ? '正在加载…' : `显示最近 ${records.length} 条，导出包含全部匹配记录。`}</span>
            <span>{exporting ? '正在导出…' : notice}</span>
          </div>
          <div className="max-h-[560px] space-y-2 overflow-y-auto pr-1">
            {displayedAudit.map((r) => {
              const kind = String(r.event.kind || 'event');
              const meta = kindLabels[kind] || { title: kind, category: 'tasks' as AuditCategory };
              const catInfo = categoryMeta[meta.category];
              const expanded = expandedSeq === r.seq;
              return (
                <div
                  key={r.seq}
                  className="rounded-xl border border-slate-200 bg-slate-50 p-3.5 transition hover:border-blue-300 dark:border-slate-800 dark:bg-slate-950"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-xs font-bold text-slate-500">#{r.seq}</span>
                      <span className={`rounded-full px-2 py-0.5 text-[11px] font-semibold ${catInfo.color}`}>
                        {catInfo.label}
                      </span>
                      <span className="text-xs font-bold text-slate-800 dark:text-slate-100">{meta.title}</span>
                      {r.task_id && <span className="font-mono text-[11px] text-blue-600 dark:text-blue-400">[{r.task_id}]</span>}
                    </div>
                    <div className="flex flex-wrap items-center gap-2 font-mono text-xs text-slate-500">
                      <span>操作者: {r.actor}</span>
                      <span>· {fmtTime(r.timestamp)}</span>
                      <button
                        type="button"
                        onClick={() => setExpandedSeq(expanded ? null : r.seq)}
                        aria-expanded={expanded}
                        className="min-h-11 rounded-lg border border-slate-300 px-3 text-xs hover:bg-slate-200 dark:border-slate-700 dark:hover:bg-slate-800"
                      >
                        {expanded ? '收起' : r.event.changes ? '查看权限变更' : '原始 JSON'}
                      </button>
                    </div>
                  </div>
                  <div className="mt-1.5 break-words text-sm text-slate-600 dark:text-slate-300">{summarizeEvent(r.event)}</div>
                  {expanded && (
                    <pre className="mt-2 overflow-x-auto rounded-lg bg-slate-900 p-3 font-mono text-[11px] text-slate-200">
                      {JSON.stringify({ ...r, entry_hash_prefix: r.entry_hash.slice(0, 16) }, null, 2)}
                    </pre>
                  )}
                </div>
              );
            })}
            {!loading && !notice && !displayedAudit.length && (
              <div className="py-12 text-center text-xs text-slate-400">当前筛选条件下暂无审计记录。</div>
            )}
          </div>
        </section>
      )}

      {/* Tab 2: Per-User Resource Consumption Ledger */}
      {tab === 'consumption' && (
        <section className="rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="text-sm font-bold">用户资源消耗与配额账单（按月统计）</h2>
              <p className="mt-0.5 text-xs text-slate-500">
                汇总每个 Supervisor 及系统任务的 Token、费用、模型调用次数、优先级/槽位预留与 NAS 独立空间使用率。
              </p>
            </div>
            <span className="font-mono text-xs text-slate-500">
              {summary?.resource_consumption[0]?.month_utc || ''} UTC
            </span>
          </div>
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs tabular-nums">
              <thead className="border-b border-slate-200 text-slate-500 dark:border-slate-800 dark:text-slate-400">
                <tr>
                  {['账号 / 用户组', '优先级 / 预留', '活跃 / 排队', '本月调用', '本月 Token', '估算费用', 'NAS 独立空间', '状态'].map((h) => (
                    <th key={h} className="py-2.5 pr-4 font-semibold">{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {(summary?.resource_consumption ?? []).map((u) => {
                  const pct = u.storage_limit_bytes
                    ? Math.min(100, Math.round((u.storage_used_bytes / Math.max(1, u.storage_limit_bytes)) * 100))
                    : null;
                  return (
                    <tr key={u.user_id} className="hover:bg-slate-50/70 dark:hover:bg-slate-800/40">
                      <td className="py-3 pr-4 font-mono font-semibold">
                        <div>{u.user_id}</div>
                        {u.group_id && <span className="text-[10px] font-normal text-blue-600 dark:text-blue-400">组: {u.group_id}</span>}
                      </td>
                      <td className="py-3 pr-4">
                        P{u.priority} {u.reserved_slots > 0 ? `· 预留 ${u.reserved_slots} 槽` : ''}
                      </td>
                      <td className="py-3 pr-4">{u.active_processes} / {u.queued_processes}</td>
                      <td className="py-3 pr-4">{u.model_calls.toLocaleString()} 次</td>
                      <td className="py-3 pr-4">
                        <div>{u.total_tokens.toLocaleString()}</div>
                        <div className="text-[10px] text-slate-400">入 {u.prompt_tokens.toLocaleString()} / 出 {u.completion_tokens.toLocaleString()}</div>
                      </td>
                      <td className="py-3 pr-4 font-semibold">${u.estimated_cost_usd.toFixed(4)}</td>
                      <td className="py-3 pr-4">
                        <div>
                          {fmtBytes(u.storage_used_bytes)} / {u.storage_limit_bytes != null ? fmtBytes(u.storage_limit_bytes) : '∞'}
                        </div>
                        {pct != null && (
                          <div className="mt-1 h-1.5 w-28 overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
                            <div
                              className={`h-full rounded-full ${pct >= 95 ? 'bg-red-500' : pct >= 75 ? 'bg-amber-500' : 'bg-blue-500'}`}
                              style={{ width: `${pct}%` }}
                            />
                          </div>
                        )}
                      </td>
                      <td className="py-3 pr-4">
                        {u.blocked_by ? (
                          <span className="rounded-full bg-amber-100 px-2 py-0.5 text-[11px] font-semibold text-amber-800 dark:bg-amber-500/20 dark:text-amber-300">
                            受限: {u.blocked_by}
                          </span>
                        ) : u.enabled ? (
                          <span className="rounded-full bg-emerald-100 px-2 py-0.5 text-[11px] font-semibold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
                            正常
                          </span>
                        ) : (
                          <span className="rounded-full bg-slate-200 px-2 py-0.5 text-[11px] font-semibold text-slate-600 dark:bg-slate-700 dark:text-slate-300">
                            停用
                          </span>
                        )}
                      </td>
                    </tr>
                  );
                })}
                {!(summary?.resource_consumption?.length) && (
                  <tr>
                    <td colSpan={8} className="py-8 text-center text-slate-400">暂无资源消耗记录。</td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      )}

      {/* Tab 3: Live Cluster Log Stream */}
      {tab === 'logs' && (
        <section className="flex flex-col rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <h2 className="flex items-center gap-2 text-sm font-bold">
              <Terminal className="h-4 w-4 text-blue-500" />
              实时集群日志流
              <span
                className={`rounded-full px-2 py-0.5 font-mono text-[10px] ${
                  wsConnected
                    ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300'
                    : 'bg-amber-100 text-amber-700'
                }`}
              >
                {wsConnected ? 'WS 实时流' : '重连中'}
              </span>
            </h2>
            <div className="flex items-center gap-2">
              <input
                value={logFilter}
                onChange={(e) => setLogFilter(e.target.value)}
                placeholder="过滤 stream / 内容..."
                className="w-44 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs dark:border-slate-700 dark:bg-slate-950"
              />
              <button
                type="button"
                onClick={clearLogs}
                className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs font-semibold hover:bg-slate-100 dark:border-slate-700"
              >
                <Trash2 className="h-3 w-3" />清空
              </button>
            </div>
          </div>

          <div className="h-[540px] overflow-y-auto rounded-xl bg-slate-950 p-3.5 font-mono text-[11.5px] leading-relaxed text-slate-200">
            {filteredLogs.length ? (
              filteredLogs.map((l, idx) => (
                <div key={idx} className="break-all">
                  <span className="text-slate-500">[{fmtTime(l.timestamp)}]</span>{' '}
                  <span className="text-violet-400">{l.stream}</span>{' '}
                  {l.task_id && <span className="text-blue-400">[{l.task_id}] </span>}
                  <span>{l.line}</span>
                </div>
              ))
            ) : (
              <div className="py-12 text-center text-slate-500">等待实时节点日志事件...</div>
            )}
          </div>
        </section>
      )}
    </div>
  );
};
