import React from 'react';
import {
  Activity,
  Bell,
  Boxes,
  Cpu,
  Database,
  FolderArchive,
  LayoutDashboard,
  ListChecks,
  LogOut,
  Moon,
  Pause,
  Play,
  RefreshCw,
  ScrollText,
  ShieldCheck,
  Sun,
  Wallet,
} from 'lucide-react';
import { NavLink, Outlet, useLocation } from 'react-router-dom';
import { useAimp } from '../context/AimpContext';
import { ProcessDrawer } from './ProcessDrawer';
import { TaskPickerPopover } from './TaskPickerPopover';

interface NavItem {
  to: string;
  label: string;
  icon: React.FC<{ className?: string }>;
  badge?: number;
}

export const Layout: React.FC = () => {
  const {
    overview,
    approvals,
    balances,
    auth,
    logout,
    connected,
    lastSync,
    polling,
    setPolling,
    refreshAll,
    refreshConfigAndBalances,
    dark,
    toggleDark,
  } = useAimp();
  const location = useLocation();
  const supervisor = auth?.role === 'supervisor';

  const quota = supervisor ? overview?.account_quotas?.[0] : undefined;
  const pausedCount = overview?.paused_quota_processes || 0;
  const primaryNav: NavItem[] = [
    { to: '/overview', label: '团队指挥', icon: LayoutDashboard, badge: approvals.length || undefined },
    { to: '/tasks', label: '任务中心', icon: ListChecks, badge: pausedCount || undefined },
    { to: '/artifacts', label: '产物中心', icon: FolderArchive },
  ];
  const infraNav: NavItem[] = [
    { to: '/models', label: '模型管理', icon: Cpu },
    { to: '/cluster', label: supervisor ? '计算节点' : '节点与压测', icon: Boxes, badge: overview?.nodes_online },
    { to: '/automation', label: '定时与通知', icon: Bell },
    { to: '/storage', label: '存储与体检', icon: Database },
    { to: '/audit', label: '日志与审计', icon: ScrollText },
  ];

  const primaryBalance = balances.find((b) => b.total_balance != null);
  const balanceText = primaryBalance
    ? `${primaryBalance.provider_label} ${primaryBalance.currency === 'CNY' ? '¥' : '$'}${Number(primaryBalance.total_balance).toFixed(2)}`
    : null;

  const pageTitleMap: Record<string, string> = {
    '/overview': '团队指挥',
    '/tasks': '任务中心',
    '/artifacts': '产物中心',
    '/models': '模型管理中心',
    '/cluster': supervisor ? '计算节点' : '计算节点与隔离压测',
    '/automation': '7×24 定时自治与通知',
    '/storage': '对象存储与系统体检',
    '/audit': '实时日志与 SHA-256 审计',
  };
  const pageTitle = pageTitleMap[location.pathname] || 'AIMP 工作台';

  return (
    <div className="flex min-h-screen bg-slate-50 text-slate-900 dark:bg-slate-950 dark:text-slate-100">
      {/* Left Sidebar */}
      <aside className="sticky top-0 flex h-screen w-56 shrink-0 flex-col border-r border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
        <div className="flex h-14 items-center gap-2.5 border-b border-slate-200 px-4 dark:border-slate-800">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-blue-600 text-white shadow-xs">
            <Activity className="h-4 w-4" />
          </div>
          <div className="min-w-0">
            <div className="truncate text-sm font-bold tracking-tight">AIMP OS</div>
            <div className="truncate font-mono text-[10px] text-slate-500">
              {overview?.storage_backend || 'connecting...'}
            </div>
          </div>
        </div>

        <nav className="flex-1 space-y-5 overflow-y-auto px-3 py-4">
          <div>
            <div className="mb-1.5 px-2.5 text-[10.5px] font-bold tracking-wider text-slate-400 uppercase">
              工作台
            </div>
            <div className="space-y-0.5">
              {primaryNav.map((item) => {
                const Icon = item.icon;
                return (
                  <NavLink
                    key={item.to}
                    to={item.to}
                    className={({ isActive }) =>
                      `flex items-center justify-between rounded-xl px-2.5 py-2 text-xs font-semibold transition ${
                        isActive
                          ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/15 dark:text-blue-300'
                          : 'text-slate-600 hover:bg-slate-100 hover:text-slate-900 dark:text-slate-400 dark:hover:bg-slate-800 dark:hover:text-slate-100'
                      }`
                    }
                  >
                    <span className="flex items-center gap-2.5">
                      <Icon className="h-4 w-4" />
                      {item.label}
                    </span>
                    {item.badge != null && item.badge > 0 && (
                      <span className="rounded-full bg-amber-100 px-1.5 py-0.5 font-mono text-[10px] font-bold text-amber-700 dark:bg-amber-500/20 dark:text-amber-300">
                        {item.badge}
                      </span>
                    )}
                  </NavLink>
                );
              })}
            </div>
          </div>

          <div>
            <div className="mb-1.5 px-2.5 text-[10.5px] font-bold tracking-wider text-slate-400 uppercase">
              集群与治理
            </div>
            <div className="space-y-0.5">
              {infraNav.filter((item) => !supervisor || ['/cluster', '/audit'].includes(item.to)).map((item) => {
                const Icon = item.icon;
                return (
                  <NavLink
                    key={item.to}
                    to={item.to}
                    className={({ isActive }) =>
                      `flex items-center justify-between rounded-xl px-2.5 py-2 text-xs font-semibold transition ${
                        isActive
                          ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/15 dark:text-blue-300'
                          : 'text-slate-600 hover:bg-slate-100 hover:text-slate-900 dark:text-slate-400 dark:hover:bg-slate-800 dark:hover:text-slate-100'
                      }`
                    }
                  >
                    <span className="flex items-center gap-2.5">
                      <Icon className="h-4 w-4" />
                      {item.label}
                    </span>
                    {item.badge != null && item.badge > 0 && (
                      <span className="rounded-full bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] font-bold text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                        {item.badge}
                      </span>
                    )}
                  </NavLink>
                );
              })}
            </div>
          </div>
        </nav>

        <div className="border-t border-slate-200 p-3 dark:border-slate-800">
          {supervisor && (
            <div className="mb-1 truncate px-2 font-mono text-xs font-semibold" title={auth.user_id || ''}>
              {auth.user_id}
            </div>
          )}
          <div className="flex items-center justify-between rounded-xl bg-slate-50 px-2.5 py-2 text-[11px] dark:bg-slate-950">
            <span className="flex items-center gap-1.5 text-slate-600 dark:text-slate-300">
              <ShieldCheck
                className={`h-3.5 w-3.5 ${overview?.audit_verified === false ? 'text-red-500' : 'text-emerald-500'}`}
              />
              <span id="rbacRoleText" className="font-semibold">
                {auth?.protected
                  ? supervisor ? 'Supervisor' : auth.can_write
                    ? 'RBAC 管理员'
                    : '只读观察者'
                  : '开放模式'}
              </span>
            </span>
            {auth?.protected && (
              <button
                id="logoutBtn"
                type="button"
                onClick={logout}
                title="退出登录"
                className="inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] font-semibold text-slate-500 hover:bg-slate-200 hover:text-red-600 dark:hover:bg-slate-800"
              >
                <LogOut className="h-3 w-3" />
                退出
              </button>
            )}
          </div>
        </div>
      </aside>

      {/* Main Content Shell */}
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="sticky top-0 z-30 flex h-14 items-center justify-between gap-4 border-b border-slate-200 bg-white/90 px-6 backdrop-blur-md dark:border-slate-800 dark:bg-slate-900/90">
          <div className="flex min-w-0 items-center gap-3">
            <h1 className="truncate text-sm font-bold text-slate-900 dark:text-slate-100">{pageTitle}</h1>
            {location.pathname === '/overview' && <TaskPickerPopover />}
          </div>

          <div className="flex items-center gap-2">
            {quota && (
              <NavLink
                to="/cluster"
                title="查看账号用量和调度限制"
                className={`whitespace-nowrap rounded-lg px-2 py-1 text-xs font-medium ${
                  quota.blocked_by
                    ? 'bg-amber-50 text-amber-800 dark:bg-amber-500/15 dark:text-amber-300'
                    : 'bg-slate-100 text-slate-600 dark:bg-slate-800 dark:text-slate-300'
                }`}
              >
                {quota.blocked_by && quota.blocked_by !== 'max_concurrent'
                  ? '配额已满'
                  : `并发 ${quota.active} / ${quota.limits.max_concurrent ?? '∞'}`}
                {quota.queued > 0 && ` · 等待 ${quota.queued}`}
              </NavLink>
            )}
            {balanceText && (
              <button
                type="button"
                onClick={() => refreshConfigAndBalances(true)}
                title="点击刷新上游账户余额"
                className="hidden items-center gap-1.5 rounded-full border border-emerald-200 bg-emerald-50 px-2.5 py-1 font-mono text-[11px] font-semibold text-emerald-700 hover:bg-emerald-100 sm:inline-flex dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-300"
              >
                <Wallet className="h-3 w-3" />
                {balanceText}
              </button>
            )}
            <span className="inline-flex items-center gap-1.5 rounded-full border border-slate-200 bg-slate-50 px-2.5 py-1 font-mono text-[11px] text-slate-600 dark:border-slate-700 dark:bg-slate-800 dark:text-slate-300">
              <span className={`h-2 w-2 rounded-full ${connected ? 'bg-emerald-500' : 'bg-red-500'}`} />
              {connected ? `已连接 · ${lastSync}` : '连接中断'}
            </span>
            <button
              type="button"
              onClick={() => setPolling(!polling)}
              title={polling ? '暂停自动刷新' : '恢复自动刷新'}
              className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
            >
              {polling ? <Pause className="h-3.5 w-3.5" /> : <Play className="h-3.5 w-3.5" />}
            </button>
            <button
              type="button"
              onClick={() => {
                refreshAll();
                refreshConfigAndBalances(false);
              }}
              title="立即刷新"
              className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
            >
              <RefreshCw className="h-3.5 w-3.5" />
            </button>
            <button
              type="button"
              onClick={toggleDark}
              title="切换浅色 / 深色主题"
              className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
            >
              {dark ? <Sun className="h-3.5 w-3.5" /> : <Moon className="h-3.5 w-3.5" />}
            </button>
          </div>
        </header>

        <main className="mx-auto w-full max-w-[1440px] flex-1 p-6">
          <Outlet />
        </main>
      </div>

      <ProcessDrawer />
    </div>
  );
};
