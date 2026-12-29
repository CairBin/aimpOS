import React, { useState } from 'react';
import { Activity, ArrowRight, Eye, EyeOff } from 'lucide-react';
import { useAimp } from '../context/AimpContext';

export const LoginGate: React.FC = () => {
  const { login } = useAimp();
  const [password, setPassword] = useState('');
  const [visible, setVisible] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!password.trim() || loading) return;
    setLoading(true);
    setError('');
    try {
      await login(password.trim());
      setPassword('');
    } catch (err) {
      setError(err instanceof Error && err.message.includes('401') ? '口令无效或账号已停用，请核对后重试。' : '暂时无法登录，请检查内核连接后重试。');
    } finally {
      setLoading(false);
    }
  };

  return (
    <div
      id="loginOverlay"
      className="grid min-h-dvh place-items-center bg-slate-50 p-4 dark:bg-slate-950"
    >
      <div className="ui-panel w-full max-w-md p-6 shadow-sm sm:p-10">
        <div className="mb-8 flex items-center gap-3">
          <div className="grid size-11 place-items-center rounded-xl bg-blue-600 text-white">
            <Activity className="size-6" />
          </div>
          <div className="font-bold tracking-tight">AIMP OS</div>
        </div>
        <h1 className="mb-3 text-2xl font-semibold">登录控制台</h1>
        <p className="ui-muted mb-7">
          使用 Supervisor 令牌管理自己的任务，或使用管理员、只读观察者口令查看集群。
        </p>
        <form id="loginForm" onSubmit={handleSubmit} className="space-y-5" autoComplete="off">
          <div>
            <label
              htmlFor="loginPasswordInput"
              className="mb-2 block text-sm font-semibold text-slate-600 dark:text-slate-300"
            >
              管理密码 / 访问口令
            </label>
            <div className="relative">
              <input
                id="loginPasswordInput"
                type={visible ? 'text' : 'password'}
                spellCheck={false}
                aria-invalid={!!error}
                aria-describedby={error ? 'loginErrorMsg' : undefined}
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                placeholder="请输入账号对应的访问口令"
                autoFocus
                required
                className="ui-input pr-14"
              />
              <button className="ui-icon absolute top-0.5 right-1" type="button" aria-label={visible ? '隐藏口令' : '显示口令'}
                onClick={() => setVisible(v => !v)}>{visible ? <EyeOff /> : <Eye />}</button>
            </div>
          </div>
          <button
            id="loginSubmitBtn"
            type="submit"
            disabled={loading || !password.trim()}
            className="ui-primary min-h-12 w-full"
          >
            {loading ? '验证中...' : '进入工作台'}<ArrowRight className="size-4" />
          </button>
        </form>
        {error && (
          <div
            id="loginErrorMsg" role="alert"
            className="mt-3 rounded-lg border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-700 dark:border-red-900/50 dark:bg-red-950/50 dark:text-red-300"
          >
            {error}
          </div>
        )}
      </div>
    </div>
  );
};
