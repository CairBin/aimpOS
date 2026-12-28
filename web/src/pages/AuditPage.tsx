import React, { useState } from 'react';
import { ScrollText, ShieldCheck, Terminal, Trash2 } from 'lucide-react';
import { fmtTime } from '../api/client';
import { useAimp } from '../context/AimpContext';

export const AuditPage: React.FC = () => {
  const { logs, wsConnected, clearLogs, audit, overview } = useAimp();
  const [auditFilter, setAuditFilter] = useState('');
  const [logFilter, setLogFilter] = useState('');

  const filteredLogs = logs.filter((l) => {
    if (!logFilter.trim()) return true;
    const q = logFilter.trim().toLowerCase();
    return `${l.stream} ${l.task_id || ''} ${l.line}`.toLowerCase().includes(q);
  });

  const filteredAudit = audit
    .slice()
    .reverse()
    .filter((r) => {
      if (!auditFilter.trim()) return true;
      const q = auditFilter.trim().toLowerCase();
      return `${r.task_id || ''} ${r.actor} ${JSON.stringify(r.event)}`.toLowerCase().includes(q);
    });

  return (
    <div className="grid gap-5 lg:grid-cols-2">
      {/* Live Cluster Log Stream */}
      <section className="flex flex-col rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <Terminal className="h-4 w-4 text-blue-500" />
            实时集群日志流
            <span
              className={`rounded-full px-2 py-0.5 font-mono text-[10px] ${
                wsConnected
                  ? 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300'
                  : 'bg-amber-100 text-amber-700'
              }`}
            >
              {wsConnected ? 'WS 实时流' : '重连中'}
            </span>
          </h2>
          <div className="flex items-center gap-2">
            <input
              value={logFilter}
              onChange={(e) => setLogFilter(e.target.value)}
              placeholder="过滤 stream / 内容..."
              className="w-40 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
            <button
              type="button"
              onClick={clearLogs}
              className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs font-semibold hover:bg-slate-100 dark:border-slate-700"
            >
              <Trash2 className="h-3 w-3" />
              清空
            </button>
          </div>
        </div>

        <div className="h-[560px] overflow-y-auto rounded-xl bg-slate-950 p-3.5 font-mono text-[11.5px] leading-relaxed text-slate-200">
          {filteredLogs.length ? (
            filteredLogs.map((l, idx) => (
              <div key={idx} className="break-all">
                <span className="text-slate-500">[{fmtTime(l.timestamp)}]</span>{' '}
                <span className="text-violet-400">{l.stream}</span>{' '}
                {l.task_id && <span className="text-blue-400">[{l.task_id}] </span>}
                <span>{l.line}</span>
              </div>
            ))
          ) : (
            <div className="py-12 text-center text-slate-500">等待实时 SSE / 节点日志事件...</div>
          )}
        </div>
      </section>

      {/* Tamper-Evident SHA-256 Audit Chain */}
      <section className="flex flex-col rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <ScrollText className="h-4 w-4 text-emerald-500" />
            SHA-256 防篡改审计链 ({audit.length})
          </h2>
          <div className="flex items-center gap-2">
            <span
              className={`inline-flex items-center gap-1 rounded-full px-2 py-0.5 font-mono text-[10.5px] font-semibold ${
                overview?.audit_verified === false
                  ? 'bg-red-100 text-red-700'
                  : 'bg-emerald-100 text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300'
              }`}
            >
              <ShieldCheck className="h-3 w-3" />
              {overview?.audit_verified === false ? '校验失败' : '哈希链完整'}
            </span>
            <input
              value={auditFilter}
              onChange={(e) => setAuditFilter(e.target.value)}
              placeholder="筛选 task_id / 事件..."
              className="w-44 rounded-lg border border-slate-200 bg-slate-50 px-2.5 py-1 text-xs dark:border-slate-700 dark:bg-slate-950"
            />
          </div>
        </div>

        <div className="h-[560px] space-y-2 overflow-y-auto pr-1">
          {filteredAudit.slice(0, 120).map((r) => (
            <div
              key={r.seq}
              className="rounded-xl border border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-950"
            >
              <div className="flex items-center justify-between gap-2 font-mono text-[11px]">
                <span className="font-bold text-slate-800 dark:text-slate-100">
                  #{r.seq} {String((r.event as { kind?: string }).kind || 'event')}
                  {r.task_id ? ` · ${r.task_id}` : ''}
                </span>
                <span className="text-slate-400">
                  {fmtTime(r.timestamp)} · {r.actor}
                </span>
              </div>
              <div className="mt-1 break-all font-mono text-[11px] text-slate-500">
                {JSON.stringify(r.event).slice(0, 260)}
              </div>
            </div>
          ))}
          {!filteredAudit.length && (
            <div className="py-12 text-center text-xs text-slate-400">暂无审计记录。</div>
          )}
        </div>
      </section>
    </div>
  );
};
