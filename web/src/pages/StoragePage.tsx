import React, { useEffect, useState } from 'react';
import { CheckCircle2, Database, HardDrive, HeartPulse, Sparkles, Trash2, XCircle } from 'lucide-react';
import { apiJson, fmtBytes } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type { DoctorReport } from '../types';

export const StoragePage: React.FC = () => {
  const { overview, runtimeConfig, canWrite, refreshAll, refreshConfigAndBalances } = useAimp();

  const [backend, setBackend] = useState<'local' | 'oss' | 'hybrid'>('local');
  const [bucket, setBucket] = useState('');
  const [prefix, setPrefix] = useState('aimp/deliverables');
  const [localDir, setLocalDir] = useState('deliverables');
  const [statusMsg, setStatusMsg] = useState('');
  const [busy, setBusy] = useState(false);

  const [doctor, setDoctor] = useState<DoctorReport | null>(null);
  const [doctorBusy, setDoctorBusy] = useState(false);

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
    </div>
  );
};
