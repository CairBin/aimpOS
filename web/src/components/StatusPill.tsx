import React from 'react';

const STATE_MAP: Record<string, { label: string; dot: string; pill: string }> = {
  completed: {
    label: '已完成',
    dot: 'bg-emerald-500',
    pill: 'bg-emerald-50 text-emerald-700 border-emerald-200 dark:bg-emerald-500/15 dark:text-emerald-300 dark:border-emerald-500/30',
  },
  running: {
    label: '进行中',
    dot: 'bg-blue-500 animate-pulse',
    pill: 'bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-500/15 dark:text-blue-300 dark:border-blue-500/30',
  },
  scheduled: {
    label: '已调度',
    dot: 'bg-blue-500',
    pill: 'bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-500/15 dark:text-blue-300 dark:border-blue-500/30',
  },
  migrating: {
    label: '迁移中',
    dot: 'bg-blue-500',
    pill: 'bg-blue-50 text-blue-700 border-blue-200 dark:bg-blue-500/15 dark:text-blue-300 dark:border-blue-500/30',
  },
  waiting_approval: {
    label: '待审批',
    dot: 'bg-amber-500',
    pill: 'bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/30',
  },
  paused_quota: {
    label: '额度休眠',
    dot: 'bg-amber-500',
    pill: 'bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/30',
  },
  pending: {
    label: '排队中',
    dot: 'bg-slate-400',
    pill: 'bg-slate-100 text-slate-600 border-slate-200 dark:bg-slate-800 dark:text-slate-300 dark:border-slate-700',
  },
  orphaned: {
    label: '已孤立',
    dot: 'bg-amber-500',
    pill: 'bg-amber-50 text-amber-700 border-amber-200 dark:bg-amber-500/15 dark:text-amber-300 dark:border-amber-500/30',
  },
  failed: {
    label: '失败',
    dot: 'bg-red-500',
    pill: 'bg-red-50 text-red-700 border-red-200 dark:bg-red-500/15 dark:text-red-300 dark:border-red-500/30',
  },
  killed: {
    label: '已终止',
    dot: 'bg-red-500',
    pill: 'bg-red-50 text-red-700 border-red-200 dark:bg-red-500/15 dark:text-red-300 dark:border-red-500/30',
  },
};

export const StatusPill: React.FC<{ state: string; labelOverride?: string }> = ({
  state,
  labelOverride,
}) => {
  const meta = STATE_MAP[state] || STATE_MAP.pending;
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] font-semibold whitespace-nowrap ${meta.pill}`}
    >
      <span className={`h-1.5 w-1.5 rounded-full ${meta.dot}`} />
      {labelOverride || meta.label}
    </span>
  );
};

export const TierBadge: React.FC<{ tier: string }> = ({ tier }) => {
  const labels: Record<string, string> = {
    supervisor: '总控/监工',
    strong: '强模型',
    medium: '中模型',
    weak: '弱模型',
  };
  return (
    <span className="inline-flex items-center rounded-md border border-violet-200 bg-violet-50 px-1.5 py-0.5 text-[10.5px] font-semibold text-violet-700 dark:border-violet-500/30 dark:bg-violet-500/15 dark:text-violet-300">
      {labels[tier] || tier}
    </span>
  );
};
