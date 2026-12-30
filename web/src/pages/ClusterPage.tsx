import React, { useState } from 'react';
import { Link } from 'react-router-dom';
import { Copy, Gauge, Lock, Play, Terminal } from 'lucide-react';
import { apiJson, fmtBytes, fmtTime } from '../api/client';
import { DeployWizard } from '../components/DeployWizard';
import { NodeOperations } from '../components/NodeOperations';
import { useAimp } from '../context/AimpContext';
import type { RuntimeBenchReport } from '../types';

const quotaLabels: Record<string, string> = {
  max_concurrent: '并发已满',
  monthly_tokens: '本月 Token 已用完',
  monthly_cost_usd: '本月费用已达上限',
  max_output_bytes: '交付物容量已满',
  max_storage_bytes: 'NAS 存储空间已满',
  account_disabled: '账号已停用',
};

function usedOf(value: number, limit: number | null, format = (n: number) => n.toLocaleString('zh-CN')) {
  return `${format(value)} / ${limit == null ? '∞' : format(limit)}`;
}

const usd = (value: number) => value > 0 && value < 0.0001 ? '<$0.0001' : `$${value.toFixed(4)}`;

export const ClusterPage: React.FC = () => {
  const { leases, canWrite, auth, overview } = useAimp();
  const quotas = overview?.account_quotas ?? [];
  const supervisor = auth?.role === 'supervisor';
  const [joinCmd, setJoinCmd] = useState<{
    command: string;
    wsl_command: string;
    docker_command: string;
  } | null>(null);
  const [joinError, setJoinError] = useState('');
  const [showJoin, setShowJoin] = useState(false);
  const [copied, setCopied] = useState('');

  const [runtime, setRuntime] = useState('wsl');
  const [concurrency, setConcurrency] = useState(4);
  const [iterations, setIterations] = useState(6);
  const [memoryMb, setMemoryMb] = useState(256);
  const [target, setTarget] = useState('');
  const [benching, setBenching] = useState(false);
  const [benchReport, setBenchReport] = useState<RuntimeBenchReport | null>(null);

  const toggleJoinCmd = async () => {
    setJoinError('');
    if (!showJoin && !joinCmd) {
      try {
        const info = await apiJson<{ command: string; wsl_command: string; docker_command: string }>(
          '/api/v1/nodes/join-command'
        );
        setJoinCmd(info);
      } catch (e) {
        setJoinError(e instanceof Error ? e.message : '无法获取接入命令');
        return;
      }
    }
    setShowJoin((v) => !v);
  };

  const runBench = async (e: React.FormEvent) => {
    e.preventDefault();
    setBenching(true);
    try {
      const rep = await apiJson<RuntimeBenchReport>('/api/v1/bench/runtime', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          runtime,
          concurrency,
          iterations,
          memory_mb: memoryMb,
          target: target.trim() || undefined,
        }),
      });
      setBenchReport(rep);
    } finally {
      setBenching(false);
    }
  };

  const copyText = async (label: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setJoinError('');
    } catch {
      setJoinError('无法自动复制，请手动选择命令。');
      return;
    }
    setCopied(label);
    setTimeout(() => setCopied(''), 1500);
  };

  return (
    <div className="space-y-6">
      <NodeOperations />
      {!supervisor && <DeployWizard />}
      {quotas.length > 0 && (
        <section className="min-w-0 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
            <h2 className="flex items-center gap-2 text-sm font-bold">
              <Gauge className="h-4 w-4 text-blue-600" />
              {supervisor ? '我的资源用量' : '账号资源用量'}
            </h2>
            <span className="ui-muted">{quotas[0].month_utc} UTC · 已用 / 上限</span>
            {auth?.protected && auth.role === 'admin' && <Link className="ui-btn" to="/accounts">管理用户与节点</Link>}
          </div>
          <div className="overflow-x-auto">
            <table className="quota-table w-full text-left text-sm tabular-nums">
              <thead className="text-slate-500 dark:text-slate-400">
                <tr>{['账号', '优先级 / 预留', '并发进程', '等待中', '本月 Token', '本月估算费用', 'NAS 独立空间', '调度限制'].map((title) => (
                  <th key={title} scope="col" className="py-2 pr-5 font-medium">{title}</th>
                ))}</tr>
              </thead>
              <tbody>
                {quotas.map((q) => (
                  <React.Fragment key={q.user_id}>
                    <tr className="border-t border-slate-100 dark:border-slate-800">
                      <th scope="row" className="py-4 pr-5 font-mono break-all">
                        <div>{q.user_id}</div>
                        {q.group_id && <span className="mt-0.5 inline-block rounded bg-blue-50 px-1.5 py-0.5 text-[11px] font-normal text-blue-700 dark:bg-blue-500/15 dark:text-blue-300">组: {q.group_id}</span>}
                      </th>
                      <td data-label="优先级 / 预留" className="pr-5">
                        <span className={`font-semibold ${(q.priority ?? 0) > 0 ? 'text-blue-700 dark:text-blue-300' : 'text-slate-600 dark:text-slate-300'}`}>
                          P{q.priority ?? 0}
                        </span>
                        {(q.reserved_slots ?? 0) > 0 && (
                          <span className="ml-1.5 rounded bg-emerald-50 px-1.5 py-0.5 text-xs text-emerald-700 dark:bg-emerald-500/15 dark:text-emerald-300">
                            预留 {q.reserved_slots} 槽
                          </span>
                        )}
                      </td>
                      <td data-label="并发进程" className="pr-5">{usedOf(q.active, q.limits.max_concurrent)}</td>
                      <td data-label="等待中" className="pr-5">{q.queued}</td>
                      <td data-label="本月 Token" className="pr-5">{usedOf(q.tokens, q.limits.monthly_tokens)}</td>
                      <td data-label="本月估算费用" className="pr-5">{usedOf(q.estimated_cost_usd, q.limits.monthly_cost_usd, usd)}</td>
                      <td data-label="NAS 独立空间" className="pr-5">{usedOf(q.storage_used_bytes ?? q.output_bytes, q.storage_limit_bytes ?? null, fmtBytes)}</td>
                      <td data-label="调度限制" className={q.blocked_by ? 'text-amber-700 dark:text-amber-300' : 'text-slate-500'}>
                        {q.blocked_by ? quotaLabels[q.blocked_by] ?? q.blocked_by : '无'}
                      </td>
                    </tr>
                    {q.limits.worker && (
                      <tr>
                        <td colSpan={8} className="pb-2">
                          <div className="flex flex-wrap items-center gap-x-5 gap-y-1 text-xs text-slate-600 dark:text-slate-300">
                            {q.limits.worker.docker_cpu_millis != null && (
                              <span>Docker CPU　{usedOf(q.docker_reserved?.cpu_millis ?? 0, q.limits.worker.docker_cpu_millis, n => (n / 1000).toLocaleString('zh-CN'))} 核</span>
                            )}
                            {q.limits.worker.docker_memory_mb != null && (
                              <span>内存预留　{usedOf(q.docker_reserved?.memory_mb ?? 0, q.limits.worker.docker_memory_mb)} MiB</span>
                            )}
                            {q.limits.worker.docker_gpus != null && (
                              <span>GPU 预留　{usedOf(q.docker_reserved?.gpus ?? 0, q.limits.worker.docker_gpus)} 张</span>
                            )}
                            {q.limits.worker.max_rpm != null && (
                              <span>近 60 秒模型许可　{usedOf(q.worker_calls_last_minute ?? 0, q.limits.worker.max_rpm)}</span>
                            )}
                            {q.limits.worker.max_task_output_bytes != null && (
                              <span>单任务交付上限　{fmtBytes(q.limits.worker.max_task_output_bytes)}</span>
                            )}
                          </div>
                        </td>
                      </tr>
                    )}
                    {q.access && (
                      <tr>
                        <td colSpan={8} className="pb-3">
                          <div className="flex max-w-4xl flex-wrap items-center gap-x-4 gap-y-1 whitespace-normal break-all text-sm text-slate-600 dark:text-slate-400">
                            <span className={q.access.external_workspaces ? 'text-amber-600' : 'font-medium'}>
                              {!q.can_execute ? '仅模型任务' : q.access.external_workspaces ? '允许外部工作区' : q.access.sync_workspaces ? '按项目跨节点同步' : '账号独立工作区'}
                            </span>
                            <span>节点　{q.access.nodes ? q.access.nodes.join('、') || '无' : '全部'}</span>
                            {([
                              ['运行环境', q.access.runtimes],
                              ['模型档位', q.access.tiers],
                              ['模型', q.access.models],
                              ['Docker 镜像', q.access.docker_images],
                              ['WSL 发行版', q.access.wsl_distros],
                            ] as const).map(([label, items]) => items && (
                              <span key={label}>{label}　{items.join('、') || '无'}</span>
                            ))}
                          </div>
                        </td>
                      </tr>
                    )}
                  </React.Fragment>
                ))}
              </tbody>
            </table>
          </div>
          <p className="mt-2 text-xs leading-5 text-slate-500 dark:text-slate-400">
            账号轮流获得空位。等待中包含依赖未完成的进程。月度用量按 UTC 月初重置，交付物跨月累计。Docker 按任务声明预留资源。模型许可在各 Worker 之间共享，用满后等待下一次可用时机。
          </p>
        </section>
      )}

      <div className="grid gap-6 xl:grid-cols-2">
        {!supervisor && <section className="ui-panel p-5">
          <button className="ui-btn" type="button" aria-expanded={showJoin} onClick={toggleJoinCmd}>
            <Terminal className="size-4" />{showJoin ? '收起接入示例' : '查看节点接入命令'}
          </button>
          <p className="ui-muted mt-3">在 Worker 环境中设置 AIMP_NODE_TOKEN。示例中的节点名称需替换为令牌绑定的名称。</p>
          {joinError && <p role="alert" className="ui-warning mt-3">{joinError}</p>}
          {showJoin && joinCmd && (
            <div className="mb-4 space-y-2.5 rounded-xl border border-blue-200 bg-slate-50 p-3 dark:border-blue-500/30 dark:bg-slate-950">
              {(
                [
                  ['宿主机节点', joinCmd.command],
                  ['WSL2 隔离节点', joinCmd.wsl_command],
                  ['Docker 节点', joinCmd.docker_command],
                ] as const
              ).map(([label, cmd]) => (
                <div key={label} className="space-y-1">
                  <div className="flex items-center justify-between text-[11px] font-semibold text-slate-600 dark:text-slate-300">
                    <span>{label}</span>
                    <button
                      type="button"
                      onClick={() => copyText(label, cmd)}
                      className="inline-flex min-h-11 items-center gap-2 text-sm text-blue-600 hover:underline"
                    >
                      <Copy className="h-3 w-3" />
                      {copied === label ? '已复制' : '复制'}
                    </button>
                  </div>
                  <pre className="overflow-x-auto rounded-lg bg-slate-900 p-2 font-mono text-[11px] text-slate-100">
                    {cmd}
                  </pre>
                </div>
              ))}
            </div>
          )}

        </section>}

        <section className="rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <h2 className="mb-3 flex items-center gap-2 text-sm font-bold">
            <Lock className="h-4 w-4 text-amber-500" />
            活跃分布式资源租约锁 ({leases.length})
          </h2>
          {leases.length ? (
            <div className="space-y-2">
              {leases.map((l, idx) => (
                <div
                  key={idx}
                  className="rounded-xl border border-slate-200 bg-slate-50 p-3 font-mono text-xs dark:border-slate-800 dark:bg-slate-950"
                >
                  <div className="font-bold">{String(l.key || l.resource || '')}</div>
                  <div className="mt-0.5 text-[11px] text-slate-500">
                    owner={String(l.owner || '')} · mode={String(l.mode || '')}
                  </div>
                </div>
              ))}
            </div>
          ) : (
            <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
              当前没有可见的资源锁。
            </div>
          )}
        </section>
      </div>

      {/* Isolation Benchmark */}
      {!supervisor && <section className="rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
          <div>
            <h2 className="flex items-center gap-2 text-sm font-bold">
              <Gauge className="h-4 w-4 text-emerald-500" />
              WSL2 / Docker 真实隔离容器压测台
            </h2>
            <p className="mt-0.5 text-xs text-slate-500">
              并发验证 PID / 环境变量透传隔离与内存限额，统计 P50 / P95 延迟与吞吐率。
            </p>
          </div>
        </div>

        <form onSubmit={runBench} className="grid gap-3 md:grid-cols-6">
          <div>
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">隔离运行时</label>
            <select
              value={runtime}
              onChange={(e) => setRuntime(e.target.value)}
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            >
              <option value="wsl">WSL2 (wslc)</option>
              <option value="docker">Docker 容器</option>
              <option value="host">Host 受控子进程</option>
              <option value="mock">Mock 基准</option>
            </select>
          </div>
          <div>
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">并发槽位</label>
            <input
              type="number"
              min={1}
              max={16}
              value={concurrency}
              onChange={(e) => setConcurrency(Number(e.target.value))}
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
          </div>
          <div>
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">迭代次数</label>
            <input
              type="number"
              min={1}
              max={24}
              value={iterations}
              onChange={(e) => setIterations(Number(e.target.value))}
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
          </div>
          <div>
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">内存限额 (MB)</label>
            <input
              type="number"
              min={64}
              max={8192}
              value={memoryMb}
              onChange={(e) => setMemoryMb(Number(e.target.value))}
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
          </div>
          <div>
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">Distro / Image（可选）</label>
            <input
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder="默认 Ubuntu / alpine"
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
          </div>
          <div className="flex items-end">
            <button
              type="submit"
              disabled={!canWrite || benching}
              className="inline-flex w-full items-center justify-center gap-1.5 rounded-xl bg-blue-600 px-3 py-2 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-50"
            >
              <Play className="h-3.5 w-3.5" />
              {benching ? '压测中...' : '启动压测'}
            </button>
          </div>
        </form>

        {benchReport && (
          <div className="mt-4 space-y-3 rounded-xl border border-slate-200 bg-slate-50 p-4 dark:border-slate-800 dark:bg-slate-950">
            <div className="flex flex-wrap gap-4 font-mono text-xs">
              <span>
                通过：<strong>{benchReport.passed}/{benchReport.iterations}</strong>
              </span>
              <span>P50: {benchReport.p50_ms}ms</span>
              <span>P95: {benchReport.p95_ms}ms</span>
              <span>吞吐: {benchReport.throughput_per_sec.toFixed(2)} tasks/s</span>
              <span className={benchReport.isolation_verified ? 'text-emerald-600 font-bold' : 'text-red-600 font-bold'}>
                隔离校验：{benchReport.isolation_verified ? 'PASS' : 'FAIL'}
              </span>
            </div>
            <div className="grid gap-1.5 md:grid-cols-2">
              {benchReport.samples.map((s) => (
                <div
                  key={s.index}
                  className="rounded-lg border border-slate-200 bg-white px-3 py-1.5 font-mono text-[11px] dark:border-slate-800 dark:bg-slate-900"
                >
                  #{s.index} · {s.ok ? 'OK' : 'ERR'} · {s.elapsed_ms}ms · {s.detail}
                </div>
              ))}
            </div>
          </div>
        )}
      </section>}
    </div>
  );
};
