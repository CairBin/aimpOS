import React, { useCallback, useEffect, useState } from 'react';
import { Link } from 'react-router-dom';
import {
  Activity,
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Cpu,
  Database,
  HardDrive,
  RefreshCw,
  Server,
  ShieldAlert,
  ShieldCheck,
  Users,
} from 'lucide-react';
import { apiJson, fmtBytes, fmtDateTime, fmtTime } from '../api/client';
import type { ClusterMonitorSummary } from '../types';

const healthBadge: Record<string, { label: string; cls: string }> = {
  healthy: {
    label: '集群运行健康',
    cls: 'border-emerald-200 bg-emerald-50 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-200',
  },
  degraded: {
    label: '存在降级或预警',
    cls: 'border-amber-200 bg-amber-50 text-amber-800 dark:border-amber-500/30 dark:bg-amber-500/15 dark:text-amber-200',
  },
  critical: {
    label: '存在严重异常告警',
    cls: 'border-red-200 bg-red-50 text-red-800 dark:border-red-500/30 dark:bg-red-500/15 dark:text-red-200',
  },
};

const statusDot: Record<string, { label: string; dot: string; badge: string }> = {
  online: {
    label: '在线',
    dot: 'bg-emerald-500',
    badge: 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300',
  },
  maintenance: {
    label: '维护中',
    dot: 'bg-amber-500',
    badge: 'bg-amber-100 text-amber-800 dark:bg-amber-500/20 dark:text-amber-300',
  },
  offline: {
    label: '已离线',
    dot: 'bg-rose-500',
    badge: 'bg-rose-100 text-rose-700 dark:bg-rose-500/20 dark:text-rose-300',
  },
  disabled: {
    label: '已停用',
    dot: 'bg-slate-400',
    badge: 'bg-slate-200 text-slate-600 dark:bg-slate-700 dark:text-slate-300',
  },
};

function Bar({ pct, warn = 75, crit = 90 }: { pct: number | null; warn?: number; crit?: number }) {
  if (pct == null) return <span className="text-slate-400">—</span>;
  const clamped = Math.max(0, Math.min(100, pct));
  const color = clamped >= crit ? 'bg-red-500' : clamped >= warn ? 'bg-amber-500' : 'bg-blue-600';
  return (
    <div className="flex items-center gap-2">
      <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
        <div className={`h-full rounded-full ${color}`} style={{ width: `${clamped}%` }} />
      </div>
      <span className="w-10 text-right font-mono text-[11px] tabular-nums">{clamped.toFixed(0)}%</span>
    </div>
  );
}

export const MonitorPage: React.FC = () => {
  const [data, setData] = useState<ClusterMonitorSummary | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  const load = useCallback(async () => {
    setLoading(true);
    setError('');
    try {
      const res = await apiJson<ClusterMonitorSummary>('/api/v1/monitor/summary');
      setData(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : '加载集群监控数据失败');
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void load();
    const timer = setInterval(() => void load(), 5000);
    return () => clearInterval(timer);
  }, [load]);

  if (!data && loading) {
    return <p role="status" className="ui-muted">正在加载集群监控视图...</p>;
  }
  if (!data) {
    return <div role="alert" className="ui-warning">{error || '暂无监控数据'}</div>;
  }

  const hb = healthBadge[data.health] ?? healthBadge.healthy;

  return (
    <div className="space-y-6">
      {/* Top Health Banner */}
      <div className={`flex flex-wrap items-center justify-between gap-3 rounded-2xl border px-5 py-4 ${hb.cls}`}>
        <div className="flex items-center gap-3">
          {data.health === 'healthy' ? (
            <CheckCircle2 className="h-6 w-6 shrink-0" />
          ) : data.health === 'critical' ? (
            <ShieldAlert className="h-6 w-6 shrink-0" />
          ) : (
            <AlertTriangle className="h-6 w-6 shrink-0" />
          )}
          <div>
            <div className="text-base font-bold">{hb.label}</div>
            <div className="mt-0.5 flex flex-wrap gap-x-4 gap-y-1 text-xs opacity-90">
              <span>在线节点 {data.online_nodes} / {data.total_nodes}</span>
              <span>活跃槽位 {data.used_slots} / {data.total_slots}</span>
              <span>总算力 {data.total_cpu_cores} 核 · {(data.total_memory_mb / 1024).toFixed(1)} GiB RAM · {data.total_gpus} GPU</span>
              <span>WS 端口：{data.ws_separated && data.ws_port ? `独立 :${data.ws_port}` : '与 Web 同端口'}</span>
            </div>
          </div>
        </div>
        <div className="flex items-center gap-2">
          <span className="font-mono text-[11px] opacity-75">更新于 {fmtTime(data.generated_at)}</span>
          <button
            type="button"
            onClick={() => void load()}
            disabled={loading}
            className="inline-flex items-center gap-1 rounded-xl border border-current/25 bg-white/70 px-3 py-1.5 text-xs font-semibold hover:bg-white dark:bg-slate-900/50"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${loading ? 'animate-spin' : ''}`} />
            刷新
          </button>
        </div>
      </div>

      {/* Anomaly Alerts Feed */}
      <section className="rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <AlertTriangle className="h-4 w-4 text-amber-500" />
            异常告警与待办中心 ({data.alerts.length})
          </h2>
          <span className="text-xs text-slate-500">集中汇聚节点掉线、高负载、配额受限、NAS 对账偏差与审计链异常</span>
        </div>
        {data.alerts.length > 0 ? (
          <div className="space-y-2">
            {data.alerts.map((a) => (
              <div
                key={a.id}
                className={`flex flex-wrap items-center justify-between gap-3 rounded-xl border px-4 py-3 text-xs ${
                  a.severity === 'critical'
                    ? 'border-red-200 bg-red-50/70 text-red-900 dark:border-red-500/30 dark:bg-red-500/10 dark:text-red-200'
                    : a.severity === 'warning'
                      ? 'border-amber-200 bg-amber-50/70 text-amber-900 dark:border-amber-500/30 dark:bg-amber-500/10 dark:text-amber-200'
                      : 'border-blue-200 bg-blue-50/60 text-blue-900 dark:border-blue-500/30 dark:bg-blue-500/10 dark:text-blue-200'
                }`}
              >
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2 font-bold">
                    <span className="rounded px-1.5 py-0.5 font-mono text-[10px] uppercase ring-1 ring-current/25">
                      {a.severity}
                    </span>
                    <span>{a.title}</span>
                  </div>
                  <p className="mt-1 opacity-85">{a.detail}</p>
                </div>
                <Link
                  to={a.target_route}
                  className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-current/25 bg-white/80 px-3 py-1.5 font-semibold hover:bg-white dark:bg-slate-900/60"
                >
                  前往处理 <ArrowRight className="h-3.5 w-3.5" />
                </Link>
              </div>
            ))}
          </div>
        ) : (
          <div className="flex items-center gap-2 rounded-xl border border-emerald-200 bg-emerald-50/60 px-4 py-3 text-xs text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/10 dark:text-emerald-200">
            <CheckCircle2 className="h-4 w-4 shrink-0" />
            当前集群无异常告警：所有节点、用户配额、NAS 对账与防篡改审计链均正常。
          </div>
        )}
      </section>

      {/* Machine Health Matrix */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <Server className="h-4 w-4 text-blue-600" />
            机器状态矩阵 ({data.machines.length})
          </h2>
          <div className="flex items-center gap-3 text-xs text-slate-500">
            <span>在线 {data.online_nodes} · 维护 {data.maintenance_nodes} · 离线 {data.offline_nodes} · 停用 {data.disabled_nodes}</span>
            <Link to="/cluster" className="font-semibold text-blue-600 hover:underline dark:text-blue-400">
              节点运维与部署向导 →
            </Link>
          </div>
        </div>

        {data.machines.length > 0 ? (
          <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
            {data.machines.map((m) => {
              const st = statusDot[m.status] ?? statusDot.offline;
              const slotPct = m.max_processes > 0 ? (m.active_processes / m.max_processes) * 100 : null;
              return (
                <div
                  key={m.name}
                  className="space-y-3 rounded-xl border border-slate-200 bg-slate-50/70 p-4 dark:border-slate-800 dark:bg-slate-950"
                >
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex min-w-0 items-center gap-2">
                      <span className={`h-2.5 w-2.5 shrink-0 rounded-full ${st.dot}`} />
                      <span className="truncate font-mono text-sm font-bold">{m.name}</span>
                    </div>
                    <span className={`shrink-0 rounded-full px-2 py-0.5 text-[11px] font-semibold ${st.badge}`}>
                      {st.label}
                    </span>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-1 text-[11px] text-slate-500">
                    <span>{m.os ? `${m.os}/${m.arch}` : '未上报系统'} · {m.cpu_cores} 核 · {(m.total_memory_mb / 1024).toFixed(1)} GiB</span>
                    <span>{m.last_heartbeat ? `心跳 ${fmtTime(m.last_heartbeat)}` : '暂无心跳'}</span>
                  </div>

                  <div className="space-y-1.5 text-xs">
                    <div className="grid grid-cols-[3.5rem_1fr] items-center gap-2">
                      <span className="text-slate-500">CPU</span>
                      <Bar pct={m.cpu_usage_pct} />
                    </div>
                    <div className="grid grid-cols-[3.5rem_1fr] items-center gap-2">
                      <span className="text-slate-500">内存</span>
                      <Bar pct={m.memory_used_pct} />
                    </div>
                    {m.gpu_count > 0 && (
                      <div className="grid grid-cols-[3.5rem_1fr] items-center gap-2">
                        <span className="text-slate-500">GPU×{m.gpu_count}</span>
                        <Bar pct={m.gpu_usage_pct} />
                      </div>
                    )}
                    <div className="grid grid-cols-[3.5rem_1fr] items-center gap-2">
                      <span className="text-slate-500">槽位 {m.active_processes}/{m.max_processes}</span>
                      <Bar pct={slotPct} warn={80} crit={100} />
                    </div>
                  </div>

                  {(m.runtimes.length > 0 || Object.keys(m.labels).length > 0) && (
                    <div className="flex flex-wrap gap-1 pt-1">
                      {m.runtimes.map((rt) => (
                        <span key={rt} className="rounded bg-slate-200/80 px-1.5 py-0.5 font-mono text-[10px] dark:bg-slate-800">
                          {rt}
                        </span>
                      ))}
                      {Object.entries(m.labels).map(([k, v]) => (
                        <span key={k} className="rounded bg-blue-100/70 px-1.5 py-0.5 font-mono text-[10px] text-blue-700 dark:bg-blue-500/20 dark:text-blue-300">
                          {k}={v}
                        </span>
                      ))}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        ) : (
          <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
            尚未检测到任何已注册或在线计算节点，请前往「节点运维」使用集群部署向导接入机器。
          </div>
        )}
      </section>

      {/* User Resource Utilization */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <Users className="h-4 w-4 text-violet-600" />
            用户资源占用总览 ({data.user_resources.length})
          </h2>
          <Link to="/accounts" className="text-xs font-semibold text-blue-600 hover:underline dark:text-blue-400">
            管理用户与用户组 →
          </Link>
        </div>

        <div className="overflow-x-auto">
          <table className="w-full text-left text-xs tabular-nums">
            <thead className="border-b border-slate-200 text-slate-500 dark:border-slate-800 dark:text-slate-400">
              <tr>
                {['用户 / 组', '优先级与预留', '活跃 / 排队', '本月 Token / 费用', 'NAS 空间占用', '状态'].map((h) => (
                  <th key={h} className="py-2 pr-4 font-semibold">{h}</th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {data.user_resources.map((u) => {
                const storagePct = u.storage_limit_bytes
                  ? Math.min(100, (u.storage_used_bytes / Math.max(1, u.storage_limit_bytes)) * 100)
                  : null;
                return (
                  <tr key={u.user_id} className="hover:bg-slate-50/70 dark:hover:bg-slate-800/40">
                    <td className="py-3 pr-4 font-mono font-semibold">
                      {u.user_id}
                      {u.group_id && (
                        <span className="ml-1.5 rounded bg-blue-50 px-1.5 py-0.5 text-[10px] font-normal text-blue-700 dark:bg-blue-500/20 dark:text-blue-300">
                          {u.group_id}
                        </span>
                      )}
                    </td>
                    <td className="py-3 pr-4">
                      P{u.priority} {u.reserved_slots > 0 ? `· 预留 ${u.reserved_slots} 槽` : ''}
                    </td>
                    <td className="py-3 pr-4">{u.active_processes} / {u.queued_processes}</td>
                    <td className="py-3 pr-4">
                      {u.total_tokens.toLocaleString()} tok · ${u.estimated_cost_usd.toFixed(4)}
                    </td>
                    <td className="w-48 py-3 pr-4">
                      <div className="mb-1 text-[11px]">
                        {fmtBytes(u.storage_used_bytes)} / {u.storage_limit_bytes != null ? fmtBytes(u.storage_limit_bytes) : '∞'}
                      </div>
                      {storagePct != null && <Bar pct={storagePct} warn={75} crit={95} />}
                    </td>
                    <td className="py-3 pr-4">
                      {u.blocked_by ? (
                        <span className="rounded-full bg-red-100 px-2 py-0.5 text-[10px] font-bold text-red-700 dark:bg-red-500/20 dark:text-red-300">
                          受限: {u.blocked_by}
                        </span>
                      ) : u.enabled ? (
                        <span className="rounded-full bg-emerald-100 px-2 py-0.5 text-[10px] font-bold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
                          正常
                        </span>
                      ) : (
                        <span className="rounded-full bg-slate-200 px-2 py-0.5 text-[10px] text-slate-600 dark:bg-slate-700 dark:text-slate-300">
                          停用
                        </span>
                      )}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </section>

      {/* Bottom Control-Plane Health Strip: Storage Reconcile, Backups & Audit */}
      <div className="grid gap-4 md:grid-cols-3">
        <div className="rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between text-xs text-slate-500">
            <span className="flex items-center gap-1.5 font-semibold"><HardDrive className="h-3.5 w-3.5 text-blue-500" />NAS 自动对账</span>
            <Link to="/storage" className="text-blue-600 hover:underline dark:text-blue-400">去对账 →</Link>
          </div>
          {data.last_reconcile ? (
            <div className="mt-2 space-y-1 text-xs">
              <div className={`font-bold ${data.last_reconcile.healthy ? 'text-emerald-700 dark:text-emerald-300' : 'text-amber-700 dark:text-amber-300'}`}>
                {data.last_reconcile.healthy
                  ? `一致（${data.last_reconcile.scanned_objects} 对象）`
                  : `孤立 ${data.last_reconcile.orphaned_count} · 缺失 ${data.last_reconcile.missing_count}`}
              </div>
              <div className="font-mono text-[11px] text-slate-400">
                上次扫描：{fmtDateTime(data.last_reconcile.scanned_at)}
              </div>
            </div>
          ) : (
            <div className="mt-2 text-xs text-slate-400">尚未执行对账（后台每 15 分钟自动扫描，或前往存储页手动扫描）。</div>
          )}
        </div>

        <div className="rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between text-xs text-slate-500">
            <span className="flex items-center gap-1.5 font-semibold"><Database className="h-3.5 w-3.5 text-emerald-500" />控制面备份</span>
            <Link to="/storage" className="text-blue-600 hover:underline dark:text-blue-400">备份与校验 →</Link>
          </div>
          {data.latest_backup ? (
            <div className="mt-2 space-y-1 text-xs">
              <div className="truncate font-mono font-bold" title={data.latest_backup.filename}>
                {data.latest_backup.filename}
              </div>
              <div className="font-mono text-[11px] text-slate-400">
                {fmtBytes(data.latest_backup.size_bytes)} · {fmtDateTime(data.latest_backup.created_at)}
              </div>
            </div>
          ) : (
            <div className="mt-2 text-xs text-slate-400">
              SQLite 当前 {fmtBytes(data.db_size_bytes)}，建议前往「存储与体检」创建首个控制面快照备份。
            </div>
          )}
        </div>

        <div className="rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between text-xs text-slate-500">
            <span className="flex items-center gap-1.5 font-semibold"><ShieldCheck className="h-3.5 w-3.5 text-violet-500" />审计链与控制面</span>
            <Link to="/audit" className="text-blue-600 hover:underline dark:text-blue-400">审计中心 →</Link>
          </div>
          <div className="mt-2 space-y-1 text-xs">
            <div className={`font-bold ${data.audit_verified ? 'text-emerald-700 dark:text-emerald-300' : 'text-red-600'}`}>
              {data.audit_verified ? 'SHA-256 哈希链完整' : '哈希链校验失败'}
              {data.audit_pending ? '（存在待刷盘队列）' : ''}
            </div>
            <div className="truncate font-mono text-[11px] text-slate-400" title={data.storage_backend}>
              <Cpu className="mr-1 inline h-3 w-3" />{data.storage_backend}
            </div>
          </div>
        </div>
      </div>

      {/* Subtle Activity Footer */}
      <div className="flex items-center justify-end gap-2 text-[11px] text-slate-400">
        <Activity className="h-3.5 w-3.5" />
        <span>每 5 秒自动同步集群监控快照</span>
      </div>
    </div>
  );
};
