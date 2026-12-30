import { ResourcesPage } from './pages/ResourcesPage';
import React from 'react';
import { HashRouter, Navigate, Route, Routes } from 'react-router-dom';
import { Layout } from './components/Layout';
import { LoginGate } from './components/LoginGate';
import { AimpProvider, useAimp } from './context/AimpContext';
import { AccountsPage } from './pages/AccountsPage';
import { ArtifactsPage } from './pages/ArtifactsPage';
import { AuditPage } from './pages/AuditPage';
import { AutomationPage } from './pages/AutomationPage';
import { ClusterPage } from './pages/ClusterPage';
import { ModelsPage } from './pages/ModelsPage';
import { MonitorPage } from './pages/MonitorPage';
import { OverviewPage } from './pages/OverviewPage';
import { StoragePage } from './pages/StoragePage';
import { TasksPage } from './pages/TasksPage';

const AppShell: React.FC = () => {
  const { auth, authChecked, authLocked } = useAimp();

  if (!authChecked) {
    return (
      <div className="flex min-h-screen items-center justify-center bg-slate-50 text-xs text-slate-500 dark:bg-slate-950">
        正在初始化 AIMP OS 控制台...
      </div>
    );
  }

  if (authLocked) {
    return <LoginGate />;
  }

  return (
    <HashRouter>
      <Routes>
        <Route element={<Layout />}>
          <Route index element={<Navigate to="/overview" replace />} />
          <Route path="/overview" element={<OverviewPage />} />
          <Route path="/tasks" element={<TasksPage />} />
          <Route path="/artifacts" element={<ArtifactsPage />} />
          {auth?.role !== 'supervisor' && <Route path="/monitor" element={<MonitorPage />} />}
          {auth?.role !== 'supervisor' && <Route path="/models" element={<ModelsPage />} />}
          {auth?.role === 'admin' && <Route path="/accounts" element={<AccountsPage />} />}
          <Route path="/cluster" element={<ClusterPage />} />
          {auth?.role !== 'supervisor' && <Route path="/automation" element={<AutomationPage />} />}
          {auth?.role !== 'supervisor' && <Route path="/storage" element={<StoragePage />} />}
          <Route path="/resources" element={<ResourcesPage />} />
          <Route path="/audit" element={<AuditPage />} />
          <Route path="*" element={<Navigate to="/overview" replace />} />
        </Route>
      </Routes>
    </HashRouter>
  );
};

export const App: React.FC = () => (
  <AimpProvider>
    <AppShell />
  </AimpProvider>
);
