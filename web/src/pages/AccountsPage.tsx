import React, { useEffect, useRef, useState } from 'react';
import {
  ArrowLeft,
  CheckSquare,
  ChevronRight,
  KeyRound,
  Layers,
  Plus,
  RefreshCw,
  Save,
  Search,
  Sparkles,
  Trash2,
  UserPlus,
  Users,
} from 'lucide-react';
import { apiJson, fmtBytes } from '../api/client';
import { AccountGrantForm, type Grant, newGrant, normalizeGrant } from '../components/AccountGrantForm';
import { TokenDialog } from '../components/TokenDialog';
import { useAimp } from '../context/AimpContext';
import type { GroupTemplate, GroupsDirectory, PermissionGroup } from '../types';

type Account = { id: string; source: 'config' | 'issued' | 'override'; suspended: boolean; grant: Grant };
type Directory = { revision: string; nodes: string[]; accounts: Account[]; groups?: Array<{ id: string; name: string; description: string }> };
type Action = 'create' | 'update' | 'rotate' | 'reset';
const endpoint = '/api/v1/admin/accounts';
const groupsEndpoint = '/api/v1/admin/groups';
const sources = { config: 'TOML 配置', issued: '控制台签发', override: '控制台覆盖 TOML' };

function templateToGrant(tpl: GroupTemplate): Grant {
  return {
    enabled: true,
    allow_execution: tpl.allow_execution,
    group_id: null,
    access: tpl.access,
    limits: tpl.limits,
  };
}

function grantToTemplate(g: Grant): GroupTemplate {
  const norm = normalizeGrant(g);
  return {
    allow_execution: norm.allow_execution,
    access: norm.access,
    limits: norm.limits,
  };
}

export const AccountsPage: React.FC = () => {
  const { auth, overview, nodes, refreshAll } = useAimp();
  const [tab, setTab] = useState<'users' | 'groups'>('users');
  const [directory, setDirectory] = useState<Directory>();
  const [groupsDir, setGroupsDir] = useState<GroupsDirectory>();
  const [selected, setSelected] = useState<Account>();
  const [editing, setEditing] = useState(false);
  const [id, setId] = useState('');
  const [grant, setGrant] = useState<Grant>(newGrant);
  const [query, setQuery] = useState('');
  const [busy, setBusy] = useState(true);
  const [secret, setSecret] = useState('');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');

  // Batch selection state on Supervisor list
  const [selection, setCheckedIds] = useState<string[]>([]);
  const [batchGroupId, setBatchGroupId] = useState('');

  // Group editor state
  const [selectedGroup, setSelectedGroup] = useState<PermissionGroup | null>(null);
  const [groupCreating, setGroupCreating] = useState(false);
  const [groupId, setGroupId] = useState('');
  const [groupName, setGroupName] = useState('');
  const [groupDesc, setGroupDesc] = useState('');
  const [groupGrant, setGroupGrant] = useState<Grant>(newGrant);
  const [syncMembersOnSave, setSyncMembersOnSave] = useState(true);

  const editor = useRef<HTMLFormElement>(null);
  const dirty = tab === 'users' && editing && (!selected || JSON.stringify(grant) !== JSON.stringify(selected.grant));
  const canLeave = () => !dirty || window.confirm('有未保存的更改，确定放弃吗？');

  function select(account?: Account, edit = true) {
    setSelected(account);
    setId(account?.id ?? '');
    setGrant(account?.grant ?? newGrant());
    setEditing(edit);
    setError('');
    setNotice('');
  }

  function selectGroup(grp: PermissionGroup | null, creating = false) {
    setSelectedGroup(grp);
    setGroupCreating(creating);
    setGroupId(grp?.id ?? '');
    setGroupName(grp?.name ?? '');
    setGroupDesc(grp?.description ?? '');
    setGroupGrant(grp ? templateToGrant(grp.template) : newGrant());
    setError('');
    setNotice('');
  }

  async function load(signal?: AbortSignal) {
    setBusy(true);
    setError('');
    try {
      const [data, gData] = await Promise.all([
        apiJson<Directory>(endpoint, { signal }),
        apiJson<GroupsDirectory>(groupsEndpoint, { signal }),
      ]);
      if (signal?.aborted) return;
      setDirectory(data);
      setGroupsDir(gData);
      const match = data.accounts.find(a => a.id === selected?.id);
      select(match ?? data.accounts[0], !!match && editing);
      if (gData.groups.length && !batchGroupId) {
        setBatchGroupId(gData.groups[0].id);
      }
      if (selectedGroup) {
        const gm = gData.groups.find(g => g.id === selectedGroup.id);
        if (gm) selectGroup(gm, false);
      } else if (gData.groups[0] && !groupCreating) {
        selectGroup(gData.groups[0], false);
      }
    } catch (e) {
      if (!signal?.aborted) setError(e instanceof Error ? e.message : '加载失败');
    } finally {
      if (!signal?.aborted) setBusy(false);
    }
  }

  useEffect(() => {
    if (!auth?.protected) {
      setBusy(false);
      return;
    }
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [auth?.protected]);

  useEffect(() => {
    if (!dirty && !secret) return;
    const warn = (e: BeforeUnloadEvent) => { e.preventDefault(); e.returnValue = true; };
    const guardNavigation = (e: MouseEvent) => {
      if (!dirty || e.ctrlKey || e.metaKey || e.shiftKey || !(e.target instanceof Element)) return;
      const link = e.target.closest<HTMLAnchorElement>('a[href^="#/"]');
      if (link && link.hash !== window.location.hash && !window.confirm('有未保存的更改，确定离开吗？')) {
        e.preventDefault();
        e.stopPropagation();
      }
    };
    window.addEventListener('beforeunload', warn);
    document.addEventListener('click', guardNavigation, true);
    return () => {
      window.removeEventListener('beforeunload', warn);
      document.removeEventListener('click', guardNavigation, true);
    };
  }, [dirty, secret]);

  function open(account?: Account) {
    if (!canLeave()) return;
    select(account);
    requestAnimationFrame(() => {
      window.scrollTo(0, 0);
      editor.current?.focus({ preventScroll: true });
    });
  }

  async function submit(action: Action) {
    if (!directory || busy) return;
    const saving = action === 'create' || action === 'update';
    const name = id.trim();
    if (action === 'rotate' && !window.confirm(`重置 ${name} 的令牌？原令牌和现有登录会话将立即失效。`)) return;
    if (action === 'reset' && !window.confirm(`清除 ${name} 的控制台覆盖并恢复 TOML 配置？账号将重新启用。`)) return;
    if (saving && !grant.enabled && selected?.grant.enabled && !window.confirm(`确定停用 ${name} 并暂停派发新任务吗？`)) return;
    if (saving && grant.enabled && grant.access.nodes?.length === 0 && !window.confirm('未分配节点，该账号无法提交任务。仍然保存吗？')) return;
    setBusy(true);
    setEditing(true);
    setError('');
    setNotice('');
    try {
      const { token, ...data } = await apiJson<Directory & { token?: string }>(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ action, revision: directory.revision, id: name, grant: saving ? normalizeGrant(grant) : undefined }),
      });
      setDirectory(data);
      setGroupsDir(prev => (prev ? { ...prev, revision: data.revision } : prev));
      select(data.accounts.find(a => a.id === name));
      setQuery('');
      setNotice(`${name} 的设置已生效`);
      setSecret(token ?? '');
      void refreshAll();
    } catch (e) {
      setError(e instanceof Error ? e.message : '保存失败，请重试');
    } finally {
      setBusy(false);
    }
  }

  async function submitGroupAction(payload: Record<string, unknown>, okMsg: string) {
    if (!directory || busy) return;
    setBusy(true);
    setError('');
    setNotice('');
    try {
      const res = await apiJson<GroupsDirectory & { directory?: Directory; affected_users?: string[] }>(groupsEndpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ ...payload, revision: directory.revision }),
      });
      setGroupsDir(res);
      if (res.directory) {
        setDirectory(res.directory);
        if (selected) {
          const updated = res.directory.accounts.find(a => a.id === selected.id);
          if (updated) select(updated, editing);
        }
      } else {
        setDirectory(prev => (prev ? { ...prev, revision: res.revision } : prev));
      }
      if (typeof payload.id === 'string' && payload.action !== 'delete') {
        const found = res.groups.find(g => g.id === payload.id);
        if (found) selectGroup(found, false);
      } else if (payload.action === 'delete') {
        selectGroup(res.groups[0] ?? null, false);
      }
      if (res.groups.length && !res.groups.some(g => g.id === batchGroupId)) {
        setBatchGroupId(res.groups[0].id);
      }
      setNotice(okMsg);
      void refreshAll();
    } catch (e) {
      setError(e instanceof Error ? e.message : '用户组操作失败');
    } finally {
      setBusy(false);
    }
  }

  const accounts = directory?.accounts ?? [];
  const groups = groupsDir?.groups ?? [];
  const rows = accounts.filter(a => a.id.toLowerCase().includes(query.trim().toLowerCase()));
  const selectable = rows.filter(a => !a.suspended).map(a => a.id);
  const checkedIds = selectable.filter(id => selection.includes(id));
  const allChecked = selectable.length > 0 && checkedIds.length === selectable.length;
  const quotas = new Map(overview?.account_quotas?.map(q => [q.user_id, q]));
  const usage = selected && quotas.get(selected.id);
  const toggleCheck = (uid: string) =>
    setCheckedIds(prev => (prev.includes(uid) ? prev.filter(x => x !== uid) : [...prev, uid]));

  const reload = (
    <button
      type="button"
      disabled={busy}
      className="ui-icon"
      title="重新加载用户与模板"
      aria-label="重新加载用户与模板"
      onClick={() => { if (canLeave()) void load(); }}
    >
      <RefreshCw className={busy ? 'animate-spin' : ''} />
    </button>
  );

  const failure = error && (
    <div role="alert" className="ui-warning flex items-center justify-between gap-2 break-words">
      <span className="min-w-0">{error}</span>
      {reload}
    </div>
  );

  if (!auth?.protected) {
    return (
      <div className="ui-panel space-y-4 p-7">
        <h2 className="flex items-center gap-2 text-lg font-semibold">
          <Users className="size-5 text-blue-600" />
          启用多用户与用户组管理
        </h2>
        <p className="text-sm text-slate-600 dark:text-slate-300">
          当前 Kernel 运行在无鉴权开放模式（仅本机回环）。为防止未授权创建 Supervisor 或修改权限模板，请先在 <code>aimp.toml</code> 的 <code>[kernel]</code> 段配置 <code>admin_password</code>（或设置环境变量 <code>AIMP_ADMIN_PASSWORD</code>）并重启 Kernel。
        </p>
        <pre className="overflow-x-auto rounded-xl bg-slate-950 p-4 font-mono text-xs text-slate-100">{`[kernel]\nbind = "0.0.0.0:7070"\nws_bind = "0.0.0.0:7071"   # 可选：Web 端口与 WS 端口分离\nadmin_password = "your-strong-password"`}</pre>
      </div>
    );
  }

  if (!directory) return failure || <p role="status" className="ui-muted">正在加载用户与节点…</p>;

  return (
    <div className="space-y-5">
      {/* Top Mode Switcher */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-slate-200 bg-white px-4 py-3 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="inline-flex rounded-xl bg-slate-100 p-1 dark:bg-slate-950">
          <button
            type="button"
            onClick={() => { if (canLeave()) setTab('users'); }}
            className={`inline-flex items-center gap-2 rounded-lg px-4 py-2 text-sm font-semibold transition ${
              tab === 'users'
                ? 'bg-white text-blue-700 shadow-xs dark:bg-slate-800 dark:text-blue-300'
                : 'text-slate-600 dark:text-slate-400'
            }`}
          >
            <Users className="size-4" />
            Supervisor 账号 ({accounts.length})
          </button>
          <button
            type="button"
            onClick={() => { if (canLeave()) setTab('groups'); }}
            className={`inline-flex items-center gap-2 rounded-lg px-4 py-2 text-sm font-semibold transition ${
              tab === 'groups'
                ? 'bg-white text-blue-700 shadow-xs dark:bg-slate-800 dark:text-blue-300'
                : 'text-slate-600 dark:text-slate-400'
            }`}
          >
            <Layers className="size-4" />
            用户组与权限模板 ({groups.length})
          </button>
        </div>
        <div className="flex items-center gap-2 text-xs text-slate-500">
          {notice && <span className="rounded-lg bg-emerald-50 px-2.5 py-1 font-medium text-emerald-700 dark:bg-emerald-500/15 dark:text-emerald-300">{notice}</span>}
          {reload}
        </div>
      </div>

      {tab === 'users' ? (
        <div className="grid items-start gap-6 lg:grid-cols-[minmax(17rem,0.9fr)_minmax(0,2fr)]">
          <section className={`ui-panel lg:sticky lg:top-28 ${editing ? 'hidden lg:block' : ''}`}>
            <div className="space-y-4 p-5">
              <div className="flex items-center justify-between">
                <h2 className="flex items-center gap-2 text-lg font-semibold"><Users className="size-5" />Supervisor</h2>
                {accounts.length > 0 && (
                  <button
                    type="button"
                    className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-slate-200 px-3 text-sm font-medium hover:bg-slate-50 disabled:opacity-50 dark:border-slate-700 dark:hover:bg-slate-800"
                    disabled={busy || !selectable.length}
                    onClick={() => setCheckedIds(allChecked ? [] : selectable)}
                  >
                    <CheckSquare className="size-3.5" />
                    {allChecked ? '取消全选' : '全选'}
                  </button>
                )}
              </div>
              <p className="ui-muted tabular-nums">
                {accounts.length} 个用户 · {accounts.filter(a => a.grant.enabled).length} 个启用 · {directory.nodes.length} 个独立节点
                {rows.some(a => a.suspended) && <span className="block text-amber-700 dark:text-amber-300">待复核账号需单独确认权限，批量操作会跳过这些账号。</span>}
              </p>
              <button type="button" disabled={busy} className="ui-primary w-full" onClick={() => open()}>
                <UserPlus className="size-5" />新建用户
              </button>

              {/* Batch toolbar when users are checked */}
              {checkedIds.length > 0 && (
                <div className="space-y-2.5 rounded-xl border border-blue-200 bg-blue-50/70 p-3 dark:border-blue-500/30 dark:bg-blue-500/10">
                  <div className="flex items-center justify-between text-xs font-semibold text-blue-800 dark:text-blue-200">
                    <span>已勾选 {checkedIds.length} 个 Supervisor</span>
                    <button type="button" className="underline" onClick={() => setCheckedIds([])}>清空</button>
                  </div>
                  {groups.length > 0 ? (
                    <div className="flex gap-2">
                      <select
                        className="ui-input h-9 flex-1 py-1 text-xs"
                        value={batchGroupId}
                        onChange={e => setBatchGroupId(e.target.value)}
                      >
                        {groups.map(g => (
                          <option key={g.id} value={g.id}>{g.name} ({g.id})</option>
                        ))}
                      </select>
                      <button
                        type="button"
                        disabled={busy || !batchGroupId}
                        className="rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-50"
                        onClick={() => {
                          if (!window.confirm(`确定将权限模板「${batchGroupId}」批量套用到选中的 ${checkedIds.length} 个用户？这些用户的旧会话将立即失效。`)) return;
                          void submitGroupAction(
                            { action: 'apply', id: batchGroupId, user_ids: checkedIds, assign_group: true },
                            `已将模板 ${batchGroupId} 批量应用到 ${checkedIds.length} 个用户`
                          );
                        }}
                      >
                        批量套用模板
                      </button>
                    </div>
                  ) : (
                    <p className="text-xs text-slate-600 dark:text-slate-300">先在「用户组与权限模板」创建模板后即可一键批量下发。</p>
                  )}
                  <div className="flex gap-2">
                    <button
                      type="button"
                      disabled={busy}
                      className="flex-1 rounded-lg border border-emerald-300 bg-white px-2.5 py-1.5 text-xs font-semibold text-emerald-700 hover:bg-emerald-50 dark:border-emerald-500/40 dark:bg-slate-900 dark:text-emerald-300"
                      onClick={() => void submitGroupAction(
                        { action: 'batch_status', user_ids: checkedIds, enabled: true },
                        `已批量启用 ${checkedIds.length} 个账号`
                      )}
                    >
                      批量启用
                    </button>
                    <button
                      type="button"
                      disabled={busy}
                      className="flex-1 rounded-lg border border-amber-300 bg-white px-2.5 py-1.5 text-xs font-semibold text-amber-700 hover:bg-amber-50 dark:border-amber-500/40 dark:bg-slate-900 dark:text-amber-300"
                      onClick={() => {
                        if (!window.confirm(`确定批量停用选中的 ${checkedIds.length} 个账号？`)) return;
                        void submitGroupAction(
                          { action: 'batch_status', user_ids: checkedIds, enabled: false },
                          `已批量停用 ${checkedIds.length} 个账号`
                        );
                      }}
                    >
                      批量停用
                    </button>
                  </div>
                </div>
              )}

              {accounts.length > 0 && (
                <div className="relative">
                  <Search className="pointer-events-none absolute top-4 left-3 size-4 text-slate-500" />
                  <input type="search" className="ui-input pl-10" value={query} onChange={e => setQuery(e.target.value)} aria-label="搜索用户 ID" placeholder="搜索用户 ID" />
                </div>
              )}
              {!editing && failure}
            </div>
            <div className="divide-y divide-slate-100 overflow-y-auto border-t border-slate-200 lg:max-h-[max(14rem,calc(100dvh-26rem))] dark:divide-slate-800 dark:border-slate-800">
              {rows.map(account => {
                const row = quotas.get(account.id);
                const active = selected?.id === account.id;
                const checked = checkedIds.includes(account.id);
                return (
                  <div
                    key={account.id}
                    className={`flex items-center gap-2 border-l-4 px-3 py-3 transition-colors ${
                      active ? 'border-blue-600 bg-blue-50 dark:bg-blue-500/10' : 'border-transparent hover:bg-slate-50 dark:hover:bg-slate-800'
                    }`}
                  >
                    <label className="grid size-11 shrink-0 place-items-center rounded-lg hover:bg-slate-100 dark:hover:bg-slate-700"
                      title={account.suspended ? '请先单独复核权限' : '加入批量操作'}>
                      <input
                        type="checkbox"
                        aria-label={`选择 ${account.id}`}
                        disabled={busy || account.suspended}
                        checked={checked}
                        onChange={() => toggleCheck(account.id)}
                        className="size-5 accent-blue-600 disabled:opacity-40"
                      />
                    </label>
                    <button
                      type="button"
                      disabled={busy}
                      aria-current={active}
                      className="flex min-w-0 flex-1 items-center gap-2 py-1 text-left"
                      onClick={() => open(account)}
                    >
                      <span className="min-w-0 flex-1 space-y-1.5">
                        <span className="flex items-center gap-1.5">
                          <span className="truncate font-mono font-semibold" title={account.id}>{account.id}</span>
                          {account.grant.group_id && (
                            <span className="shrink-0 rounded bg-blue-100 px-1.5 py-0.5 text-[10px] font-medium text-blue-700 dark:bg-blue-500/20 dark:text-blue-300">
                              {account.grant.group_id}
                            </span>
                          )}
                        </span>
                        <span className="flex flex-wrap items-center gap-2 text-xs tabular-nums text-slate-600 dark:text-slate-400">
                          <span className={account.grant.enabled ? 'text-emerald-700 dark:text-emerald-400' : 'text-amber-700 dark:text-amber-400'}>
                            {account.suspended ? '待复核' : account.grant.enabled ? '启用' : '停用'}
                          </span>
                          <span>P{account.grant.limits.priority ?? 0}</span>
                          {(account.grant.limits.reserved_slots ?? 0) > 0 && (
                            <span className="text-emerald-700 dark:text-emerald-400">预留 {account.grant.limits.reserved_slots} 槽</span>
                          )}
                          {row && `${row.active} 运行 · ${row.queued} 等待`}
                        </span>
                      </span>
                      <ChevronRight className="size-4 shrink-0 text-slate-500" />
                    </button>
                  </div>
                );
              })}
              {!rows.length && <p className="ui-muted p-5">{accounts.length ? '没有匹配的用户' : '创建首个用户后，可单独分配节点和资源配额。'}</p>}
            </div>
          </section>

          {selected || editing ? (
            <form
              ref={editor}
              tabIndex={-1}
              className={`ui-panel min-w-0 outline-none ${editing ? '' : 'hidden lg:block'}`}
              onSubmit={e => { e.preventDefault(); void submit(selected ? 'update' : 'create'); }}
              onChange={() => setNotice('')}
            >
              <fieldset disabled={busy} className="min-w-0 divide-y divide-slate-200 px-5 sm:px-7 dark:divide-slate-800 [&>section]:py-6">
                <section className="space-y-5">
                  <button type="button" className="ui-btn lg:hidden" onClick={() => { if (canLeave()) { select(selected, false); window.scrollTo(0, 0); } }}>
                    <ArrowLeft className="size-4" />返回用户列表
                  </button>
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <h2 className="min-w-0 text-xl font-semibold break-all">{selected?.id ?? '新建 Supervisor'}</h2>
                    {selected && <span className="ui-muted">{sources[selected.source]}</span>}
                  </div>
                  {!selected && (
                    <label className="ui-label">
                      <span>用户 ID</span>
                      <input
                        className="ui-input font-mono"
                        required
                        maxLength={64}
                        autoComplete="off"
                        spellCheck={false}
                        pattern="[A-Za-z0-9_.\-]+"
                        title="请使用英文字母、数字、点、横线或下划线"
                        placeholder="例如 codex-mac"
                        value={id}
                        onChange={e => setId(e.target.value)}
                      />
                      <span className="ui-muted">创建后 ID 固定。每个 Supervisor 使用自己的访问令牌。</span>
                    </label>
                  )}
                  {selected?.suspended && <p className="ui-warning">配置或节点凭据发生变化。请复核权限后重新启用，或恢复原始配置。</p>}
                  {usage && (
                    <dl className="grid grid-cols-2 gap-4 rounded-xl bg-slate-50 p-4 tabular-nums xl:grid-cols-5 dark:bg-slate-950">
                      {[
                        ['运行 / 排队', `${usage.active} / ${usage.queued}`],
                        ['优先级 / 预留', `P${usage.priority ?? 0} · ${usage.reserved_slots ?? 0} 槽`],
                        ['本月 Token', usage.tokens.toLocaleString()],
                        ['本月估算费用', `$${usage.estimated_cost_usd.toFixed(4)}`],
                        ['NAS 独立空间', `${fmtBytes(usage.storage_used_bytes ?? usage.output_bytes)} / ${usage.storage_limit_bytes != null ? fmtBytes(usage.storage_limit_bytes) : '∞'}`],
                      ].map(([title, value]) => (
                        <div key={title}>
                          <dt className="ui-muted">{title}</dt>
                          <dd className="mt-1 text-sm font-semibold break-all">{value}</dd>
                        </div>
                      ))}
                    </dl>
                  )}
                  {selected && (
                    <div className="flex flex-wrap items-center gap-3">
                      {selected.source === 'issued' ? (
                        <button type="button" className="ui-btn" disabled={dirty} onClick={() => void submit('rotate')}>
                          <KeyRound className="size-4" />重置令牌
                        </button>
                      ) : <p className="ui-muted">登录口令由环境变量提供。保存权限会覆盖 TOML 中该用户的设置。</p>}
                      {selected.source === 'override' && (
                        <button type="button" disabled={dirty} className="ui-btn" onClick={() => void submit('reset')}>恢复 TOML 配置</button>
                      )}
                    </div>
                  )}
                  <div className="grid grid-cols-2 gap-2 sm:grid-cols-4" role="group" aria-label="快速定位">
                    {[['permissions', '账号权限'], ['nodes', '分配节点'], ['models', '运行环境'], ['limits', '配额与预留']].map(([part, label]) => (
                      <button
                        key={part}
                        type="button"
                        className="ui-btn px-2"
                        onClick={() => {
                          const target = editor.current?.querySelector<HTMLElement>(`[data-section="${part}"]`);
                          target?.focus({ preventScroll: true });
                          target?.scrollIntoView({ block: 'start' });
                        }}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                </section>
                <AccountGrantForm
                  grant={grant}
                  setGrant={value => { setEditing(true); setGrant(value); }}
                  available={directory.nodes}
                  nodes={nodes}
                  groups={groups.map(g => ({ id: g.id, name: g.name }))}
                />
              </fieldset>
              <div className="sticky bottom-0 z-10 space-y-3 rounded-b-xl border-t border-slate-200 bg-white p-4 sm:px-7 dark:border-slate-800 dark:bg-slate-900">
                {editing && failure}
                <div className="flex flex-wrap items-center justify-between gap-3">
                  <span role="status" className="ui-muted min-w-0 break-all">
                    {busy ? '正在处理…' : notice || (selected ? (dirty ? '保存后该用户需重新登录' : '当前设置已生效') : '创建时签发访问令牌')}
                  </span>
                  <div className="flex flex-wrap gap-2">
                    {dirty && (
                      <button type="button" className="ui-btn" disabled={busy} onClick={() => {
                        if (canLeave()) select(selected ?? accounts[0], !!selected);
                      }}>取消</button>
                    )}
                    <button type="submit" className="ui-primary" disabled={busy || !dirty}>
                      <Save className="size-4" />{selected ? '保存更改' : '创建用户'}
                    </button>
                  </div>
                </div>
              </div>
            </form>
          ) : (
            <div className="ui-panel hidden p-8 lg:block">
              <h2 className="text-lg font-semibold">接入第一个 Supervisor</h2>
              <p className="ui-muted mt-3">从左侧新建用户，或先在「用户组与权限模板」定义标准权限包后批量下发。</p>
            </div>
          )}
        </div>
      ) : (
        /* User Groups & Permission Templates Tab */
        <div className="grid items-start gap-6 lg:grid-cols-[minmax(17rem,0.9fr)_minmax(0,2fr)]">
          <section className="ui-panel space-y-4 p-5">
            <div className="flex items-center justify-between">
              <h2 className="flex items-center gap-2 text-lg font-semibold"><Layers className="size-5 text-blue-600" />权限模板组</h2>
              <button
                type="button"
                className="inline-flex items-center gap-1 rounded-xl bg-blue-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-blue-700"
                onClick={() => selectGroup(null, true)}
              >
                <Plus className="size-3.5" />新建模板
              </button>
            </div>

            {groupsDir?.builtin_presets && groupsDir.builtin_presets.length > 0 && (
              <div className="space-y-2 rounded-xl bg-slate-50 p-3 dark:bg-slate-950">
                <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-600 dark:text-slate-300">
                  <Sparkles className="size-3.5 text-amber-500" />一键套用推荐预设
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {groupsDir.builtin_presets.map(preset => (
                    <button
                      key={preset.id}
                      type="button"
                      className="rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs font-medium hover:border-blue-400 hover:text-blue-600 dark:border-slate-700 dark:bg-slate-900"
                      onClick={() => {
                        setSelectedGroup(null);
                        setGroupCreating(true);
                        setGroupId(preset.id);
                        setGroupName(preset.name);
                        setGroupDesc(preset.description);
                        setGroupGrant(templateToGrant(preset.template));
                      }}
                    >
                      {preset.name}
                    </button>
                  ))}
                </div>
              </div>
            )}

            <div className="divide-y divide-slate-100 border-t border-slate-200 dark:divide-slate-800 dark:border-slate-800">
              {groups.map(g => {
                const active = !groupCreating && selectedGroup?.id === g.id;
                return (
                  <button
                    key={g.id}
                    type="button"
                    className={`flex w-full items-center justify-between gap-2 border-l-4 px-3 py-3.5 text-left transition ${
                      active ? 'border-blue-600 bg-blue-50 dark:bg-blue-500/10' : 'border-transparent hover:bg-slate-50 dark:hover:bg-slate-800'
                    }`}
                    onClick={() => selectGroup(g, false)}
                  >
                    <div className="min-w-0 flex-1">
                      <div className="truncate font-semibold">{g.name}</div>
                      <div className="mt-0.5 flex flex-wrap items-center gap-2 font-mono text-xs text-slate-500">
                        <span>{g.id}</span>
                        <span>· {g.member_count} 成员</span>
                        <span>· P{g.template.limits.priority ?? 0}</span>
                        {(g.template.limits.reserved_slots ?? 0) > 0 && <span>· 预留 {g.template.limits.reserved_slots} 槽</span>}
                      </div>
                    </div>
                    <ChevronRight className="size-4 shrink-0 text-slate-400" />
                  </button>
                );
              })}
              {!groups.length && (
                <p className="ui-muted py-5 text-xs">暂无自定义用户组。点击上方推荐预设或「新建模板」开始批量治理。</p>
              )}
            </div>
          </section>

          {groupCreating || selectedGroup ? (
            <form
              className="ui-panel min-w-0"
              onSubmit={e => {
                e.preventDefault();
                if (groupCreating) {
                  void submitGroupAction(
                    {
                      action: 'create',
                      id: groupId.trim(),
                      name: groupName.trim(),
                      description: groupDesc.trim(),
                      template: grantToTemplate(groupGrant),
                    },
                    `已创建权限模板组 ${groupId.trim()}`
                  );
                } else if (selectedGroup) {
                  void submitGroupAction(
                    {
                      action: 'update',
                      id: selectedGroup.id,
                      name: groupName.trim(),
                      description: groupDesc.trim(),
                      sync_members: syncMembersOnSave,
                      template: grantToTemplate(groupGrant),
                    },
                    syncMembersOnSave
                      ? `已更新模板 ${selectedGroup.id} 并同步至全部 ${selectedGroup.member_count} 个成员`
                      : `已保存模板 ${selectedGroup.id}`
                  );
                }
              }}
            >
              <fieldset disabled={busy} className="min-w-0 divide-y divide-slate-200 px-5 sm:px-7 dark:divide-slate-800 [&>section]:py-6">
                <section className="space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <h2 className="text-xl font-semibold">
                      {groupCreating ? '新建权限模板组' : `${selectedGroup?.name} (${selectedGroup?.id})`}
                    </h2>
                    {!groupCreating && selectedGroup && (
                      <div className="flex flex-wrap gap-2">
                        {selectedGroup.member_count > 0 && (
                          <button
                            type="button"
                            className="ui-btn text-xs"
                            onClick={() => void submitGroupAction(
                              { action: 'apply', id: selectedGroup.id, user_ids: [], assign_group: true },
                              `已强制同步模板到组内全部 ${selectedGroup.member_count} 个成员`
                            )}
                          >
                            重新同步全部成员 ({selectedGroup.member_count})
                          </button>
                        )}
                        <button
                          type="button"
                          className="inline-flex items-center gap-1 rounded-xl border border-red-200 px-3 py-1.5 text-xs font-semibold text-red-700 hover:bg-red-50 dark:border-red-500/30 dark:text-red-300"
                          onClick={() => {
                            if (!window.confirm(`确定删除用户组 ${selectedGroup.id}？组内成员将保留当前权限但不再关联此组。`)) return;
                            void submitGroupAction({ action: 'delete', id: selectedGroup.id }, `已删除用户组 ${selectedGroup.id}`);
                          }}
                        >
                          <Trash2 className="size-3.5" />删除组
                        </button>
                      </div>
                    )}
                  </div>

                  <div className="grid gap-4 sm:grid-cols-2">
                    <label className="ui-label">
                      <span>用户组 ID</span>
                      <input
                        className="ui-input font-mono"
                        required
                        disabled={!groupCreating}
                        pattern="[A-Za-z0-9_.\-]+"
                        placeholder="例如 core-priority"
                        value={groupId}
                        onChange={e => setGroupId(e.target.value)}
                      />
                    </label>
                    <label className="ui-label">
                      <span>显示名称</span>
                      <input
                        className="ui-input"
                        required
                        maxLength={64}
                        placeholder="例如 核心主力组"
                        value={groupName}
                        onChange={e => setGroupName(e.target.value)}
                      />
                    </label>
                  </div>
                  <label className="ui-label">
                    <span>模板说明</span>
                    <input
                      className="ui-input"
                      placeholder="描述该组的适用团队、算力预留与存储策略"
                      value={groupDesc}
                      onChange={e => setGroupDesc(e.target.value)}
                    />
                  </label>

                  {!groupCreating && selectedGroup && (
                    <div className="space-y-2 rounded-xl bg-slate-50 p-3.5 text-xs dark:bg-slate-950">
                      <div className="font-semibold text-slate-700 dark:text-slate-200">
                        当前组成员 ({selectedGroup.member_count})
                      </div>
                      <div className="flex flex-wrap gap-1.5">
                        {selectedGroup.members.length ? selectedGroup.members.map(m => (
                          <span key={m} className="rounded-md bg-blue-100 px-2 py-0.5 font-mono text-blue-800 dark:bg-blue-500/20 dark:text-blue-200">{m}</span>
                        )) : <span className="text-slate-500">暂无成员（可在「Supervisor 账号」勾选多个用户后一键批量套用此模板）</span>}
                      </div>
                      <label className="mt-2 inline-flex items-center gap-2 font-medium text-slate-700 dark:text-slate-300">
                        <input
                          type="checkbox"
                          checked={syncMembersOnSave}
                          onChange={e => setSyncMembersOnSave(e.target.checked)}
                          className="size-4 accent-blue-600"
                        />
                        保存模板修改时，立即批量同步到全部组成员
                      </label>
                    </div>
                  )}
                </section>

                <AccountGrantForm
                  grant={groupGrant}
                  setGrant={setGroupGrant}
                  available={directory.nodes}
                  nodes={nodes}
                  hideEnabled
                />
              </fieldset>
              <div className="sticky bottom-0 z-10 space-y-3 rounded-b-xl border-t border-slate-200 bg-white p-4 sm:px-7 dark:border-slate-800 dark:bg-slate-900">
                {failure}
                <div className="flex items-center justify-between gap-3">
                  <span className="ui-muted text-xs">模板修改会完整写入 SHA-256 审计链</span>
                  <button type="submit" className="ui-primary" disabled={busy}>
                    <Save className="size-4" />{groupCreating ? '创建模板组' : '保存模板'}
                  </button>
                </div>
              </div>
            </form>
          ) : (
            <div className="ui-panel p-8">
              <h2 className="text-lg font-semibold">创建第一个权限模板组</h2>
              <p className="ui-muted mt-2">
                将节点权限、运行环境、调度优先级、槽位预留与 NAS 空间配额打包为标准模板，后续可勾选多个 Supervisor 一键批量下发。
              </p>
            </div>
          )}
        </div>
      )}

      {secret && <TokenDialog id={id} token={secret} dismiss={() => setSecret('')} />}
    </div>
  );
};
