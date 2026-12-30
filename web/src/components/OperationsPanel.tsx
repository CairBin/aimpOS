import { useCallback, useEffect, useRef, useState } from 'react';
import { CalendarClock, PackageCheck, RefreshCw } from 'lucide-react';
import { apiJson, fmtDateTime } from '../api/client';
import type { NodeInfo } from '../types';

type Status = {
  revision: string;
  kernel_version: string;
  worker_version: string | null;
  backup: {
    enabled: boolean;
    interval_hours: number;
    keep_last: number;
    key_ready: boolean;
    last_success?: string;
    next_run?: string;
    last_error?: string;
    running: boolean;
    retained: number;
  };
};
const endpoint = '/api/v1/admin/operations';
export function OperationsPanel({ nodes, onBackup }: { nodes?: NodeInfo[]; onBackup?: () => Promise<void> }) {
  const [status, setStatus] = useState<Status>();
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState('');
  const [message, setMessage] = useState('');
  const [enabled, setEnabled] = useState(false);
  const [hours, setHours] = useState('24');
  const [keep, setKeep] = useState('7');
  const [version, setVersion] = useState('');
  const [dirty, setDirty] = useState(false);
  const latestBackup = useRef<string | undefined>(undefined);
  const accept = (s: Status) => {
    setStatus(s); setEnabled(s.backup.enabled); setHours(String(s.backup.interval_hours));
    setKeep(String(s.backup.keep_last)); setVersion(s.worker_version || ''); setDirty(false);
  };
  const reload = useCallback(async () => {
    setBusy(true);
    try { accept(await apiJson<Status>(endpoint)); setProblem(''); }
    catch(e) { setProblem(e instanceof Error ? e.message : '读取策略失败'); }
    finally { setBusy(false); }
  }, []);
  useEffect(() => { void reload(); }, [reload]);
  useEffect(() => {
    if (!status || !onBackup) return;
    if (latestBackup.current !== undefined && latestBackup.current !== (status.backup.last_success || '')) void onBackup();
    latestBackup.current = status.backup.last_success || '';
  }, [onBackup, status]);
  useEffect(() => {
    if (!status || busy || dirty) return;
    let live = true;
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try {
        const s = await apiJson<Status>(endpoint);
        if (live) accept(s);
      } catch (err) {
        if (live) setProblem(err instanceof Error ? err.message : '读取策略失败');
      }
    }, 15000);
    return () => { live = false; clearInterval(timer); };
  }, [status, busy, dirty]);
  const submit = async (run: boolean) => {
    if (!status) return;
    setBusy(true); setProblem(''); setMessage('');
    try {
      if (run) {
        await apiJson('/api/v1/admin/backups/run', { method: 'POST' });
        await reload();
        setMessage('已完成加密备份和历史轮换。');
      } else {
        const change = nodes ? { action: 'workers', version } :
          { action: 'backup', enabled, interval_hours: Number(hours), keep_last: Number(keep) };
        const response = await apiJson<Status>(endpoint, {
          method: 'POST', headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ ...change, revision: status.revision }),
        });
        accept(response);
        setMessage(nodes ? (response.worker_version ? '目标版本已发布。已托管的节点会在任务结束后升级。' : '已暂停新升级。') :
          (response.backup.enabled ? '自动备份已启用。首次到期后会在后台运行。' : '自动备份已暂停，历史文件已保留。'));
      }
    } catch(e) {
      setProblem(e instanceof Error ? e.message : '操作失败');
    } finally { setBusy(false); }
  };
  const b = status?.backup;
  const online = nodes?.filter(n => n.online) || [];
  return <form className="min-w-0 space-y-4 rounded-xl border border-slate-200 bg-slate-50 p-4 dark:border-slate-700 dark:bg-slate-950 sm:p-5"
    onChange={() => { setDirty(true); setMessage(''); }}
    onSubmit={e => { e.preventDefault(); void submit(false); }}>
    <div className="flex flex-wrap items-center justify-between gap-3">
      <h3 className="flex items-center gap-2 font-semibold">
        {nodes ? <PackageCheck className="size-5 text-blue-500" /> : <CalendarClock className="size-5 text-blue-500" />}
        {nodes ? 'Worker 版本管理' : '定时加密备份'}
      </h3>
      <button type="button" className="ui-btn" disabled={busy} onClick={() => { setMessage(''); void reload(); void onBackup?.(); }}>
        <RefreshCw className={`size-4 ${busy ? 'animate-spin' : ''}`} />{dirty ? '重置并刷新' : '刷新'}
      </button>
    </div>
    {status && <fieldset disabled={busy} className="min-w-0 space-y-4">
      {nodes ? <>
        <div className="ui-muted">内核 {status.kernel_version} · 目标 {status.worker_version || '未指定'} · 在线托管 {online.filter(n => n.managed).length} / {online.length}</div>
        {online.length > 0 && <div className="space-y-2">
          {online.map(n => <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 pb-2 text-sm dark:border-slate-800" key={n.node_id}>
            <span className="break-all font-medium">{n.name} · {n.capabilities.os} / {n.capabilities.arch}</span>
            <div className="flex items-center gap-3"><span className="font-mono">{n.worker_version || '未上报'}</span>
              <span className="ui-muted">{!n.managed ? '手动更新' : !status.worker_version ? '已托管' : n.worker_version === status.worker_version ? '已同步' : '版本不同'}</span></div>
          </div>)}
        </div>}
        <div className="flex flex-wrap items-end gap-3">
          <label className="ui-label min-w-0 flex-1 basis-48"><span>目标版本</span>
            <input className="ui-input font-mono" value={version} maxLength={48} placeholder="例如 0.2.0，留空暂停升级" onChange={e => setVersion(e.target.value)} />
          </label>
          <button className="ui-primary" disabled={!dirty}>保存目标版本</button>
        </div>
        <details className="ui-muted">
          <summary className="min-h-11 cursor-pointer py-3 font-medium text-blue-700 dark:text-blue-400">接入托管更新</summary>
          <p>先在发布机签名并将各平台安装包放入共享目录。把验证公钥单独复制到 Worker，配置独立节点令牌后使用下面的启动方式。内核只发布目标版本。节点先验证签名，等待任务完成，再切换到更高版本。</p>
          <code className="mt-3 block break-all rounded-lg bg-slate-200 p-3 dark:bg-slate-800">aimp node managed --config aimp-worker.toml --repository &lt;共享目录&gt; --public worker.pub --control-url {window.location.origin}</code>
        </details>
      </> : b && <>
        <div className="flex flex-wrap items-center justify-between gap-3">
          <label className="flex min-h-11 items-center gap-3 font-medium"><input type="checkbox" className="size-5 accent-blue-600" checked={enabled} onChange={e => setEnabled(e.target.checked)} />启用定时备份</label>
          <span className="ui-muted">{b.running ? '正在备份' : b.enabled ? '运行中' : '未启用'} · 已记录 {b.retained} 份 · {b.key_ready ? '密钥可用' : '密钥未配置'}</span>
        </div>
        <div className="grid items-end gap-4 sm:grid-cols-2 lg:grid-cols-3">
          <label className="ui-label"><span>间隔（小时）</span><input className="ui-input" type="number" min={1} max={720} required value={hours} onChange={e => setHours(e.target.value)} /></label>
          <label className="ui-label"><span>保留最近（份）</span><input className="ui-input" type="number" min={1} max={365} required value={keep} onChange={e => setKeep(e.target.value)} /></label>
          <div className="flex flex-wrap gap-2">
            <button className="ui-primary" disabled={!dirty || (enabled && !b.key_ready)}>保存策略</button>
            <button type="button" className="ui-btn" disabled={!b.enabled || !b.key_ready || dirty || b.running} onClick={() => void submit(true)}>立即执行</button>
          </div>
        </div>
        <div className="ui-muted flex flex-wrap gap-x-6 gap-y-2"><span>上次成功　{b.last_success ? fmtDateTime(b.last_success) : '暂无'}</span>
          <span>下次执行　{b.next_run ? fmtDateTime(b.next_run) : '未安排'}</span></div>
        <p className="ui-muted">自动备份保存在控制面本地。新副本校验通过后才轮换，手动备份独立保留。密钥请离线保存，丢失后无法恢复。</p>
        {!b.key_ready && <p className="ui-warning break-words">请在控制面执行 <code>aimp backup keygen --output backup.aimp-key</code>，设置环境变量 <code>AIMP_BACKUP_KEY_FILE</code> 指向密钥文件，再重启 Kernel。</p>}
        {b.last_error && <p className="ui-warning break-all">上次运行失败 · {b.last_error}</p>}
      </>}
    </fieldset>}
    {problem && <p role="alert" className="ui-warning break-all">{problem}</p>}
    {message && <p role="status" className="ui-note">{message}</p>}
  </form>;
}
