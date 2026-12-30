import React from 'react';
import {
  Activity,
  ChartNoAxesCombined,
  Bell,
  Boxes,
  Cpu,
  Database,
  FolderArchive,
  LayoutDashboard,
  ListChecks,
  LogOut,
  Menu,
  Moon,
  Users,
  X,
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
    { to: '/resources', label: supervisor ? '我的资源' : '用户资源', icon: ChartNoAxesCombined },
    { to: '/monitor', label: '集群监控', icon: Activity },
    ...(auth?.role === 'admin' ? [{ to: '/accounts', label: '用户与用户组', icon: Users }] : []),
    { to: '/models', label: '模型管理', icon: Cpu },
    { to: '/cluster', label: supervisor ? '计算节点' : '节点运维', icon: Boxes, badge: overview?.nodes_online },
    { to: '/automation', label: '定时与通知', icon: Bell },
    { to: '/storage', label: '存储与备份', icon: Database },
    { to: '/audit', label: '审计中心', icon: ScrollText },
  ];

  const primaryBalance = balances.find((b) => b.total_balance != null);
  const balanceText = primaryBalance
    ? `${primaryBalance.provider_label} ${primaryBalance.currency === 'CNY' ? '¥' : '$'}${Number(primaryBalance.total_balance).toFixed(2)}`
    : null;

  const pageTitleMap: Record<string, string> = {
    '/overview': '团队指挥',
    '/tasks': '任务中心',
    '/artifacts': '产物中心',
    '/resources': supervisor ? '我的资源' : '用户资源看板',
    '/monitor': '集群监控中心',
    '/accounts': '用户与用户组管理',
    '/models': '模型管理中心',
    '/cluster': supervisor ? '计算节点' : '节点运维与部署向导',
    '/automation': '7×24 定时自治与通知',
    '/storage': '对象存储、NAS 对账与备份',
    '/audit': '系统管理审计中心',
  };
  const pageTitle = pageTitleMap[location.pathname] || 'AIMP 工作台';

  const drawer = React.useRef<HTMLDialogElement>(null);
  const [mobile, setMobile] = React.useState(() => window.matchMedia('(width < 64rem)').matches);
  const [syncing, setSyncing] = React.useState(false);
  React.useEffect(() => {
    const query = window.matchMedia('(width < 64rem)');
    const onChange = () => setMobile(query.matches);
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
  }, []);
  React.useEffect(() => {
    drawer.current?.close();
    window.scrollTo(0, 0);
  }, [location.pathname]);

  const navigation = (
    <aside className="flex h-dvh flex-col bg-white dark:bg-slate-900">
      <div className="flex min-h-20 items-center gap-3 px-5">
        <div className="grid size-10 shrink-0 place-items-center rounded-xl bg-blue-600 text-white">
          <Activity className="size-6" />
        </div>
        <div className="min-w-0 flex-1">
          <div className="text-lg font-bold tracking-tight">AIMP OS</div>
          <div className="truncate text-xs text-slate-500 dark:text-slate-400" title={overview?.storage_backend}>
            {overview?.storage_backend || '正在连接内核'}
          </div>
        </div>
        {mobile && <button className="ui-icon" aria-label="关闭导航" onClick={() => drawer.current?.close()}><X /></button>}
      </div>

      <nav aria-label="主导航" className="flex-1 space-y-8 overflow-y-auto px-3 py-5">
        {[primaryNav, infraNav.filter(item => !supervisor || ['/cluster', '/audit', '/resources'].includes(item.to))].map((group, i) => (
          <div key={i}>
            <div className="mb-3 px-4 text-xs font-medium tracking-wider text-slate-500 dark:text-slate-400">
              {i === 0 ? '工作台' : '集群与治理'}
            </div>
            <div className="space-y-1">
              {group.map(({ to, label, icon: Icon, badge }) => (
                <NavLink key={to} to={to} onClick={() => drawer.current?.close()}
                  className={({ isActive }) => `flex min-h-12 items-center gap-3 rounded-xl px-4 text-sm font-medium transition-colors ${
                    isActive ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/15 dark:text-blue-300'
                      : 'text-slate-600 hover:bg-slate-100 dark:text-slate-300 dark:hover:bg-slate-800'
                  }`}>
                  <Icon className="size-[19px]" />
                  <span className="flex-1">{label}</span>
                  {!!badge && <span className={`rounded-md px-2 py-0.5 text-xs tabular-nums ${
                    to === '/cluster' ? 'bg-emerald-500/10 text-emerald-700 dark:text-emerald-300'
                      : 'bg-amber-500/10 text-amber-800 dark:text-amber-300'}`}>{badge}</span>}
                </NavLink>
              ))}
            </div>
          </div>
        ))}
      </nav>

      <div className="space-y-3 border-t border-slate-200 p-4 dark:border-slate-800">
        <div className="flex items-center gap-2 px-1 text-xs text-slate-500 dark:text-slate-400">
          <span className={`size-2 rounded-full ${connected ? 'bg-emerald-500' : 'bg-amber-500'}`} />
          {connected ? `${polling ? '已同步' : '已暂停'} · ${lastSync}` : '等待连接'}
        </div>
        <div className="flex items-center gap-3">
          <ShieldCheck className="size-5 shrink-0 text-blue-600 dark:text-blue-400" />
          <div className="min-w-0 flex-1">
            {supervisor && <div className="truncate font-mono text-sm font-semibold" title={auth.user_id || ''}>{auth.user_id}</div>}
            <span id="rbacRoleText" className="text-sm font-medium">
              {auth?.protected ? supervisor ? 'Supervisor' : auth.can_write ? 'RBAC 管理员' : '只读观察者' : '开放模式'}
            </span>
          </div>
          {auth?.protected && (
            <button id="logoutBtn" onClick={logout} title="退出登录" aria-label="退出登录" className="ui-icon hover:text-red-600">
              <LogOut />
            </button>
          )}
        </div>
      </div>
    </aside>
  );

  return (
    <div className="min-h-dvh bg-slate-50 text-slate-900 dark:bg-slate-950 dark:text-slate-100">
      {mobile ? (
        <dialog ref={drawer} aria-label="工作台导航" className="fixed inset-y-0 left-0 m-0 max-h-dvh w-72 max-w-[88vw] text-inherit backdrop:bg-slate-950/45"
          onClick={e => { if (e.target === e.currentTarget) drawer.current?.close(); }}>
          {navigation}
        </dialog>
      ) : (
        <div className="fixed inset-y-0 left-0 z-40 w-60 border-r border-slate-200 dark:border-slate-800">{navigation}</div>
      )}
      <div className="lg:pl-60">
        <header className="sticky top-0 z-30 border-b border-slate-200 bg-white dark:border-slate-800 dark:bg-slate-900">
          <div className="mx-auto flex min-h-16 max-w-[1440px] items-center justify-between gap-2 px-2 sm:min-h-20 sm:px-6 xl:px-8">
            <div className="flex min-w-0 items-center gap-2">
              {mobile && <button aria-label="打开导航" className="ui-icon" onClick={() => drawer.current?.showModal()}><Menu /></button>}
              <h1 className="truncate text-lg font-semibold sm:text-xl">{pageTitle}</h1>
            </div>
            <div className="flex shrink-0 items-center gap-1 sm:gap-2">
              {quota && <NavLink to="/cluster" className="ui-btn hidden md:inline-flex">
                {quota.blocked_by && quota.blocked_by !== 'max_concurrent' ? '配额已满' : `并发 ${quota.active} / ${quota.limits.max_concurrent ?? '∞'}`}
                {quota.queued > 0 && ` · 等待 ${quota.queued}`}
              </NavLink>}
              {balanceText && <button className="ui-btn hidden max-w-56 md:inline-flex" onClick={() => refreshConfigAndBalances(true)} title="刷新上游余额">
                <Wallet className="size-4 shrink-0" /><span className="truncate">{balanceText}</span>
              </button>}
              {!connected && <span className="hidden text-sm text-amber-700 sm:block dark:text-amber-400">等待连接</span>}
              <button className="ui-icon" onClick={() => setPolling(!polling)} aria-pressed={!polling}
                title={polling ? '暂停自动刷新' : '恢复自动刷新'} aria-label={polling ? '暂停自动刷新' : '恢复自动刷新'}>
                {polling ? <Pause /> : <Play className="text-amber-600" />}
              </button>
              <button className="ui-icon" disabled={syncing} onClick={async () => {
                setSyncing(true);
                try { await Promise.all([refreshAll(), refreshConfigAndBalances(false)]); }
                finally { setSyncing(false); }
              }} title="立即刷新" aria-label="立即刷新">
                <RefreshCw className={syncing ? 'animate-spin' : ''} />
              </button>
              <button className="ui-icon" onClick={toggleDark} title="切换浅色 / 深色主题" aria-label="切换浅色 / 深色主题">
                {dark ? <Sun /> : <Moon />}
              </button>
            </div>
          </div>
        </header>

        <main className="mx-auto w-full max-w-[1440px] p-4 sm:p-6 xl:p-8">
          <Outlet />
        </main>
      </div>
      <ProcessDrawer />
    </div>
  );
};
