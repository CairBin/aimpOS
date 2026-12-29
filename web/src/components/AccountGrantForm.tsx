import React from 'react';
import { Boxes, Gauge, ShieldCheck, Terminal } from 'lucide-react';
import type { AccountQuota, NodeInfo } from '../types';

type Access = NonNullable<AccountQuota['access']>;
type Limits = AccountQuota['limits'];
type WorkerLimits = NonNullable<Limits['worker']>;
export interface Grant {
  enabled: boolean;
  allow_execution: boolean;
  group_id?: string | null;
  access: Access;
  limits: Limits;
}

export function newGrant(): Grant {
  return {
    enabled: true,
    allow_execution: false,
    group_id: null,
    access: { nodes: [], runtimes: null, tiers: null, models: null, docker_images: null, wsl_distros: null, external_workspaces: false },
    limits: {
      max_concurrent: null,
      monthly_tokens: null,
      monthly_cost_usd: null,
      max_output_bytes: null,
      priority: 0,
      reserved_slots: null,
      reserved_docker_cpu_millis: null,
      reserved_docker_memory_mb: null,
      max_storage_bytes: null,
    },
  };
}

const runtimes = { docker: 'Docker', wsl: 'WSL', host_process: '宿主进程', mock: '模拟运行' };
const tiers = { weak: '弱模型', medium: '中模型', strong: '强模型' };
const names = { models: '模型名称', docker_images: 'Docker 镜像', wsl_distros: 'WSL 发行版' };
const limitLabels = {
  max_concurrent: '并发进程', monthly_tokens: '每月 Token', monthly_cost_usd: '每月费用（美元）', max_output_bytes: '累计交付物（字节）',
};
const workerLabels = {
  max_rpm: '每分钟模型调用', max_task_output_bytes: '单次输出（字节）',
  docker_cpu_millis: 'Docker CPU（毫核）', docker_memory_mb: 'Docker 内存（MB）', docker_gpus: 'Docker GPU（张）',
};
const emptyWorker: WorkerLimits = { max_rpm: null, max_task_output_bytes: null, docker_cpu_millis: null, docker_memory_mb: null, docker_gpus: null };

function AllowList({ title, values, options, onChange, children }: {
  title: string;
  values: string[] | null;
  options?: Record<string, React.ReactNode>;
  onChange: (values: string[] | null) => void;
  children?: React.ReactNode;
}) {
  return (
    <fieldset className="min-w-0 space-y-3">
      <legend className="sr-only">{title}</legend>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-sm font-semibold">{title}</span>
        <div className="inline-flex rounded-xl bg-slate-100 p-1 dark:bg-slate-950">
          {['不限', '指定范围'].map((label, index) => {
            const active = (values === null) === (index === 0);
            return <button key={label} type="button" aria-pressed={active}
              className={`min-h-11 rounded-lg px-4 text-sm font-medium ${active ? 'bg-white text-blue-700 shadow-sm dark:bg-slate-800 dark:text-blue-300' : 'text-slate-600 dark:text-slate-400'}`}
              onClick={() => { if (!active) onChange(index ? [] : null); }}>
              {label}
            </button>;
          })}
        </div>
      </div>
      {values !== null && <>
        {options ? (
          <div className="grid gap-3 sm:grid-cols-2">
            {Object.entries(options).map(([key, label]) => (
              <label key={key} className="ui-toggle min-w-0">
                <input type="checkbox" checked={values.includes(key)}
                  onChange={e => onChange(e.target.checked ? [...values, key] : values.filter(v => v !== key))} />
                <span className="min-w-0 break-all">{label}</span>
              </label>
            ))}
          </div>
        ) : (
          <textarea className="ui-input min-h-24 font-mono text-sm" aria-label={title} placeholder="每行一个完整名称，精确匹配"
            value={values.join('\n')} onChange={e => onChange(e.target.value.split('\n'))} />
        )}
        {children}
        {!values.some(v => v.trim()) && <p className="text-sm text-amber-800 dark:text-amber-300">当前范围为空，不允许使用{title}。</p>}
      </>}
    </fieldset>
  );
}

function LimitField({ label, name, value, onChange }: {
  label: string; name: string; value: number | null; onChange: (value: number | null) => void;
}) {
  const decimal = name === 'monthly_cost_usd';
  const max = ['max_rpm', 'docker_gpus'].includes(name) ? 4294967295 : Number.MAX_SAFE_INTEGER;
  return <label className="ui-label">
    <span>{label}</span>
    <input className="ui-input tabular-nums" type="number" inputMode={decimal ? 'decimal' : 'numeric'}
      min={0} max={max} step={decimal ? 'any' : 1} placeholder="不限" value={value ?? ''}
      onChange={e => onChange(e.target.value === '' ? null : e.target.valueAsNumber)} />
  </label>;
}

export function normalizeGrant(grant: Grant): Grant {
  const access = { ...grant.access };
  for (const key of Object.keys(names) as Array<keyof typeof names>) {
    const values = access[key];
    if (values) access[key] = [...new Set(values.map(v => v.trim()).filter(Boolean))];
  }
  const limits: Limits = {
    ...grant.limits,
    priority: Number.isFinite(grant.limits.priority) ? Math.max(-100, Math.min(100, Math.trunc(grant.limits.priority ?? 0))) : 0,
    reserved_slots: grant.limits.reserved_slots ?? null,
    reserved_docker_cpu_millis: grant.limits.reserved_docker_cpu_millis ?? null,
    reserved_docker_memory_mb: grant.limits.reserved_docker_memory_mb ?? null,
    max_storage_bytes: grant.limits.max_storage_bytes ?? null,
  };
  return {
    ...grant,
    group_id: grant.group_id?.trim() || null,
    access,
    limits,
  };
}

export const AccountGrantForm: React.FC<{
  grant: Grant;
  setGrant: (g: Grant) => void;
  available: string[];
  nodes: NodeInfo[];
  hideEnabled?: boolean;
  groups?: Array<{ id: string; name: string }>;
}> = ({ grant, setGrant, available, nodes, hideEnabled = false, groups = [] }) => {
  const { access, limits } = grant;
  const worker = limits.worker ?? emptyWorker;
  const storageMiB = limits.max_storage_bytes != null ? Math.round((limits.max_storage_bytes / (1024 * 1024)) * 100) / 100 : null;
  const changeAccess = (patch: Partial<Access>) => setGrant({ ...grant, access: { ...access, ...patch } });
  const nodeOptions = Object.fromEntries([...new Set([...available, ...(access.nodes ?? [])])].map(name => {
    const node = nodes.find(n => n.name === name && n.online);
    return [name, <>
      <span className="block font-mono font-semibold">{name}</span>
      <span className="mt-1 block text-xs font-normal">
        {!available.includes(name) ? '凭据已移除，请取消勾选' : node ? `${node.maintenance ? '维护中' : '在线'} · ${node.capabilities.os} · ${node.capabilities.cpu_cores} 核` : '离线 · 已绑定凭据'}
      </span>
    </>];
  }));

  return <>
    <section data-section="permissions" tabIndex={-1} className="outline-none space-y-4">
      <h3 className="flex items-center gap-2 font-semibold"><ShieldCheck className="size-5 text-blue-500" />账号权限</h3>
      {!hideEnabled && <>
        <label className="ui-toggle">
          <input type="checkbox" checked={grant.enabled} onChange={e => setGrant({ ...grant, enabled: e.target.checked })} />
          启用账号
        </label>
        {!grant.enabled && <p className="ui-warning">停用后无法登录，队列暂停派发。正在运行的任务不会被强制终止。</p>}
      </>}
      {!hideEnabled && groups.length > 0 && (
        <label className="ui-label">
          <span>所属用户组</span>
          <select
            className="ui-input"
            value={grant.group_id ?? ''}
            onChange={e => setGrant({ ...grant, group_id: e.target.value || null })}
          >
            <option value="">无（独立配置）</option>
            {groups.map(g => (
              <option key={g.id} value={g.id}>{g.name} ({g.id})</option>
            ))}
          </select>
        </label>
      )}
      <label className="ui-toggle">
        <input type="checkbox" checked={grant.allow_execution} onChange={e => setGrant({
          ...grant, allow_execution: e.target.checked,
          access: e.target.checked ? access : { ...access, external_workspaces: false, sync_workspaces: false },
        })} />
        允许执行代码和命令
      </label>
      {grant.allow_execution ? <>
        <p className="ui-warning">请仅授权可信用户。宿主进程可以访问执行账号有权读取的文件和环境变量。</p>
        <label className="ui-label">
          <span>工作区</span>
          <select className="ui-input" value={access.external_workspaces ? 'external' : access.sync_workspaces ? 'sync' : 'local'}
            onChange={e => changeAccess({ external_workspaces: e.target.value === 'external', sync_workspaces: e.target.value === 'sync' })}>
            <option value="local">账号独立工作区</option>
            <option value="sync">项目工作区跨节点同步</option>
            <option value="external">允许外部工作区</option>
          </select>
        </label>
        {access.external_workspaces && <p className="ui-warning">此授权允许访问托管目录以外的路径。仅授予可信用户。</p>}
        {access.sync_workspaces && <p className="ui-note">请为该用户分配支持工作区同步的节点。</p>}
      </> : <p className="ui-muted">仅允许模型类任务。工作区同步和外部路径访问已关闭。</p>}
    </section>
    <section data-section="nodes" tabIndex={-1} className="outline-none space-y-4">
      <h3 className="flex items-center gap-2 font-semibold"><Boxes className="size-5 text-blue-500" />节点分配</h3>
      <AllowList title="计算节点" options={nodeOptions} values={access.nodes} onChange={nodes => changeAccess({ nodes })}>
        {!available.length && <p className="ui-note">按名称分配前，需在 Kernel 的 <code>node_tokens</code> 中为每个节点绑定独立凭据。</p>}
      </AllowList>
      {access.nodes === null && <p className="ui-muted">不限范围会包含以后接入的节点。</p>}
    </section>
    <section data-section="models" tabIndex={-1} className="outline-none space-y-4">
      <h3 className="flex items-center gap-2 font-semibold"><Terminal className="size-5 text-blue-500" />运行环境与模型</h3>
      <AllowList title="运行环境" options={runtimes} values={access.runtimes} onChange={runtimes => changeAccess({ runtimes })} />
      <AllowList title="模型层级" options={tiers} values={access.tiers} onChange={tiers => changeAccess({ tiers })} />
      {(Object.keys(names) as Array<keyof typeof names>).map(key => (
        <AllowList key={key} title={names[key]} values={access[key]} onChange={value => changeAccess({ [key]: value })} />
      ))}
    </section>
    <section data-section="limits" tabIndex={-1} className="outline-none space-y-5">
      <h3 className="flex items-center gap-2 font-semibold"><Gauge className="size-5 text-blue-500" />资源配额</h3>
      <p className="ui-muted">留空表示不限。填 0 会将该项上限设为零。月度用量按 UTC 月初重置，交付物跨月累计。</p>
      <div className="grid gap-5 sm:grid-cols-2">
        {(Object.keys(limitLabels) as Array<keyof typeof limitLabels>).map(key => (
          <LimitField key={key} name={key} label={limitLabels[key]} value={limits[key]}
            onChange={value => setGrant({ ...grant, limits: { ...limits, [key]: value } })} />
        ))}
      </div>
      <h4 className="font-medium">调度优先级与算力预留</h4>
      <p className="ui-muted">高优先级任务优先出队；已预留槽位 / Docker 算力不会被低优用户抢占，保障核心任务随时可跑。</p>
      <div className="grid gap-5 sm:grid-cols-2">
        <label className="ui-label">
          <span>调度优先级（-100 ~ 100）</span>
          <div className="flex flex-wrap gap-2">
            <input
              className="ui-input w-28 tabular-nums"
              type="number"
              min={-100}
              max={100}
              step={1}
              value={limits.priority ?? 0}
              onChange={e => setGrant({ ...grant, limits: { ...limits, priority: Number.isNaN(e.target.valueAsNumber) ? 0 : e.target.valueAsNumber } })}
            />
            <div className="flex flex-wrap gap-1.5">
              {[['低', -10], ['普通', 0], ['高', 50], ['核心', 100]] .map(([label, val]) => (
                <button
                  key={label}
                  type="button"
                  onClick={() => setGrant({ ...grant, limits: { ...limits, priority: val as number } })}
                  className={`rounded-lg border px-2.5 py-1 text-xs font-medium ${
                    (limits.priority ?? 0) === val
                      ? 'border-blue-500 bg-blue-50 text-blue-700 dark:bg-blue-500/20 dark:text-blue-200'
                      : 'border-slate-200 text-slate-600 hover:bg-slate-50 dark:border-slate-700 dark:text-slate-300'
                  }`}
                >
                  {label} ({val})
                </button>
              ))}
            </div>
          </div>
        </label>
        <LimitField
          name="reserved_slots"
          label="预留并发槽位（个）"
          value={limits.reserved_slots ?? null}
          onChange={value => setGrant({ ...grant, limits: { ...limits, reserved_slots: value } })}
        />
        <LimitField
          name="reserved_docker_cpu_millis"
          label="预留 Docker CPU（毫核）"
          value={limits.reserved_docker_cpu_millis ?? null}
          onChange={value => setGrant({ ...grant, limits: { ...limits, reserved_docker_cpu_millis: value } })}
        />
        <LimitField
          name="reserved_docker_memory_mb"
          label="预留 Docker 内存（MB）"
          value={limits.reserved_docker_memory_mb ?? null}
          onChange={value => setGrant({ ...grant, limits: { ...limits, reserved_docker_memory_mb: value } })}
        />
      </div>

      <h4 className="font-medium">独立 NAS / 对象存储空间限额</h4>
      <p className="ui-muted">Supervisor 交付物与工作区快照自动隔离在 <code>users/&lt;账号ID&gt;/</code> 目录，超限时自动拦截写入以保护 NAS 空间。</p>
      <div className="grid gap-5 sm:grid-cols-2">
        <label className="ui-label">
          <span>NAS 空间上限（MiB）</span>
          <input
            className="ui-input tabular-nums"
            type="number"
            min={0}
            step="any"
            placeholder="不限（例如 1024 = 1 GiB）"
            value={storageMiB ?? ''}
            onChange={e => {
              const raw = e.target.value;
              const bytes = raw === '' ? null : Math.max(0, Math.round(e.target.valueAsNumber * 1024 * 1024));
              setGrant({ ...grant, limits: { ...limits, max_storage_bytes: Number.isFinite(bytes as number) ? bytes : null } });
            }}
          />
        </label>
        <div className="flex flex-wrap items-end gap-1.5 pb-1">
          {[['256 MiB', 256], ['1 GiB', 1024], ['5 GiB', 5120], ['20 GiB', 20480], ['不限', null]].map(([label, mb]) => (
            <button
              key={String(label)}
              type="button"
              onClick={() => setGrant({ ...grant, limits: { ...limits, max_storage_bytes: mb == null ? null : (mb as number) * 1024 * 1024 } })}
              className="rounded-lg border border-slate-200 px-2.5 py-1.5 text-xs font-medium text-slate-600 hover:border-blue-400 hover:text-blue-600 dark:border-slate-700 dark:text-slate-300"
            >
              {label}
            </button>
          ))}
        </div>
      </div>

      <h4 className="font-medium">Worker 限额</h4>
      <div className="grid gap-5 sm:grid-cols-2">
        {(Object.keys(workerLabels) as Array<keyof typeof workerLabels>).map(key => (
          <LimitField key={key} name={key} label={workerLabels[key]} value={worker[key]}
            onChange={value => setGrant({ ...grant, limits: { ...limits, worker: { ...worker, [key]: value } } })} />
        ))}
      </div>
    </section>
  </>;
};
