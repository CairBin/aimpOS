import { OperationsPanel } from './OperationsPanel';
import React, { useEffect, useRef, useState } from 'react';
import { Activity, ArrowRight, ChevronRight, CirclePause, Cpu, KeyRound, Network, Play, Plus, Power, Server, Wrench } from 'lucide-react';
import { Link } from 'react-router-dom';
import { apiJson, fmtDateTime, fmtTime } from '../api/client';
import { useAimp } from '../context/AimpContext';
import type { NodeInfo } from '../types';
import { TokenDialog } from './TokenDialog';

type Mode = 'active' | 'maintenance' | 'disabled';
type Sample = { at: string; cpu: number; available_mb: number; gpu: number | null; active: number };
type Session = { upgrading?: boolean; info: NodeInfo; samples: Sample[] };
type Group = { name: string; source: 'config' | 'issued' | 'shared'; mode: Mode; sessions: Session[]; last_seen?: string };
type Fleet = { revision: string; nodes: Group[]; shared: boolean; has_unbound_sessions: boolean };
const endpoint = '/api/v1/admin/nodes';

function visibleGroups(nodes: NodeInfo[]) {
  const groups = new Map<string, Group>();
  for (const info of nodes) {
    const row: Group = groups.get(info.name) ?? {
      name: info.name, source: 'shared', mode: info.maintenance ? 'maintenance' : 'active', sessions: [],
    };
    row.sessions.push({ info, samples: [] });
    groups.set(row.name, row);
  }
  return Array.from(groups.values());
}

function state(row: Group) {
  if (row.mode === 'disabled') return { title: '已停用', color: 'bg-slate-400' };
  if (!row.sessions.length) {
    if (row.mode === 'maintenance') return { title: row.last_seen ? '维护离线' : '待接入', color: 'bg-amber-500' };
    return row.last_seen ? { title: '已离线', color: 'bg-rose-500' } : { title: '未连接', color: 'bg-slate-400' };
  }
  if (row.mode === 'maintenance') return {
    title: row.sessions.some(s => s.info.metrics.active_processes) ? '排空中' : '维护中', color: 'bg-amber-500',
  };
  return { title: '在线', color: 'bg-emerald-500' };
}

function Meter({ title, detail, values, value }: {
  title: string; detail: string; values: (number | null)[]; value?: number | null;
}) {
  const pct = (n: number) => Math.max(0, Math.min(100, n));
  const path = values.map((v, i) => v == null ? '' :
    `${i === 0 || values[i - 1] == null ? 'M' : 'L'} ${i * 200 / Math.max(values.length - 1, 1)} ${44 - pct(v) * 0.4}`
  ).join(' ');
  return <div className="min-w-0 space-y-2 tabular-nums">
    <div className="flex items-baseline justify-between gap-2">
      <dt className="text-sm font-semibold">{title}</dt>
      <dd className="font-mono text-base font-semibold">{value == null ? '—' : `${pct(value).toFixed(1)}%`}</dd>
    </div>
    <div className="h-1.5 overflow-hidden rounded-full bg-slate-100 dark:bg-slate-800">
      {value != null && <div className={`h-full rounded-full ${value > 90 ? 'bg-amber-500' : 'bg-blue-600 dark:bg-blue-400'}`} style={{width: `${pct(value)}%`}} />}
    </div>
    <p className="ui-muted">{detail}</p>
    {values.length > 1 && values.some(v => v != null) && <svg viewBox="0 0 200 48" preserveAspectRatio="none"
      role="img" aria-label={`${title}最近 ${values.length} 次采样，纵轴 0 到 100%`}
      className="h-12 w-full text-blue-600 dark:text-blue-400">
      <path d="M0 24H200 M0 44H200" stroke="currentColor" opacity=".16" strokeDasharray="3 4" />
      <path d={path} stroke="currentColor" strokeWidth="2" fill="none" strokeLinecap="round" strokeLinejoin="round" vectorEffect="non-scaling-stroke" />
    </svg>}
  </div>;
}

function SessionDetail({ session }: { session: Session }) {
  const { info, samples } = session;
  const { capabilities: caps, metrics: m } = info;
  const used = (free: number) => caps.memory_mb ? 100 * (1 - free / caps.memory_mb) : null;
  const gb = (mb: number) => (mb / 1024).toFixed(1);
  const models = Object.entries(caps.worker_models ?? {}).flatMap(([tier, names]) => names.map(name => `${tier} · ${name}`));
  return <article className="min-w-0 space-y-5 border-t border-slate-200 py-5 dark:border-slate-800">
    <div className="flex flex-wrap items-center justify-between gap-3">
      <span className="flex items-center gap-2 text-sm font-medium"><Cpu className="size-4" />{caps.os} / {caps.arch}</span>
      <span className="ui-muted">{info.worker_version || '版本未知'} · {session.upgrading ? '等待任务结束后升级' : info.managed ? '托管更新' : '手动更新'}</span>
      <span className="ui-muted">心跳 {fmtTime(info.last_heartbeat)}</span>
      <span className="font-mono text-sm">{m.active_processes} / {m.max_processes} 槽位</span>
    </div>
    <dl className="grid gap-6 sm:grid-cols-3">
      <Meter title="CPU" value={m.cpu_usage_pct} values={samples.map(s => s.cpu)} detail={`${caps.cpu_cores} 个逻辑核心`} />
      <Meter title="内存" value={used(m.free_memory_mb)} values={samples.map(s => used(s.available_mb))}
        detail={caps.memory_mb ? `可用 ${gb(m.free_memory_mb)} / ${gb(caps.memory_mb)} GiB` : '未上报'} />
      <Meter title="GPU" value={m.gpu_usage_pct} values={samples.map(s => s.gpu)}
        detail={!caps.gpu_count ? '未声明 GPU' : `${caps.gpu_count} 张 · ${m.gpu_usage_pct == null ? '利用率未上报' : '平均利用率'}`} />
    </dl>
    {samples.length > 1 && <p className="ui-muted flex flex-wrap items-center gap-2">
      <Activity className="size-4" />{fmtTime(samples[0].at)} – {fmtTime(samples[samples.length - 1].at)}
      <span>· 最近 {samples.length} 次采样 · 同时运行最多 {Math.max(...samples.map(s => s.active))} 个进程</span>
    </p>}
    <div className="flex flex-wrap gap-2">
      {[...caps.runtimes, ...Object.entries(caps.labels ?? {}).map(([k,v]) => `${k}=${v}`),
        ...(caps.supports_workspace_sync ? ['工作区同步'] : []), ...(caps.supports_worker_limits ? ['Worker 限额'] : [])].map((label,i) => (
        <span key={i} className="rounded-lg bg-slate-100 px-2.5 py-1.5 text-xs break-all dark:bg-slate-800">{label}</span>
      ))}
    </div>
    {caps.worker_models == null ? <p className="ui-warning">旧版节点需要升级后才能接收账号任务。</p> :
      !caps.supports_worker_limits && <p className="ui-warning">需要升级后才能接收设置了 Worker 限额的任务。</p>}
    <details className="min-w-0">
      <summary className="min-h-11 py-3 text-sm font-medium text-blue-700 dark:text-blue-300">会话与可用模型（{models.length}）</summary>
      <p className="mb-3 font-mono text-xs break-all text-slate-500">{info.node_id}</p>
      {models.map((model, i) => <p key={i} className="ui-muted break-all">{model}</p>)}
    </details>
  </article>;
}

export function NodeOperations() {
  const { auth, nodes, lastSync, connected, refreshAll } = useAimp();
  const admin = !!auth?.protected && auth.role === 'admin';
  const [fleet, setFleet] = useState<Fleet>();
  const [selected, setSelected] = useState('');
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState('');
  const [secret, setSecret] = useState<{ name: string; token: string }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [syncError, setSyncError] = useState('');
  const [notice, setNotice] = useState('');
  const [retry, setRetry] = useState(0);
  const detail = useRef<HTMLDivElement>(null);
  const sequence = useRef(0);
  useEffect(() => {
    if (!admin || busy) return;
    const request = ++sequence.current;
    const controller = new AbortController();
    apiJson<Fleet>(endpoint, { signal: controller.signal }).then(data => {
      if (request === sequence.current) { setFleet(data); setSyncError(''); }
    }).catch(err => {
      if (!controller.signal.aborted && request === sequence.current) setSyncError(err instanceof Error ? err.message : '节点状态加载失败');
    });
    return () => controller.abort();
  }, [admin, lastSync, busy, retry]);

  useEffect(() => {
    if (!secret) return;
    const warn = (e: BeforeUnloadEvent) => { e.preventDefault(); e.returnValue = true; };
    window.addEventListener('beforeunload', warn);
    return () => window.removeEventListener('beforeunload', warn);
  }, [secret]);

  const groups = admin ? fleet?.nodes ?? [] : visibleGroups(nodes);
  const current = groups.find(n => n.name === selected) ?? groups[0];
  const available = groups.filter(n => n.mode === 'active').flatMap(n => n.sessions);
  const free = available.filter(s => !s.upgrading).reduce((v, s) => v + Math.max(0, s.info.metrics.max_processes - s.info.metrics.active_processes), 0);
  const down = groups.filter(n => n.mode === 'active' && !n.sessions.length && n.last_seen);
  const sessions = groups.flatMap(n => n.sessions);
  const editable = admin && current && current.source !== 'shared';
  const pending = current?.sessions.reduce((v, s) => v + s.info.metrics.active_processes, 0) ?? 0;
  const canRegister = fleet && !fleet.shared && !fleet.has_unbound_sessions;

  async function change(action: 'register' | 'rotate' | 'set_mode', mode?: Mode) {
    if (!fleet || busy) return;
    const target = action === 'register' ? name.trim() : current.name;
    if (action === 'rotate' && !window.confirm(`为 ${target} 重新签发节点令牌？旧令牌将永久失效。`)) return;
    if (mode === 'disabled' && !window.confirm(`停用 ${target} 并断开其空闲连接？重新启用前无法接入。`)) return;
    if (mode === 'active' && !window.confirm(`允许 ${target} 立即接收符合条件的排队任务？`)) return;
    sequence.current++;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const { token, ...data } = await apiJson<Fleet & { token?: string }>(endpoint, {
        method: 'POST', headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ action, name: target, mode, revision: fleet.revision }),
      });
      setFleet(data);
      setSelected(target);
      if (token) setSecret({ name: target, token });
      setCreating(false);
      setName('');
      setNotice(`${target} 的设置已生效`);
      void refreshAll();
    } catch (e) {
      setError(e instanceof Error ? e.message : '节点设置保存失败');
    } finally {
      setBusy(false);
    }
  }

  const feedback = error ? <p role="alert" className="ui-warning break-all">{error}</p> :
    notice && <p role="status" className="ui-note break-all">{notice}</p>;

  return <section className="ui-panel">
    <div className="space-y-5 p-5 sm:p-7">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <h2 className="flex items-center gap-3 text-lg font-semibold"><Network className="size-5 text-blue-600 dark:text-blue-400" />计算节点</h2>
        {admin && <button type="button" className="ui-primary" disabled={busy || !fleet}
          onClick={() => { setCreating(!creating); setNotice(''); setError(''); }}>
          <Plus className="size-4" />{creating ? '取消注册' : '注册节点'}
        </button>}
      </div>
      {admin && <OperationsPanel nodes={sessions.map(s => s.info)} />}
      {creating && <form className="space-y-4 rounded-xl bg-slate-50 p-5 dark:bg-slate-950" onSubmit={e => { e.preventDefault(); void change('register'); }}>
        {canRegister ? <>
          <p className="ui-muted">为每台 Worker 签发独立令牌。新节点先进入维护模式，核对环境和容量后再开放派发。</p>
          <div className="flex flex-wrap items-end gap-3">
            <label className="ui-label min-w-0 flex-1 basis-52"><span>节点名称</span>
              <input className="ui-input font-mono" required maxLength={64} autoComplete="off" spellCheck={false} placeholder="例如 linux-docker-01"
                value={name} onChange={e => setName(e.target.value)} disabled={busy} />
            </label>
            <button className="ui-primary" disabled={busy || !name.trim()}><KeyRound className="size-4" />注册并签发令牌</button>
          </div>
        </> : <p className="ui-warning">当前使用共享凭据或存在未绑定的连接。请先迁移共享口令并断开未绑定节点，再注册独立节点。</p>}
        {feedback}
      </form>}
      {syncError && <div role="alert" className="ui-warning flex flex-wrap items-center justify-between gap-2">
        <span>无法刷新节点状态 · {syncError}</span><button className="ui-btn" onClick={() => setRetry(n => n+1)}>重试</button>
      </div>}
      {!connected && <p role="status" className="ui-warning">内核连接中断，节点信息可能已过期。</p>}
      {admin && !fleet && !syncError ? <p className="ui-muted">正在读取节点状态…</p> : <>
        <dl className="grid grid-cols-2 gap-5 tabular-nums sm:grid-cols-4">
          {[
            ['在线连接', sessions.length], ['可派发空位', free],
            ['维护节点', groups.filter(n => n.mode === 'maintenance').length],
            ['运行进程', sessions.reduce((v,s) => v + s.info.metrics.active_processes, 0)],
          ].map(([label,value]) => <div key={label}>
            <dt className="ui-muted">{label}</dt><dd className="mt-1 text-2xl font-semibold">{value}</dd>
          </div>)}
        </dl>
        {!!down.length && <div className="ui-warning flex flex-wrap items-center gap-3">
          <span>有 {down.length} 个节点离线</span>
          {down.map(node => <button key={node.name} className="min-h-11 font-mono font-semibold break-all underline" disabled={busy} onClick={() => {
            setSelected(node.name); setNotice(''); setError(''); detail.current?.scrollIntoView();
          }}>{node.name}</button>)}
          <Link to="/automation" className="ui-btn ml-auto">告警设置</Link>
        </div>}
      </>}
    </div>
    {current ? <div className="grid min-w-0 border-t border-slate-200 xl:grid-cols-[minmax(16rem,0.8fr)_minmax(0,2fr)] dark:border-slate-800">
      <nav aria-label="节点连接拓扑" className="min-w-0 bg-slate-50/60 p-5 dark:bg-slate-950/40">
        <div className="mb-3 flex items-center gap-3 text-sm font-semibold"><Server className="size-4 text-blue-600" />AIMP Kernel</div>
        <div className="max-h-[30rem] space-y-2 overflow-y-auto pl-1">
          {groups.map(n => <div key={n.name} className="flex items-center">
            <span aria-hidden="true" className="relative w-5 shrink-0 self-stretch border-l border-slate-300 dark:border-slate-700">
              <span className="absolute top-1/2 left-0 w-full border-b border-slate-300 dark:border-slate-700" />
            </span>
            <button aria-current={current.name === n.name} disabled={busy} onClick={() => {
              setSelected(n.name); setNotice(''); setError('');
              if (window.matchMedia('(width < 80rem)').matches) detail.current?.scrollIntoView({block:'start'});
            }} className={`flex min-w-0 flex-1 items-center gap-3 rounded-xl border p-4 text-left transition-colors ${
              current.name === n.name ? 'border-blue-500 bg-blue-50 dark:bg-blue-500/10' : 'border-slate-200 bg-white hover:border-blue-400 dark:border-slate-800 dark:bg-slate-900'}`}>
              <span className={`size-2.5 shrink-0 rounded-full ${state(n).color}`} />
              <span className="min-w-0 flex-1">
                <span className="block truncate font-mono text-sm font-semibold" title={n.name}>{n.name}</span>
                <span className="mt-1 block text-xs text-slate-600 dark:text-slate-400">{state(n).title}{!!n.sessions.length && ` · ${n.sessions.length} 个连接`}</span>
              </span>
              <ChevronRight className="size-4 shrink-0 text-slate-500" />
            </button>
          </div>)}
        </div>
      </nav>
      <div ref={detail} className="min-w-0 space-y-4 p-5 sm:p-7">
        <div className="flex flex-wrap items-center justify-between gap-3">
          <h3 className="font-mono text-lg font-semibold break-all">{current.name}</h3>
          <span className="ui-muted flex items-center gap-2"><span className={`size-2 rounded-full ${state(current).color}`} />{state(current).title}</span>
        </div>
        {admin && <p className="ui-muted">{current.source === 'issued' ? '控制台签发 · 使用 Worker 本地模型配置' :
          current.source === 'config' ? 'TOML 独立凭据' : '共享身份 · 无法按名称维护'}{!current.sessions.length && current.last_seen && ` · 最后心跳 ${fmtDateTime(current.last_seen)}`}</p>}
        {current.mode !== 'active' && <p className="ui-note">
          {current.mode === 'disabled' ? '节点接入已关闭。启用后先进入维护模式。'
            : pending > 0 ? `已暂停派发，等待 ${pending} 个进程结束或完成审批。` : '暂停新任务派发。可以检查配置或进行停机维护。'}
        </p>}
        {editable && !creating && <>
          <fieldset disabled={busy || !!syncError || !connected} className="flex min-w-0 flex-wrap gap-3">
            {current.mode === 'active' && <button className="ui-btn" onClick={() => void change('set_mode','maintenance')}><CirclePause className="size-4" />进入维护</button>}
            {current.mode === 'maintenance' && <button className="ui-primary" onClick={() => void change('set_mode','active')}><Play className="size-4" />开放派发</button>}
            {current.mode === 'disabled' ? <>
              <button className="ui-btn" onClick={() => void change('set_mode','maintenance')}><Wrench className="size-4" />启用并维护</button>
              {current.source === 'issued' && <button className="ui-btn" onClick={() => void change('rotate')}><KeyRound className="size-4" />轮换令牌</button>}
            </> : <button className="ui-btn text-red-700 dark:text-red-300" disabled={pending > 0} onClick={() => void change('set_mode','disabled')}><Power className="size-4" />停用</button>}
          </fieldset>
          {feedback}
          <Link to="/accounts" className="inline-flex min-h-11 items-center gap-2 text-sm font-medium text-blue-700 dark:text-blue-300">分配给用户 <ArrowRight className="size-4" /></Link>
        </>}
        {current.sessions.map(session => <SessionDetail key={session.info.node_id} session={session} />)}
        {!current.sessions.length && current.mode !== 'disabled' && <div className="space-y-3">
          {current.last_seen && <p className="ui-muted">断线任务会等待符合授权和运行条件的节点接手。中断的审批需要人工处理。</p>}
          {editable && <><p className="ui-muted">在 Worker 上配置 <code>AIMP_NODE_TOKEN</code> 后执行。按环境调整运行时和内核地址。跨机时请使用 Worker 可访问的内核地址。</p>
            <pre className="overflow-auto rounded-xl bg-slate-950 p-4 text-sm text-slate-100"><code>{(() => {
              const proto = location.protocol === 'https:' ? 'wss' : 'ws';
              const wsHost = auth?.ws_separated && auth?.ws_port
                ? `${location.hostname.includes(':') && !location.hostname.startsWith('[') ? `[${location.hostname}]` : location.hostname}:${auth.ws_port}`
                : location.host;
              return `aimp node join --kernel ${proto}://${wsHost}/ws/node --name=${current.name} --runtime host`;
            })()}</code></pre>
          </>}
        </div>}
      </div>
    </div> : (!admin || fleet) && <p className="ui-muted border-t border-slate-200 p-6 dark:border-slate-800">
      {admin ? '还没有计算节点。注册一个独立节点，或在 TOML 中绑定节点凭据。' : '暂无可用的在线计算节点。'}
    </p>}
    {secret && <TokenDialog node id={secret.name} token={secret.token} dismiss={() => setSecret(undefined)} />}
  </section>;
}
