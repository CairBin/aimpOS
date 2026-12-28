import React, { useState } from 'react';
import { Lock } from 'lucide-react';
import { useAimp } from '../context/AimpContext';

export const LoginGate: React.FC = () => {
  const { login } = useAimp();
  const [password, setPassword] = useState('');
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!password.trim()) return;
    setLoading(true);
    setError('');
    try {
      await login(password.trim());
      setPassword('');
    } catch (err) {
      setError(err instanceof Error ? err.message : '登录失败');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div
      id="loginOverlay"
      role="dialog"
      aria-modal="true"
      className="fixed inset-0 z-50 flex items-center justify-center bg-slate-50 p-4 dark:bg-slate-950"
    >
      <div className="w-full max-w-md rounded-2xl border border-slate-200 bg-white p-7 shadow-xl dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-4 flex items-center gap-3">
          <div className="flex h-10 w-10 items-center justify-center rounded-xl bg-blue-50 text-blue-600 dark:bg-blue-500/15 dark:text-blue-400">
            <Lock className="h-5 w-5" />
          </div>
          <div>
            <h1 className="text-base font-bold text-slate-900 dark:text-slate-100">
              AIMP 控制台访问验证
            </h1>
            <p className="text-xs text-slate-500 dark:text-slate-400">
              All In My Power · 受管理密码保护
            </p>
          </div>
        </div>
        <p className="mb-5 text-xs leading-relaxed text-slate-600 dark:text-slate-400">
          当前集群已开启访问保护。请输入管理员密码（完整读写权限）或只读观察者口令，登录会话将通过
          HttpOnly Cookie 安全维持。
        </p>
        <form id="loginForm" onSubmit={handleSubmit} className="space-y-3" autoComplete="off">
          <div>
            <label
              htmlFor="loginPasswordInput"
              className="mb-1.5 block text-xs font-semibold text-slate-600 dark:text-slate-300"
            >
              管理密码 / 访问口令
            </label>
            <input
              id="loginPasswordInput"
              type="password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              placeholder="请输入 admin_password 或只读口令"
              autoFocus
              required
              className="w-full rounded-xl border border-slate-300 bg-slate-50 px-3.5 py-2.5 text-sm outline-none transition focus:border-blue-500 focus:ring-2 focus:ring-blue-500/20 dark:border-slate-700 dark:bg-slate-950 dark:text-slate-100"
            />
          </div>
          <button
            id="loginSubmitBtn"
            type="submit"
            disabled={loading}
            className="w-full rounded-xl bg-blue-600 px-4 py-2.5 text-sm font-semibold text-white transition hover:bg-blue-700 disabled:opacity-60"
          >
            {loading ? '验证中...' : '解锁进入工作台'}
          </button>
        </form>
        {error && (
          <div
            id="loginErrorMsg"
            className="mt-3 rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-700 dark:border-red-900/50 dark:bg-red-950/50 dark:text-red-300"
          >
            {error}
          </div>
        )}
      </div>
    </div>
  );
};
