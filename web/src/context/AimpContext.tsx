import React, { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react';
import { apiFetch, apiJson, getStoredToken, isSmokeTestGraph, setOnUnauthorized } from '../api/client';
import type {
  AuditRecord,
  AuthStatus,
  ClusterOverview,
  CostSummary,
  GraphSummary,
  LiveLogEntry,
  ModelProviderPreset,
  NodeInfo,
  PendingHumanApproval,
  ProviderBalanceInfo,
  RuntimeConfigView,
} from '../types';

interface AimpContextValue {
  auth: AuthStatus | null;
  authChecked: boolean;
  authLocked: boolean;
  canWrite: boolean;
  login: (password: string) => Promise<void>;
  logout: () => Promise<void>;

  overview: ClusterOverview | null;
  nodes: NodeInfo[];
  leases: Array<Record<string, unknown>>;
  graphs: GraphSummary[];
  approvals: PendingHumanApproval[];
  costs: CostSummary | null;
  audit: AuditRecord[];
  balances: ProviderBalanceInfo[];
  runtimeConfig: RuntimeConfigView | null;
  modelPresets: ModelProviderPreset[];
  logs: LiveLogEntry[];
  wsConnected: boolean;
  lastSync: string;
  connected: boolean;

  selectedGraphId: string;
  setSelectedGraphId: (id: string) => void;
  hideDemoGraphs: boolean;
  setHideDemoGraphs: (v: boolean) => void;
  polling: boolean;
  setPolling: (v: boolean) => void;
  dark: boolean;
  toggleDark: () => void;

  drawerProcessId: string | null;
  openProcessDrawer: (pid: string | null) => void;

  refreshAll: () => Promise<void>;
  refreshConfigAndBalances: (forceRefresh?: boolean) => Promise<void>;
  clearLogs: () => void;
}

const AimpContext = createContext<AimpContextValue | null>(null);

export const AimpProvider: React.FC<{ children: React.ReactNode }> = ({ children }) => {
  const [auth, setAuth] = useState<AuthStatus | null>(null);
  const [authChecked, setAuthChecked] = useState(false);
  const [authLocked, setAuthLocked] = useState(false);

  const [overview, setOverview] = useState<ClusterOverview | null>(null);
  const [nodes, setNodes] = useState<NodeInfo[]>([]);
  const [leases, setLeases] = useState<Array<Record<string, unknown>>>([]);
  const [graphs, setGraphs] = useState<GraphSummary[]>([]);
  const [approvals, setApprovals] = useState<PendingHumanApproval[]>([]);
  const [costs, setCosts] = useState<CostSummary | null>(null);
  const [audit, setAudit] = useState<AuditRecord[]>([]);
  const [balances, setBalances] = useState<ProviderBalanceInfo[]>([]);
  const [runtimeConfig, setRuntimeConfig] = useState<RuntimeConfigView | null>(null);
  const [modelPresets, setModelPresets] = useState<ModelProviderPreset[]>([]);
  const [logs, setLogs] = useState<LiveLogEntry[]>([]);
  const [wsConnected, setWsConnected] = useState(false);
  const [connected, setConnected] = useState(true);
  const [lastSync, setLastSync] = useState('-');

  const [selectedGraphId, setSelectedGraphId] = useState<string>('latest');
  const [hideDemoGraphs, setHideDemoGraphsState] = useState<boolean>(
    () => localStorage.getItem('aimp_hide_demo') === '1'
  );
  const [polling, setPolling] = useState(true);
  const [dark, setDark] = useState<boolean>(() => localStorage.getItem('aimp_theme') === 'dark');
  const [drawerProcessId, setDrawerProcessId] = useState<string | null>(null);

  const wsRef = useRef<WebSocket | null>(null);
  const authLockedRef = useRef(authLocked);
  authLockedRef.current = authLocked;

  useEffect(() => {
    document.documentElement.classList.toggle('dark', dark);
    localStorage.setItem('aimp_theme', dark ? 'dark' : 'light');
  }, [dark]);

  const setHideDemoGraphs = useCallback((v: boolean) => {
    setHideDemoGraphsState(v);
    localStorage.setItem('aimp_hide_demo', v ? '1' : '0');
  }, []);

  const toggleDark = useCallback(() => setDark((d) => !d), []);

  const closeWs = useCallback(() => {
    if (wsRef.current) {
      try {
        wsRef.current.close();
      } catch {
        // ignore
      }
      wsRef.current = null;
    }
    setWsConnected(false);
  }, []);

  useEffect(() => {
    setOnUnauthorized(() => {
      setAuthLocked(true);
      closeWs();
    });
  }, [closeWs]);

  const refreshConfigAndBalances = useCallback(async (forceRefresh = false) => {
    if (authLockedRef.current) return;
    try {
      const [cfg, bals, presets] = await Promise.all([
        apiJson<RuntimeConfigView>('/api/v1/config/runtime'),
        apiJson<ProviderBalanceInfo[]>(`/api/v1/balances?refresh=${forceRefresh ? 'true' : 'false'}`),
        apiJson<ModelProviderPreset[]>('/api/v1/config/model-presets'),
      ]);
      setRuntimeConfig(cfg);
      setBalances(Array.isArray(bals) ? bals : []);
      setModelPresets(Array.isArray(presets) ? presets : []);
    } catch {
      // handled by 401 or silent retry
    }
  }, []);

  const refreshAll = useCallback(async () => {
    if (authLockedRef.current) return;
    try {
      const [ov, nds, lss, grs, apps, cst, aud] = await Promise.all([
        apiJson<ClusterOverview>('/api/v1/overview'),
        apiJson<NodeInfo[]>('/api/v1/nodes'),
        apiJson<Array<Record<string, unknown>>>('/api/v1/leases'),
        apiJson<GraphSummary[]>('/api/v1/graphs?limit=40'),
        apiJson<PendingHumanApproval[]>('/api/v1/approvals'),
        apiJson<CostSummary>('/api/v1/costs'),
        apiJson<AuditRecord[]>('/api/v1/audit?limit=160'),
      ]);
      setOverview(ov);
      setNodes(Array.isArray(nds) ? nds : []);
      setLeases(Array.isArray(lss) ? lss : []);
      const gList = Array.isArray(grs) ? grs : [];
      setGraphs(gList);
      setApprovals(Array.isArray(apps) ? apps : []);
      setCosts(cst);
      setAudit(Array.isArray(aud) ? aud : []);
      setConnected(true);
      setLastSync(new Date().toLocaleTimeString('zh-CN', { hour12: false }));

      setSelectedGraphId((prev) => {
        if (!gList.length) return 'all';
        if (prev === 'latest' || (prev !== 'all' && !gList.some((g) => g.graph_id === prev))) {
          const preferred = gList.find((g) => !isSmokeTestGraph(g.title)) || gList[0];
          return preferred.graph_id;
        }
        return prev;
      });
    } catch {
      setConnected(false);
    }
  }, []);

  const connectWs = useCallback(() => {
    if (authLockedRef.current) return;
    closeWs();
    const proto = window.location.protocol === 'https:' ? 'wss:' : 'ws:';
    const tok = getStoredToken();
    const qs = tok ? `?token=${encodeURIComponent(tok)}` : '';
    const ws = new WebSocket(`${proto}//${window.location.host}/ws/logs${qs}`);
    wsRef.current = ws;
    ws.onopen = () => setWsConnected(true);
    ws.onmessage = (ev) => {
      try {
        const entry = JSON.parse(ev.data) as LiveLogEntry;
        setLogs((prev) => [...prev.slice(-240), entry]);
      } catch {
        // ignore
      }
    };
    ws.onclose = () => {
      setWsConnected(false);
      if (!authLockedRef.current) {
        setTimeout(() => {
          if (!authLockedRef.current) connectWs();
        }, 3500);
      }
    };
  }, [closeWs]);

  const boot = useCallback(async () => {
    try {
      const resp = await fetch('/api/v1/auth/status', {
        credentials: 'same-origin',
        headers: getStoredToken() ? { Authorization: `Bearer ${getStoredToken()}` } : {},
      });
      if (resp.ok) {
        const st = (await resp.json()) as AuthStatus;
        setAuth(st);
        if (st.protected && !st.authenticated) {
          setAuthLocked(true);
          setAuthChecked(true);
          return;
        }
      }
    } catch {
      // fall through
    }
    setAuthLocked(false);
    authLockedRef.current = false;
    setAuthChecked(true);
    await Promise.all([refreshAll(), refreshConfigAndBalances(false)]);
    connectWs();
  }, [connectWs, refreshAll, refreshConfigAndBalances]);

  useEffect(() => {
    boot();
    return () => closeWs();
  }, [boot, closeWs]);

  useEffect(() => {
    if (!authChecked || authLocked || !polling) return;
    const t = setInterval(() => {
      refreshAll();
    }, 2500);
    return () => clearInterval(t);
  }, [authChecked, authLocked, polling, refreshAll]);

  useEffect(() => {
    if (!authChecked || authLocked) return;
    const t = setInterval(() => {
      refreshConfigAndBalances(false);
    }, 45000);
    return () => clearInterval(t);
  }, [authChecked, authLocked, refreshConfigAndBalances]);

  const login = useCallback(
    async (password: string) => {
      const resp = await fetch('/api/v1/auth/login', {
        method: 'POST',
        credentials: 'same-origin',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ password }),
      });
      const data = await resp.json().catch(() => ({}));
      if (!resp.ok) {
        throw new Error(data.error || '密码错误，请重试');
      }
      setAuth({
        protected: true,
        authenticated: true,
        role: data.role,
        can_write: !!data.can_write,
        readonly_token_enabled: auth?.readonly_token_enabled ?? false,
      });
      setAuthLocked(false);
      authLockedRef.current = false;
      await Promise.all([refreshAll(), refreshConfigAndBalances(false)]);
      connectWs();
    },
    [auth?.readonly_token_enabled, connectWs, refreshAll, refreshConfigAndBalances]
  );

  const logout = useCallback(async () => {
    try {
      await apiFetch('/api/v1/auth/logout', { method: 'POST' });
    } catch {
      // ignore
    }
    sessionStorage.removeItem('aimp_token');
    closeWs();
    setAuthLocked(true);
    setAuth((prev) => (prev ? { ...prev, authenticated: false, role: null, can_write: false } : prev));
  }, [closeWs]);

  const clearLogs = useCallback(() => setLogs([]), []);
  const canWrite = !auth?.protected || auth.can_write;

  return (
    <AimpContext.Provider
      value={{
        auth,
        authChecked,
        authLocked,
        canWrite,
        login,
        logout,
        overview,
        nodes,
        leases,
        graphs,
        approvals,
        costs,
        audit,
        balances,
        runtimeConfig,
        modelPresets,
        logs,
        wsConnected,
        lastSync,
        connected,
        selectedGraphId,
        setSelectedGraphId,
        hideDemoGraphs,
        setHideDemoGraphs,
        polling,
        setPolling,
        dark,
        toggleDark,
        drawerProcessId,
        openProcessDrawer: setDrawerProcessId,
        refreshAll,
        refreshConfigAndBalances,
        clearLogs,
      }}
    >
      {children}
    </AimpContext.Provider>
  );
};

export function useAimp(): AimpContextValue {
  const ctx = useContext(AimpContext);
  if (!ctx) throw new Error('useAimp must be used inside AimpProvider');
  return ctx;
}
