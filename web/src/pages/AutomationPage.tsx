import React, { useCallback, useEffect, useState } from 'react';
import { Bell, CalendarClock, Play, Plus, Send, Trash2 } from 'lucide-react';
import { apiFetch, apiJson, fmtDateTime } from '../api/client';
import { TaskLimitsPanel } from '../components/TaskLimitsPanel';
import { useAimp } from '../context/AimpContext';
import type { NotificationConfigView, ScheduledJob } from '../types';

export const AutomationPage: React.FC = () => {
  const { canWrite } = useAimp();
  const [schedules, setSchedules] = useState<ScheduledJob[]>([]);
  const [name, setName] = useState('');
  const [goal, setGoal] = useState('');
  const [mins, setMins] = useState(60);
  const [schedMsg, setSchedMsg] = useState('');

  const [notif, setNotif] = useState<NotificationConfigView | null>(null);
  const [provider, setProvider] = useState('feishu');
  const [enabled, setEnabled] = useState(false);
  const [offline, setOffline] = useState(false);
  const [saving, setSaving] = useState(false);
  const [webhookUrl, setWebhookUrl] = useState('');
  const [notifMsg, setNotifMsg] = useState('');

  const loadAll = useCallback(async () => {
    try {
      const [sc, nf] = await Promise.all([
        apiJson<ScheduledJob[]>('/api/v1/schedules'),
        apiJson<NotificationConfigView>('/api/v1/notifications/config'),
      ]);
      setSchedules(Array.isArray(sc) ? sc : []);
      setNotif(nf);
      setProvider(nf.provider || 'feishu');
      setEnabled(!!nf.enabled);
      setOffline(!!nf.notify_on_node_offline);
    } catch {
      // handled
    }
  }, []);

  useEffect(() => {
    loadAll();
  }, [loadAll]);

  const createSchedule = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!name.trim() || !goal.trim()) return;
    await apiJson('/api/v1/schedules', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: name.trim(),
        goal: goal.trim(),
        interval_minutes: Number(mins) || 60,
        max_squads: 4,
        autonomy: 'full_auto',
      }),
    });
    setName('');
    setGoal('');
    setSchedMsg('已创建周期自治任务');
    await loadAll();
  };

  const toggleSched = async (id: string) => {
    await apiFetch(`/api/v1/schedules/${id}/toggle`, { method: 'POST' });
    await loadAll();
  };

  const runSchedNow = async (id: string) => {
    await apiFetch(`/api/v1/schedules/${id}/run-now`, { method: 'POST' });
    setSchedMsg('已立即触发一次执行');
    await loadAll();
  };

  const delSched = async (id: string) => {
    await apiFetch(`/api/v1/schedules/${id}`, { method: 'DELETE' });
    await loadAll();
  };

  const saveNotif = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!notif || saving) return;
    setSaving(true);
    try {
      const updated = await apiJson<NotificationConfigView>('/api/v1/notifications/config', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          enabled,
          provider,
          notify_on_node_offline: offline,
          webhook_url: webhookUrl.trim() || undefined,
        }),
      });
      setNotif(updated);
      setWebhookUrl('');
      setNotifMsg('通知配置已保存');
    } catch (err) {
      setNotifMsg(err instanceof Error ? err.message : '保存失败');
    } finally {
      setSaving(false);
    }
  };

  const testNotif = async () => {
    const res = await apiJson<{ ok: boolean; detail: string }>('/api/v1/notifications/test', { method: 'POST' });
    setNotifMsg(res.ok ? `测试推送成功：${res.detail}` : `推送失败：${res.detail}`);
  };

  return (
    <div className="space-y-5">
      <TaskLimitsPanel />
      <div className="grid gap-5 lg:grid-cols-2">
      {/* 7x24 Schedules */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div>
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <CalendarClock className="h-4 w-4 text-blue-600" />
            7×24 周期自治任务队列
          </h2>
          <p className="mt-0.5 text-xs text-slate-500">后台每 15 秒自动巡检触发，无人值守持续运行。</p>
        </div>

        <div className="space-y-2">
          {schedules.map((s) => (
            <div
              key={s.id}
              className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-950"
            >
              <div className="min-w-0">
                <div className="text-xs font-bold">
                  {s.name}{' '}
                  <span className="font-mono text-[10.5px] font-normal text-slate-500">
                    每 {s.interval_minutes} 分钟 · 已跑 {s.run_count} 次
                  </span>
                </div>
                <div className="mt-0.5 truncate text-[11px] text-slate-500">{s.goal}</div>
                <div className="mt-0.5 font-mono text-[10px] text-slate-400">
                  下次执行：{fmtDateTime(s.next_run_at)}
                </div>
              </div>
              {canWrite && (
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() => toggleSched(s.id)}
                    className={`rounded-lg border px-2 py-1 text-[11px] font-semibold ${
                      s.enabled
                        ? 'border-emerald-200 bg-emerald-50 text-emerald-700 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-300'
                        : 'border-slate-200 text-slate-500 dark:border-slate-700'
                    }`}
                  >
                    {s.enabled ? '已启用' : '已暂停'}
                  </button>
                  <button
                    type="button"
                    onClick={() => runSchedNow(s.id)}
                    title="立即执行一次"
                    className="rounded-lg border border-slate-200 p-1 hover:border-blue-400 dark:border-slate-700"
                  >
                    <Play className="h-3.5 w-3.5" />
                  </button>
                  <button
                    type="button"
                    onClick={() => delSched(s.id)}
                    title="删除"
                    className="rounded-lg border border-red-200 p-1 text-red-500 hover:bg-red-50 dark:border-red-900"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              )}
            </div>
          ))}
          {!schedules.length && (
            <div className="rounded-xl border border-dashed border-slate-300 p-6 text-center text-xs text-slate-500 dark:border-slate-700">
              暂未创建定时自治任务。
            </div>
          )}
        </div>

        {canWrite && (
          <form onSubmit={createSchedule} className="space-y-2.5 border-t border-slate-200 pt-4 dark:border-slate-800">
            <div className="grid grid-cols-[1fr_110px] gap-2">
              <input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="任务名称（如：每日仓库巡检）"
                className="rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
              />
              <input
                type="number"
                min={1}
                value={mins}
                onChange={(e) => setMins(Number(e.target.value))}
                placeholder="间隔分钟"
                className="rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
              />
            </div>
            <input
              value={goal}
              onChange={(e) => setGoal(e.target.value)}
              placeholder="自动下达目标（全自动免确认执行）..."
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
            <div className="flex items-center justify-between">
              <span className="text-xs text-slate-500">{schedMsg}</span>
              <button
                type="submit"
                className="inline-flex items-center gap-1 rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-700"
              >
                <Plus className="h-3.5 w-3.5" />
                创建定时任务
              </button>
            </div>
          </form>
        )}
      </section>

      {/* Webhook Notifications */}
      <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div>
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <Bell className="h-4 w-4 text-violet-500" />
            Webhook / IM 自动通知推送
          </h2>
          <p className="mt-0.5 text-xs text-slate-500">
            支持任务完成、失败、待审批与额度休眠（PausedQuota）告警自动推送。
          </p>
        </div>

        <form onSubmit={saveNotif} className="space-y-5">
          <label className="ui-toggle">
            <input type="checkbox" checked={offline} disabled={!canWrite || !notif || saving}
              onChange={e => setOffline(e.target.checked)} />
            推送节点离线告警
          </label>
          <p className="ui-muted">需开启自动通知。独立凭据节点断开 10 秒仍未重连时推送，维护或停用期间静默。</p>
          <div className="grid grid-cols-2 gap-3">
            <div>
              <label className="mb-1 block text-xs font-semibold text-slate-500">推送渠道</label>
              <select
                value={provider}
                onChange={(e) => setProvider(e.target.value)}
                disabled={!canWrite}
                className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
              >
                <option value="feishu">飞书机器人 (Feishu)</option>
                <option value="dingtalk">钉钉机器人 (DingTalk)</option>
                <option value="wecom">企业微信 (WeCom)</option>
                <option value="discord">Discord Webhook</option>
                <option value="telegram">Telegram Webhook</option>
                <option value="generic">通用 JSON Webhook</option>
              </select>
            </div>
            <div>
              <label className="mb-1 block text-xs font-semibold text-slate-500">推送开关</label>
              <select
                value={enabled ? 'true' : 'false'}
                onChange={(e) => setEnabled(e.target.value === 'true')}
                disabled={!canWrite}
                className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
              >
                <option value="false">暂停通知</option>
                <option value="true">启用自动通知</option>
              </select>
            </div>
          </div>

          <div>
            <label className="mb-1 block text-xs font-semibold text-slate-500">
              Webhook URL（只写不回传明文，留空保留已配置地址）
            </label>
            <input
              type="password"
              value={webhookUrl}
              onChange={(e) => setWebhookUrl(e.target.value)}
              disabled={!canWrite}
              placeholder="https://open.feishu.cn/open-apis/bot/v2/hook/..."
              className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
            />
            <div className="mt-1 font-mono text-[11px] text-slate-400">
              当前状态：{notif?.webhook_configured ? notif.webhook_masked || '已配置' : '未配置'}
            </div>
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 pt-2">
            <span role="status" className="ui-muted">{notifMsg}</span>
            {canWrite && (
              <div className="flex gap-2">
                <button
                  type="button"
                  onClick={testNotif}
                  className="inline-flex items-center gap-1 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
                >
                  <Send className="h-3.5 w-3.5" />
                  发送测试通知
                </button>
                <button
                  type="submit"
                  disabled={saving || !notif}
                  className="ui-primary"
                >
                  {saving ? '保存中…' : '保存配置'}
                </button>
              </div>
            )}
          </div>
        </form>
      </section>
      </div>
    </div>
  );
};
