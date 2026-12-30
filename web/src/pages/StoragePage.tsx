import { OperationsPanel } from '../components/OperationsPanel';
import React, { useCallback, useEffect, useState } from 'react';
import { Archive, CheckCircle2, Database, Download, FolderLock, HardDrive, HeartPulse, RefreshCw, Scale, ShieldCheck, Sparkles, Trash2, XCircle } from 'lucide-react';
import { apiJson, fmtBytes, fmtDateTime } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type {
  ControlPlaneBackupInfo,
  ControlPlaneBackupVerifyReport,
  DoctorReport,
  StorageReconcileReport,
  UserStoragePurgeReport,
  UserStorageUsage,
} from '../types';

export const StoragePage: React.FC = () => {
  const { auth, overview, runtimeConfig, canWrite, refreshAll, refreshConfigAndBalances } = useAimp();
  const isAdmin = auth?.role === 'admin' && auth.protected;

  const [backend, setBackend] = useState<'local' | 'oss' | 'hybrid'>('local');
  const [bucket, setBucket] = useState('');
  const [prefix, setPrefix] = useState('aimp/deliverables');
  const [localDir, setLocalDir] = useState('deliverables');
  const [statusMsg, setStatusMsg] = useState('');
  const [busy, setBusy] = useState(false);

  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [doctorBusy, setDoctorBusy] = useState(false);

  const [userStorage, setUserStorage] = useState<UserStorageUsage[]>([]);
  const [storageBusy, setStorageBusy] = useState(false);
  const [cleanup, setCleanup] = useState<{ warning: boolean; text: string }>();
  const [usageError, setUsageError] = useState(false);
  const [purgingUser, setPurgingUser] = useState<string | null>(null);

  // NAS Auto-Reconcile state
  const [reconcile, setReconcile] = useState<StorageReconcileReport | null>(null);
  const [reconcileBusy, setReconcileBusy] = useState(false);
  const [reconcileMsg, setReconcileMsg] = useState('');

  // Control-Plane Backups state (Admin only)
  const [backups, setBackups] = useState<ControlPlaneBackupInfo[]>([]);
  const [backupBusy, setBackupBusy] = useState(false);
  const [backupLabel, setBackupLabel] = useState('');
  const [backupListError, setBackupListError] = useState('');
  const [encrypt, setEncrypt] = useState(false);
  const [backupToOss, setBackupToOss] = useState(false);
  const [backupMsg, setBackupMsg] = useState('');
  const [verifyReport, setVerifyReport] = useState<ControlPlaneBackupVerifyReport | null>(null);

  const loadReconcile = useCallback(async (refresh = false) => {
    setReconcileBusy(true);
    setReconcileMsg('');
    try {
      const rep = await apiJson<StorageReconcileReport>(`/api/v1/storage/reconcile?refresh=${refresh ? 'true' : 'false'}`);
      setReconcile(rep);
    } catch (err) {
      setReconcile(null);
      setReconcileMsg(`对账失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setReconcileBusy(false);
    }
  }, []);

  const prunableCount = reconcile?.orphaned_objects.filter((o) => o.prunable).length ?? 0;
  const pruneOrphans = async () => {
    if (!isAdmin || !reconcile || !prunableCount) return;
    if (!window.confirm(`确定永久删除本次预览中标为可清理的 ${prunableCount} 个对象？系统会重新核对引用并跳过变动项。此操作无法撤销。`)) return;
    setReconcileBusy(true);
    setReconcileMsg('');
    try {
      const rep = await apiJson<StorageReconcileReport>('/api/v1/storage/reconcile', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ prune_orphans: true, scan_id: reconcile.scan_id }),
      });
      setReconcile(rep);
      setReconcileMsg(`已清理 ${rep.pruned_objects} 个孤立对象，释放 ${fmtBytes(rep.reclaimed_bytes)}。删除失败 ${rep.failed_deletions} 个，剩余 ${rep.orphaned_objects.length} 个未引用对象。`);
      await refreshAll();
    } catch (err) {
      setReconcile(null);
      setReconcileMsg(`清理失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setReconcileBusy(false);
    }
  };

  const loadBackups = useCallback(async () => {
    if (!isAdmin) return;
    try {
      const list = await apiJson<ControlPlaneBackupInfo[]>('/api/v1/admin/backups');
      setBackups(Array.isArray(list) ? list : []);
      setBackupListError('');
    } catch (err) {
      setBackupListError(err instanceof Error ? err.message : '无法读取备份列表');
    }
  }, [isAdmin]);

  useEffect(() => {
    void loadBackups();
  }, [loadBackups]);

  const createBackup = async () => {
    setBackupBusy(true);
    setBackupMsg('');
    setVerifyReport(null);
    try {
      const info = await apiJson<ControlPlaneBackupInfo>('/api/v1/admin/backups', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          encrypt,
          upload_to_oss: backupToOss,
          label: backupLabel.trim() || undefined,
        }),
      });
      setBackupLabel('');
      setBackupMsg(
        `备份已生成：${info.filename}（${fmtBytes(info.size_bytes)}）${info.oss_uri ? `，已同步至 ${info.oss_uri}` : backupToOss ? '，镜像未完成，请检查存储配置' : ''}`
      );
      await loadBackups();
    } catch (err) {
      setBackupMsg(`备份失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBackupBusy(false);
    }
  };

  const verifyBackup = async (filename: string) => {
    setBackupBusy(true);
    setVerifyReport(null);
    try {
      const rep = await apiJson<ControlPlaneBackupVerifyReport>(
        `/api/v1/admin/backups/${encodeURIComponent(filename)}/verify`,
        { method: 'POST' }
      );
      setVerifyReport(rep);
    } catch (err) {
      setBackupMsg(`校验失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBackupBusy(false);
    }
  };

  const loadUserStorage = useCallback(async () => {
    setStorageBusy(true);
    try {
      const rows = await apiJson<UserStorageUsage[]>('/api/v1/storage/users');
      setUserStorage(Array.isArray(rows) ? rows : []);
      setUsageError(false);
    } catch {
      setUsageError(true);
    } finally {
      setStorageBusy(false);
    }
  }, []);

  useEffect(() => {
    void loadUserStorage();
  }, [loadUserStorage]);

  const purgeUser = async (userId: string, scope: 'all' | 'deliverables' | 'workspaces') => {
    const scopeLabel = scope === 'all' ? '全部终态交付物与工作区快照' : scope === 'deliverables' ? '终态交付物' : '工作区快照';
    if (!window.confirm(`确定清理用户 ${userId} 的${scopeLabel}？此操作会删除 NAS/OSS 中的对象，无法撤销。`)) return;
    setPurgingUser(`${userId}:${scope}`);
    setCleanup(undefined);
    try {
      const rep = await apiJson<UserStoragePurgeReport>(
        `/api/v1/storage/users/${encodeURIComponent(userId)}/purge`,
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ scope }),
        }
      );
      const warning = rep.failed_objects > 0;
      const detail = warning ? `另有 ${rep.failed_objects} 个对象未删除，已保留引用。请检查存储连接后重试。` : '';
      setCleanup({ warning, text: `${rep.user_id} · 已删除 ${rep.deleted_objects} 个对象，释放 ${fmtBytes(rep.reclaimed_bytes)}，剩余 ${fmtBytes(rep.remaining_bytes)}。${detail}` });
      await Promise.allSettled([loadUserStorage(), refreshAll()]);
    } catch (err) {
      setCleanup({ warning: true, text: `清理未完成。${err instanceof Error ? err.message : String(err)}` });
    } finally {
      setPurgingUser(null);
    }
  };

  useEffect(() => {
    const st = runtimeConfig?.storage;
    if (!st) return;
    setBackend(st.backend);
    setBucket(st.bucket || '');
    setPrefix(st.prefix || 'aimp/deliverables');
    setLocalDir(st.local_dir || 'deliverables');
  }, [runtimeConfig]);

  const applyStorage = async (e: React.FormEvent) => {
    e.preventDefault();
    setBusy(true);
    setStatusMsg('');
    try {
      const res = await apiJson<{ probe: { ok: boolean; latency_ms: number; detail: string } }>(
        '/api/v1/config/storage',
        {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({
            backend,
            bucket: bucket.trim() || undefined,
            prefix: prefix.trim() || undefined,
            local_dir: localDir.trim() || undefined,
          }),
        }
      );
      setStatusMsg(
        res.probe.ok
          ? `存储热切换成功（${res.probe.latency_ms}ms）：${res.probe.detail}`
          : `已切换但探针告警：${res.probe.detail}`
      );
      await Promise.all([refreshAll(), refreshConfigAndBalances(false)]);
    } catch (err) {
      setStatusMsg(`切换失败：${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setBusy(false);
    }
  };

  const testStorage = async () => {
    const res = await apiJson<{ ok: boolean; latency_ms: number; backend: string; detail: string }>(
      '/api/v1/storage/test',
      { method: 'POST' }
    );
    setStatusMsg(
      res.ok ? `存储连通测试通过（${res.latency_ms}ms）：${res.backend}` : `存储探针失败：${res.detail}`
    );
  };

  const migrateDb = async () => {
    const res = await apiJson<{ migrated_processes: number; db_bytes_before: number; db_bytes_after: number }>(
      '/api/v1/storage/migrate-db',
      { method: 'POST' }
    );
    setStatusMsg(
      `数据库瘦身完成：迁出 ${res.migrated_processes} 项产物，DB ${fmtBytes(res.db_bytes_before)} → ${fmtBytes(res.db_bytes_after)}`
    );
    await refreshAll();
  };

  const runGc = async () => {
    const res = await apiJson<{ reclaimed_supervisors: number; archived_graphs: number }>('/api/v1/gc/run', {
      method: 'POST',
    });
    setStatusMsg(`内存 GC 完成：回收 ${res.reclaimed_supervisors} 个终态监管者，归档 ${res.archived_graphs} 张图`);
    await refreshAll();
  };

  const runDoctor = async () => {
    setDoctorBusy(true);
    try {
      const rep = await apiJson<DoctorReport>('/api/v1/doctor');
      setDoctor(rep);
    } finally {
      setDoctorBusy(false);
    }
  };

  return (
    <div className="space-y-5">
      <div className="grid gap-5 lg:grid-cols-2">
        <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between">
            <div>
              <h2 className="flex items-center gap-2 text-sm font-bold">
                <Database className="h-4 w-4 text-blue-600" />
                数据面对象存储热切换
              </h2>
              <p className="mt-0.5 font-mono text-[11px] text-slate-500">
                当前活跃：{runtimeConfig?.storage.active_label || overview?.storage_backend || '-'}
              </p>
            </div>
            <span className="rounded-full bg-slate-100 px-2.5 py-0.5 font-mono text-[11px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
              SQLite {fmtBytes(overview?.db_size_bytes)}
            </span>
          </div>

          <form onSubmit={applyStorage} className="space-y-3">
            <div className="grid grid-cols-2 gap-3">
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-500">存储模式</label>
                <select
                  value={backend}
                  onChange={(e) => setBackend(e.target.value as 'local' | 'oss' | 'hybrid')}
                  disabled={!canWrite}
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
                >
                  <option value="local">local（本地 / NAS SMB）</option>
                  <option value="oss">oss（NAS Silo / MinIO / 阿里云）</option>
                  <option value="hybrid">hybrid（双写容灾）</option>
                </select>
              </div>
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-500">Bucket 名称</label>
                <input
                  value={bucket}
                  onChange={(e) => setBucket(e.target.value)}
                  disabled={!canWrite}
                  placeholder="testaimp"
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-500">对象前缀 Prefix</label>
                <input
                  value={prefix}
                  onChange={(e) => setPrefix(e.target.value)}
                  disabled={!canWrite}
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-500">本地 / SMB 目录</label>
                <input
                  value={localDir}
                  onChange={(e) => setLocalDir(e.target.value)}
                  disabled={!canWrite}
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                />
              </div>
            </div>

            <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
              <span className="font-mono text-[11px] text-slate-500">
                凭证：{runtimeConfig?.storage.credentials_configured ? `已就绪 (${runtimeConfig.storage.access_key_masked})` : '未配置 OSS AK/SK'}
              </span>
              {canWrite && (
                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-xl bg-blue-600 px-4 py-1.5 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-60"
                >
                  {busy ? '切换验证中...' : '热切换并探针验证'}
                </button>
              )}
            </div>
          </form>

          {canWrite && (
            <div className="flex flex-wrap gap-2 border-t border-slate-200 pt-3 dark:border-slate-800">
              <button
                type="button"
                onClick={testStorage}
                className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
              >
                <HardDrive className="h-3.5 w-3.5" />
                测试存储连通
              </button>
              <button
                type="button"
                onClick={migrateDb}
                className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
              >
                <Sparkles className="h-3.5 w-3.5" />
                数据库瘦身 (VACUUM)
              </button>
              <button
                type="button"
                onClick={runGc}
                className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
              >
                <Trash2 className="h-3.5 w-3.5" />
                内存 GC
              </button>
            </div>
          )}

          {statusMsg && (
            <div className="rounded-xl border border-blue-200 bg-blue-50 px-3 py-2 text-xs text-blue-800 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-200">
              {statusMsg}
            </div>
          )}
        </section>

        {/* Online Doctor */}
        <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center justify-between gap-2">
            <div>
              <h2 className="flex items-center gap-2 text-sm font-bold">
                <HeartPulse className="h-4 w-4 text-emerald-500" />
                在线 Doctor 全项体检
              </h2>
              <p className="mt-0.5 text-xs text-slate-500">
                一键核验上游余额、NAS Silo OSS 读写探针、SQLite 与 SHA-256 审计链。
              </p>
            </div>
            <button
              type="button"
              onClick={runDoctor}
              disabled={doctorBusy}
              className="rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-60"
            >
              {doctorBusy ? '体检中...' : '运行体检'}
            </button>
          </div>

          {doctor ? (
            <div className="space-y-2">
              {doctor.checks.map((c, idx) => (
                <div
                  key={idx}
                  className="flex items-start justify-between gap-3 rounded-xl border border-slate-200 bg-slate-50 px-3.5 py-2.5 text-xs dark:border-slate-800 dark:bg-slate-950"
                >
                  <div>
                    <div className="font-semibold">
                      [{c.category}] {c.name}
                    </div>
                    <div className="mt-0.5 font-mono text-[11px] text-slate-500">{c.detail}</div>
                  </div>
                  <span
                    className={`inline-flex shrink-0 items-center gap-1 font-mono text-[11px] font-bold uppercase ${
                      c.status === 'pass'
                        ? 'text-emerald-600'
                        : c.status === 'warn'
                          ? 'text-amber-600'
                          : 'text-red-600'
                    }`}
                  >
                    {c.status === 'pass' ? <CheckCircle2 className="h-3.5 w-3.5" /> : <XCircle className="h-3.5 w-3.5" />}
                    {c.status}
                  </span>
                </div>
              ))}
            </div>
          ) : (
            <div className="rounded-xl border border-dashed border-slate-300 p-10 text-center text-xs text-slate-500 dark:border-slate-700">
              点击右上角「运行体检」实时诊断集群各子系统健康状态。
            </div>
          )}
        </section>
      </div>

      {/* Per-User Isolated NAS / OSS Storage Quotas */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-2 text-sm font-bold">
              <FolderLock className="h-4 w-4 text-blue-600" />
              用户独立存储空间与 NAS 容量配额
            </h2>
            <p className="mt-0.5 text-xs text-slate-500">
              各账号使用独立的 <code>users/&lt;账号ID&gt;/</code> 目录。用量按已登记对象统计，清理成功后释放配额。
            </p>
          </div>
          <button
            type="button"
            onClick={() => void loadUserStorage()}
            disabled={storageBusy}
            className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
          >
            <RefreshCw className={`h-3.5 w-3.5 ${storageBusy ? 'animate-spin' : ''}`} />
            刷新空间统计
          </button>
        </div>

        {usageError && <p role="alert" className="ui-warning">空间统计刷新失败，请重新加载后再清理。</p>}
        {cleanup && (
          <p role="status" className={cleanup.warning ? 'ui-warning' : 'rounded-xl bg-emerald-50 p-4 text-sm text-emerald-800 dark:bg-emerald-500/10 dark:text-emerald-300'}>
            {cleanup.text}
          </p>
        )}
        <div className="overflow-x-auto">
          <table className="w-full text-left text-xs tabular-nums">
            <thead className="border-b border-slate-200 text-slate-500 dark:border-slate-800 dark:text-slate-400">
              <tr>
                {['用户', '独立命名空间', '交付物占用', '工作区快照', '已用 / 上限', '容量水位', '空间操作'].map((h) => (
                  <th key={h} className="py-2.5 pr-4 font-semibold">{h}</th>
                ))}
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
              {userStorage.map((u) => {
                const pct = u.usage_pct != null ? Math.min(100, Math.round(u.usage_pct)) : null;
                return (
                  <tr key={u.user_id} className="hover:bg-slate-50/70 dark:hover:bg-slate-800/40">
                    <td className="py-3 pr-4 font-mono font-semibold">
                      {u.user_id}
                      {u.blocked && (
                        <span className="ml-1.5 rounded bg-red-100 px-1.5 py-0.5 text-[10px] font-bold text-red-700 dark:bg-red-500/20 dark:text-red-300">
                          已达上限
                        </span>
                      )}
                    </td>
                    <td className="py-3 pr-4 font-mono text-[11px] text-slate-500">{u.storage_namespace}</td>
                    <td className="py-3 pr-4">
                      {fmtBytes(u.deliverable_bytes)}
                      <span className="ml-1 text-[10px] text-slate-400">({u.artifact_objects} 对象)</span>
                    </td>
                    <td className="py-3 pr-4">
                      {fmtBytes(u.workspace_snapshot_bytes)}
                      <span className="ml-1 text-[10px] text-slate-400">({u.workspace_snapshots} 快照)</span>
                    </td>
                    <td className="py-3 pr-4 font-semibold">
                      {fmtBytes(u.total_bytes)} / {u.limit_bytes != null ? fmtBytes(u.limit_bytes) : '∞'}
                    </td>
                    <td className="py-3 pr-4">
                      {pct != null ? (
                        <div className="flex items-center gap-2">
                          <div className="h-2 w-24 overflow-hidden rounded-full bg-slate-200 dark:bg-slate-700">
                            <div
                              className={`h-full rounded-full ${pct >= 95 ? 'bg-red-500' : pct >= 75 ? 'bg-amber-500' : 'bg-emerald-500'}`}
                              style={{ width: `${pct}%` }}
                            />
                          </div>
                          <span className="font-mono text-[11px]">{pct}%</span>
                        </div>
                      ) : (
                        <span className="text-slate-400">未设上限</span>
                      )}
                    </td>
                    <td className="py-3 pr-4">
                      {canWrite && (u.artifact_objects > 0 || u.workspace_snapshots > 0) ? (
                        <div className="flex flex-wrap gap-1.5">
                          <button
                            type="button"
                            disabled={usageError || storageBusy || purgingUser !== null}
                            onClick={() => void purgeUser(u.user_id, 'deliverables')}
                            className="min-h-11 whitespace-nowrap rounded-lg border border-slate-200 px-3 text-sm font-medium disabled:opacity-50 hover:border-amber-400 hover:text-amber-700 dark:border-slate-700"
                          >
                            清交付物
                          </button>
                          <button
                            type="button"
                            disabled={usageError || storageBusy || purgingUser !== null}
                            onClick={() => void purgeUser(u.user_id, 'all')}
                            className="min-h-11 whitespace-nowrap rounded-lg border border-red-200 px-3 text-sm font-semibold disabled:opacity-50 text-red-700 hover:bg-red-50 dark:border-red-500/30 dark:text-red-300"
                          >
                            {purgingUser?.startsWith(`${u.user_id}:`) ? '清理中...' : '全部清理'}
                          </button>
                        </div>
                      ) : (
                        <span className="text-slate-400">—</span>
                      )}
                    </td>
                  </tr>
                );
              })}
              {!userStorage.length && (
                <tr>
                  <td colSpan={7} className="py-6 text-center text-slate-400">暂无用户存储记录。</td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      </section>

      {/* NAS Auto-Reconciliation */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-2 text-sm font-bold">
              <Scale className="h-4 w-4 text-violet-600" />
              NAS 自动对账与孤立文件清理
            </h2>
            <p className="mt-0.5 text-xs text-slate-500">
              比对 NAS/OSS 实际物理对象与 SQLite 元数据引用，自动识别历史遗留孤立对象、缺失引用与按用户容量偏差（后台每 15 分钟自动巡检）。
            </p>
          </div>
          <div className="flex flex-wrap gap-2">
            <button
              type="button"
              onClick={() => void loadReconcile(true)}
              disabled={reconcileBusy}
              className="inline-flex min-h-11 items-center gap-1.5 rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-60"
            >
              <RefreshCw className={`h-3.5 w-3.5 ${reconcileBusy ? 'animate-spin' : ''}`} />
              立即全量对账
            </button>
            {isAdmin && prunableCount > 0 && (
              <button
                type="button"
                onClick={() => void pruneOrphans()}
                disabled={reconcileBusy}
                className="inline-flex min-h-11 items-center gap-1.5 rounded-xl border border-red-200 bg-red-50 px-3.5 py-1.5 text-xs font-semibold text-red-700 hover:bg-red-100 disabled:opacity-60 dark:border-red-500/30 dark:bg-red-500/15 dark:text-red-200"
              >
                <Trash2 className="h-3.5 w-3.5" />
                清理已核对对象 ({prunableCount})
              </button>
            )}
          </div>
        </div>

        {reconcileMsg && (
          <div className="rounded-xl border border-blue-200 bg-blue-50 px-3 py-2 text-xs text-blue-800 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-200">
            {reconcileMsg}
          </div>
        )}

        {reconcile ? (
          <div className="space-y-4">
            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <div className="rounded-xl bg-slate-50 p-3 text-xs dark:bg-slate-950">
                <div className="text-slate-500">对账结论</div>
                <div className={`mt-1 text-sm font-bold ${reconcile.healthy ? 'text-emerald-600' : 'text-amber-600'}`}>
                  {reconcile.healthy ? '完全一致 (Healthy)' : '发现偏差 / 孤立对象'}
                </div>
                <div className="mt-0.5 font-mono text-[10px] text-slate-400">{fmtDateTime(reconcile.scanned_at)}</div>
              </div>
              <div className="rounded-xl bg-slate-50 p-3 text-xs dark:bg-slate-950">
                <div className="text-slate-500">物理扫描 / 数据库记录</div>
                <div className="mt-1 font-mono text-sm font-bold">
                  {reconcile.scanned_objects} / {reconcile.tracked_objects} 对象
                </div>
                <div className="mt-0.5 font-mono text-[10px] text-slate-400">
                  {fmtBytes(reconcile.scanned_bytes)} vs {fmtBytes(reconcile.tracked_bytes)}
                </div>
              </div>
              <div className="rounded-xl bg-slate-50 p-3 text-xs dark:bg-slate-950">
                <div className="text-slate-500">孤立遗留对象</div>
                <div className={`mt-1 font-mono text-sm font-bold ${reconcile.orphaned_objects.length ? 'text-amber-600' : 'text-emerald-600'}`}>
                  {reconcile.orphaned_objects.length} 个
                </div>
              </div>
              <div className="rounded-xl bg-slate-50 p-3 text-xs dark:bg-slate-950">
                <div className="text-slate-500">缺失 / 悬空引用</div>
                <div className={`mt-1 font-mono text-sm font-bold ${reconcile.missing_references.length ? 'text-red-600' : 'text-emerald-600'}`}>
                  {reconcile.missing_references.length} 条
                </div>
              </div>
            </div>

            {reconcile.user_drifts.length > 0 && (
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs tabular-nums">
                  <thead className="border-b border-slate-200 text-slate-500 dark:border-slate-800 dark:text-slate-400">
                    <tr>
                      {['用户', '数据库统计', 'NAS 物理占用', '偏差 (物理 - 统计)', '孤立对象', '缺失引用'].map((h) => (
                        <th key={h} className="py-2 pr-4 font-semibold">{h}</th>
                      ))}
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                    {reconcile.user_drifts.map((d) => (
                      <tr key={d.user_id}>
                        <td className="py-2 pr-4 font-mono font-semibold">{d.user_id}</td>
                        <td className="py-2 pr-4">{fmtBytes(d.tracked_bytes)}</td>
                        <td className="py-2 pr-4">{fmtBytes(d.physical_bytes)}</td>
                        <td className={`py-2 pr-4 font-mono font-semibold ${d.drift_bytes === 0 ? 'text-emerald-600' : 'text-amber-600'}`}>
                          {d.drift_bytes > 0 ? `+${fmtBytes(d.drift_bytes)}` : d.drift_bytes < 0 ? `-${fmtBytes(Math.abs(d.drift_bytes))}` : '0 B'}
                        </td>
                        <td className="py-2 pr-4">{d.orphaned_count} ({fmtBytes(d.orphaned_bytes)})</td>
                        <td className="py-2 pr-4">{d.missing_count}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}

            {reconcile.orphaned_objects.length > 0 && (
              <details className="rounded-xl border border-slate-200 bg-slate-50 p-3 text-xs dark:border-slate-800 dark:bg-slate-950">
                <summary className="cursor-pointer font-semibold">
                  查看孤立对象明细（共 {reconcile.orphaned_objects.length} 项，可清理 {prunableCount} 项）
                </summary>
                <div className="mt-2 max-h-48 space-y-1 overflow-y-auto font-mono text-[11px]">
                  {reconcile.orphaned_objects.map((o) => (
                    <div key={o.key} className="flex justify-between gap-2">
                      <span className="break-all">{o.key}</span>
                        <span className="shrink-0">{o.prunable ? '可清理' : '仅报告'}</span>
                      <span className="shrink-0 text-slate-500">[{o.owner_id} · {o.category}] {fmtBytes(o.size_bytes)}</span>
                    </div>
                  ))}
                </div>
              </details>
            )}
          </div>
        ) : (
          <div className="rounded-xl border border-dashed border-slate-300 p-6 text-center text-xs text-slate-500 dark:border-slate-700">
            点击右上角「立即全量对账」扫描 NAS/OSS 孤立对象、缺失引用与容量偏差。
          </div>
        )}
      </section>

      {/* Control-Plane Consistent Backup & Verification (Admin Only) */}
      {isAdmin && (
        <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h2 className="flex items-center gap-2 text-sm font-bold">
                <Archive className="h-4 w-4 text-emerald-600" />
                控制面一致性备份与故障恢复
              </h2>
              <p className="mt-0.5 text-xs text-slate-500">
                手动备份可选加密。未加密的 ZIP 可能包含任务内容和通知凭据。SHA-256 用于检查完整性，恢复前请核实备份来源并停止 Kernel。离线执行 <code>aimp backup restore --archive &lt;zip&gt; --config aimp.toml</code>。
              </p>
            </div>
          </div>

          <OperationsPanel onBackup={loadBackups} />
          {backupListError && <p className="ui-warning" role="alert">备份列表未更新 · {backupListError}</p>}
          <div className="flex flex-wrap items-center gap-3 rounded-xl bg-slate-50 p-4 text-sm dark:bg-slate-950">
            <label className="flex min-h-11 items-center gap-2 font-medium">
              <input type="checkbox" className="size-5 accent-blue-600" checked={encrypt} onChange={e => setEncrypt(e.target.checked)} />
              加密手动备份
            </label>
            <input
              value={backupLabel}
              onChange={(e) => setBackupLabel(e.target.value)}
              placeholder="备份备注（可选，例如 upgrade-v0.2）"
              className="min-h-11 min-w-48 flex-1 rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-900"
            />
            <label className="inline-flex min-h-11 items-center gap-1.5 font-medium">
              <input
                type="checkbox"
                checked={backupToOss}
                onChange={(e) => setBackupToOss(e.target.checked)}
                className="accent-blue-600"
              />
              另存到当前存储 (<code>_aimp_backups/</code>)
            </label>
            <button
              type="button"
              onClick={() => void createBackup()}
              disabled={backupBusy}
              className="inline-flex min-h-11 items-center gap-1.5 rounded-xl bg-emerald-600 px-4 py-1.5 font-semibold text-white hover:bg-emerald-700 disabled:opacity-60"
            >
              <Archive className="h-3.5 w-3.5" />
              {backupBusy ? '备份中...' : '立即创建备份快照'}
            </button>
          </div>

          {backupMsg && (
            <div className="rounded-xl border border-slate-200 bg-slate-50 px-3 py-2 text-sm text-slate-800 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-200">
              {backupMsg}
            </div>
          )}

          {verifyReport && (
            <div className={`rounded-xl border px-3.5 py-2.5 text-xs ${verifyReport.ok ? 'border-emerald-200 bg-emerald-50 text-emerald-800 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-200' : 'border-red-200 bg-red-50 text-red-800 dark:border-red-500/30 dark:bg-red-500/15 dark:text-red-200'}`}>
              <div className="font-bold">
                校验 {verifyReport.filename}：{verifyReport.ok ? 'PASS（全部完整）' : 'FAIL'}
              </div>
              <div className="mt-1 font-mono text-[11px]">
                SQLite: {verifyReport.sqlite_integrity} · 审计链: {verifyReport.audit_verified ? '完整' : '异常'} ({verifyReport.audit_records} 条) · 清单文件: {verifyReport.verified_entries} 项
              </div>
              {verifyReport.errors.length > 0 && (
                <div className="mt-1 text-red-700 dark:text-red-300">{verifyReport.errors.join('；')}</div>
              )}
            </div>
          )}

          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs tabular-nums">
              <thead className="border-b border-slate-200 text-slate-500 dark:border-slate-800 dark:text-slate-400">
                <tr>
                  {['备份文件', '时间 / 备注', '大小', '包含记录', 'SHA-256', '操作'].map((h) => (
                    <th key={h} className="py-2 pr-4 font-semibold">{h}</th>
                  ))}
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                {backups.map((b) => (
                  <tr key={b.filename}>
                    <td className="py-2.5 pr-4 font-mono font-semibold">{b.filename}</td>
                    <td className="py-2.5 pr-4">
                      <div>{fmtDateTime(b.created_at)}</div>
                      <div>{b.automatic ? '自动' : '手动'} · {b.encrypted ? '已加密' : '未加密'}</div>
                      {b.label && <span className="text-[10px] text-blue-600 dark:text-blue-400">{b.label}</span>}
                    </td>
                    <td className="py-2.5 pr-4">{fmtBytes(b.size_bytes)}</td>
                    <td className="py-2.5 pr-4">{b.readable ? <>{b.graphs_total} 图 · {b.processes_total} 进程 · {b.audit_records} 审计</> : '无法解密，请检查密钥或文件'}</td>
                    <td className="py-2.5 pr-4 font-mono text-[11px] text-slate-500">{b.sha256.slice(0, 12)}…</td>
                    <td className="py-2.5 pr-4">
                      <div className="flex flex-wrap gap-1.5">
                        <button
                          type="button"
                          disabled={backupBusy}
                          onClick={() => void verifyBackup(b.filename)}
                          className="inline-flex min-h-11 items-center gap-1 rounded-lg border border-slate-200 px-3 py-2 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
                        >
                          <ShieldCheck className="h-3 w-3" />在线校验
                        </button>
                        <a
                          href={`/api/v1/admin/backups/${encodeURIComponent(b.filename)}/download`}
                          className="inline-flex min-h-11 items-center gap-1 rounded-lg bg-blue-600 px-3 py-2 text-xs font-semibold text-white hover:bg-blue-700"
                        >
                          <Download className="h-3 w-3" />下载
                        </a>
                      </div>
                    </td>
                  </tr>
                ))}
                {!backupListError && !backups.length && (
                  <tr>
                    <td colSpan={6} className="py-6 text-center text-slate-400">暂无本地备份快照，点击上方按钮即可创建。</td>
                  </tr>
                )}
              </tbody>
            </table>
          </div>
        </section>
      )}
    </div>
  );
};
