import { useCallback, useEffect, useState } from 'react';
import { RefreshCw, RotateCcw, ShieldAlert } from 'lucide-react';
import { apiJson } from '../api/client';
import { useAimp } from '../context/AimpContext';

type TaskLimits = {
  max_duration_secs: number;
  max_tokens: number;
  max_turns: number;
  max_repeated_actions: number;
  max_rejections: number;
  max_retries: number;
};

type OperationsView = {
  revision: string;
  task_limits?: TaskLimits;
};

const DEFAULT_LIMITS: TaskLimits = {
  max_duration_secs: 1800,
  max_tokens: 0,
  max_turns: 12,
  max_repeated_actions: 3,
  max_rejections: 3,
  max_retries: 3,
};

const endpoint = '/api/v1/admin/operations';

function fmtDuration(secs: number): string {
  if (secs === 0) return '无上限';
  if (secs % 3600 === 0) return `${secs / 3600} 小时`;
  if (secs % 60 === 0) return `${secs / 60} 分钟`;
  return `${secs} 秒`;
}

export function TaskLimitsPanel() {
  const { canWrite } = useAimp();
  const [revision, setRevision] = useState('');
  const [loaded, setLoaded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [problem, setProblem] = useState('');
  const [message, setMessage] = useState('');

  const [durationUnlimited, setDurationUnlimited] = useState(false);
  const [durationUnit, setDurationUnit] = useState<'min' | 'sec'>('min');
  const [durationVal, setDurationVal] = useState('30');

  const [tokensUnlimited, setTokensUnlimited] = useState(true);
  const [tokensVal, setTokensVal] = useState('128000');

  const [turnsUnlimited, setTurnsUnlimited] = useState(false);
  const [turnsVal, setTurnsVal] = useState('12');

  const [repeatsUnlimited, setRepeatsUnlimited] = useState(false);
  const [repeatsVal, setRepeatsVal] = useState('3');

  const [rejectionsUnlimited, setRejectionsUnlimited] = useState(false);
  const [rejectionsVal, setRejectionsVal] = useState('3');

  const [retriesVal, setRetriesVal] = useState('3');

  const applyLimits = useCallback((lim: TaskLimits) => {
    if (lim.max_duration_secs === 0) {
      setDurationUnlimited(true);
      setDurationUnit('min');
      setDurationVal('30');
    } else if (lim.max_duration_secs % 60 === 0) {
      setDurationUnlimited(false);
      setDurationUnit('min');
      setDurationVal(String(lim.max_duration_secs / 60));
    } else {
      setDurationUnlimited(false);
      setDurationUnit('sec');
      setDurationVal(String(lim.max_duration_secs));
    }

    if (lim.max_tokens === 0) {
      setTokensUnlimited(true);
      setTokensVal('128000');
    } else {
      setTokensUnlimited(false);
      setTokensVal(String(lim.max_tokens));
    }

    if (lim.max_turns === 0) {
      setTurnsUnlimited(true);
      setTurnsVal('12');
    } else {
      setTurnsUnlimited(false);
      setTurnsVal(String(lim.max_turns));
    }

    if (lim.max_repeated_actions === 0) {
      setRepeatsUnlimited(true);
      setRepeatsVal('3');
    } else {
      setRepeatsUnlimited(false);
      setRepeatsVal(String(lim.max_repeated_actions));
    }

    if (lim.max_rejections === 0) {
      setRejectionsUnlimited(true);
      setRejectionsVal('3');
    } else {
      setRejectionsUnlimited(false);
      setRejectionsVal(String(lim.max_rejections));
    }

    setRetriesVal(String(lim.max_retries ?? 3));
  }, []);

  const accept = useCallback((view: OperationsView) => {
    setRevision(view.revision);
    applyLimits(view.task_limits ?? DEFAULT_LIMITS);
    setLoaded(true);
    setDirty(false);
  }, [applyLimits]);

  const reload = useCallback(async () => {
    setBusy(true);
    try {
      accept(await apiJson<OperationsView>(endpoint));
      setProblem('');
    } catch (err) {
      setProblem(err instanceof Error ? err.message : '读取任务执行策略失败');
    } finally {
      setBusy(false);
    }
  }, [accept]);

  useEffect(() => {
    void reload();
  }, [reload]);

  useEffect(() => {
    if (!loaded || busy || dirty) return;
    let live = true;
    const timer = setInterval(async () => {
      if (document.hidden) return;
      try {
        const view = await apiJson<OperationsView>(endpoint);
        if (live) accept(view);
      } catch (err) {
        if (live) setProblem(err instanceof Error ? err.message : '读取任务执行策略失败');
      }
    }, 15000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [loaded, busy, dirty, accept]);

  const computedDurationSecs = durationUnlimited
    ? 0
    : Math.max(0, Math.round(Number(durationVal) || 0) * (durationUnit === 'min' ? 60 : 1));
  const computedTokens = tokensUnlimited ? 0 : Math.max(0, Math.round(Number(tokensVal) || 0));
  const computedTurns = turnsUnlimited ? 0 : Math.max(0, Math.round(Number(turnsVal) || 0));
  const computedRepeats = repeatsUnlimited ? 0 : Math.max(0, Math.round(Number(repeatsVal) || 0));
  const computedRejections = rejectionsUnlimited ? 0 : Math.max(0, Math.round(Number(rejectionsVal) || 0));
  const computedRetries = Math.max(0, Math.round(Number(retriesVal) || 0));

  const setDurationPreset = (secs: number) => {
    setDirty(true);
    setMessage('');
    if (secs === 0) {
      setDurationUnlimited(true);
    } else {
      setDurationUnlimited(false);
      setDurationUnit('min');
      setDurationVal(String(secs / 60));
    }
  };

  const resetToDefaults = () => {
    applyLimits(DEFAULT_LIMITS);
    setDirty(true);
    setMessage('已填入推荐默认值，点击「保存策略」生效。');
    setProblem('');
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!loaded || !canWrite) return;
    if (!durationUnlimited && (computedDurationSecs < 1 || computedDurationSecs > 604800)) {
      setProblem('防卡死超时须为 1 秒至 7 天（604800 秒），或勾选「无上限」。');
      return;
    }
    if (!tokensUnlimited && (computedTokens < 1 || computedTokens > 100000000)) {
      setProblem('Token 上限须为 1 至 100,000,000，或勾选「无上限」。');
      return;
    }
    if (!turnsUnlimited && (computedTurns < 1 || computedTurns > 1000)) {
      setProblem('CodingAgent 轮次须为 1 至 1000，或勾选「无上限」。');
      return;
    }
    if (!repeatsUnlimited && (computedRepeats < 1 || computedRepeats > 100)) {
      setProblem('重复动作熔断阈值须为 1 至 100，或勾选「无上限」。');
      return;
    }
    if (!rejectionsUnlimited && (computedRejections < 1 || computedRejections > 100)) {
      setProblem('安全拒绝熔断阈值须为 1 至 100，或勾选「无上限」。');
      return;
    }
    if (computedRetries < 0 || computedRetries > 20) {
      setProblem('逻辑失败自动重试次数须为 0 至 20 次。');
      return;
    }

    setBusy(true);
    setProblem('');
    setMessage('');
    try {
      const updated = await apiJson<OperationsView>(endpoint, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          action: 'task_limits',
          revision,
          max_duration_secs: computedDurationSecs,
          max_tokens: computedTokens,
          max_turns: computedTurns,
          max_repeated_actions: computedRepeats,
          max_rejections: computedRejections,
          max_retries: computedRetries,
        }),
      });
      accept(updated);
      setMessage('任务执行护栏已保存并热生效（新派发任务及失败重试均自动生效，无需重启 Kernel）。');
    } catch (err) {
      setProblem(err instanceof Error ? err.message : '保存任务执行策略失败');
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="space-y-4 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="flex items-center gap-2 text-sm font-bold">
            <ShieldAlert className="h-4 w-4 text-blue-600" />
            任务执行护栏与防卡死策略
          </h2>
          <p className="mt-0.5 text-xs text-slate-500">
            统一控制单任务防卡死超时、Token 上限、CodingAgent 轮次及异常熔断；所有限额均支持勾选「无上限 (0)」，保存后热生效并记入审计链。
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <span className="rounded-lg bg-slate-100 px-2.5 py-1 font-mono text-[11px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
            超时 {fmtDuration(computedDurationSecs)} · Token {computedTokens === 0 ? '无上限' : computedTokens.toLocaleString()} · 轮次 {computedTurns === 0 ? '无上限' : computedTurns} · 自动重试 {computedRetries} 次
          </span>
          <button
            type="button"
            className="ui-btn"
            disabled={busy}
            onClick={() => {
              setMessage('');
              void reload();
            }}
          >
            <RefreshCw className={`size-3.5 ${busy ? 'animate-spin' : ''}`} />
            {dirty ? '重置并刷新' : '刷新'}
          </button>
        </div>
      </div>

      {loaded && (
        <form
          className="space-y-4"
          onSubmit={(e) => void handleSave(e)}
        >
          <fieldset disabled={busy || !canWrite} className="space-y-4">
            <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-3">
              {/* 1. Anti-hang duration */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">单任务防卡死超时</span>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-blue-700 dark:text-blue-400">
                    <input
                      type="checkbox"
                      className="size-4 accent-blue-600"
                      checked={durationUnlimited}
                      onChange={(e) => {
                        setDurationUnlimited(e.target.checked);
                        setDirty(true);
                        setMessage('');
                      }}
                    />
                    无上限
                  </label>
                </div>
                <div className="flex items-center gap-2">
                  <input
                    className="ui-input min-w-0 flex-1 font-mono"
                    type="number"
                    min={1}
                    max={durationUnit === 'min' ? 10080 : 604800}
                    disabled={durationUnlimited}
                    value={durationUnlimited ? '' : durationVal}
                    placeholder="无上限 (0)"
                    onChange={(e) => {
                      setDurationVal(e.target.value);
                      setDirty(true);
                      setMessage('');
                    }}
                  />
                  <select
                    aria-label="超时单位"
                    disabled={durationUnlimited}
                    value={durationUnit}
                    onChange={(e) => {
                      const nextUnit = e.target.value as 'min' | 'sec';
                      const num = Math.max(1, Math.round(Number(durationVal) || 1));
                      if (nextUnit === 'sec' && durationUnit === 'min') {
                        setDurationVal(String(num * 60));
                      } else if (nextUnit === 'min' && durationUnit === 'sec') {
                        setDurationVal(String(Math.max(1, Math.round(num / 60))));
                      }
                      setDurationUnit(nextUnit);
                      setDirty(true);
                      setMessage('');
                    }}
                    className="rounded-xl border border-slate-300 bg-white px-2.5 py-2 text-xs dark:border-slate-700 dark:bg-slate-900"
                  >
                    <option value="min">分钟</option>
                    <option value="sec">秒</option>
                  </select>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {[
                    { label: '无上限', secs: 0 },
                    { label: '30 分钟', secs: 1800 },
                    { label: '60 分钟', secs: 3600 },
                    { label: '2 小时', secs: 7200 },
                  ].map((preset) => (
                    <button
                      key={preset.secs}
                      type="button"
                      onClick={() => setDurationPreset(preset.secs)}
                      className={`rounded-lg border px-2 py-0.5 text-[11px] font-medium transition ${
                        computedDurationSecs === preset.secs
                          ? 'border-blue-500 bg-blue-50 text-blue-700 dark:border-blue-500/70 dark:bg-blue-950/50 dark:text-blue-300'
                          : 'border-slate-200 bg-white text-slate-600 hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300'
                      }`}
                    >
                      {preset.label}
                    </button>
                  ))}
                </div>
                <p className="text-[11px] text-slate-500">
                  含 <code>verify_commands</code> 验证命令超时；勾选无上限时不再截断长耗时构建/测试。
                </p>
              </div>

              {/* 2. Token budget */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">单任务 Token 上限</span>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-blue-700 dark:text-blue-400">
                    <input
                      type="checkbox"
                      className="size-4 accent-blue-600"
                      checked={tokensUnlimited}
                      onChange={(e) => {
                        setTokensUnlimited(e.target.checked);
                        setDirty(true);
                        setMessage('');
                      }}
                    />
                    无上限
                  </label>
                </div>
                <input
                  className="ui-input font-mono"
                  type="number"
                  min={1}
                  max={100000000}
                  step={1000}
                  disabled={tokensUnlimited}
                  value={tokensUnlimited ? '' : tokensVal}
                  placeholder="无上限 (0)"
                  onChange={(e) => {
                    setTokensVal(e.target.value);
                    setDirty(true);
                    setMessage('');
                  }}
                />
                <p className="text-[11px] text-slate-500">
                  默认无上限；即便设置上限，已完成交付（<code>TaskCompletion</code>）也不会被丢弃。
                </p>
              </div>

              {/* 3. CodingAgent max turns */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">CodingAgent 最大轮次</span>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-blue-700 dark:text-blue-400">
                    <input
                      type="checkbox"
                      className="size-4 accent-blue-600"
                      checked={turnsUnlimited}
                      onChange={(e) => {
                        setTurnsUnlimited(e.target.checked);
                        setDirty(true);
                        setMessage('');
                      }}
                    />
                    无上限
                  </label>
                </div>
                <input
                  className="ui-input font-mono"
                  type="number"
                  min={1}
                  max={1000}
                  disabled={turnsUnlimited}
                  value={turnsUnlimited ? '' : turnsVal}
                  placeholder="无上限 (0)"
                  onChange={(e) => {
                    setTurnsVal(e.target.value);
                    setDirty(true);
                    setMessage('');
                  }}
                />
                <p className="text-[11px] text-slate-500">
                  勾选无上限时允许大型重构持续推进；内部停滞检测器仍会自动识别连续 3 轮无实质进展的死循环。
                </p>
              </div>

              {/* 4. Repeated identical action breaker */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">重复动作熔断阈值</span>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-blue-700 dark:text-blue-400">
                    <input
                      type="checkbox"
                      className="size-4 accent-blue-600"
                      checked={repeatsUnlimited}
                      onChange={(e) => {
                        setRepeatsUnlimited(e.target.checked);
                        setDirty(true);
                        setMessage('');
                      }}
                    />
                    无上限（关闭）
                  </label>
                </div>
                <input
                  className="ui-input font-mono"
                  type="number"
                  min={1}
                  max={100}
                  disabled={repeatsUnlimited}
                  value={repeatsUnlimited ? '' : repeatsVal}
                  placeholder="无上限 (0)"
                  onChange={(e) => {
                    setRepeatsVal(e.target.value);
                    setDirty(true);
                    setMessage('');
                  }}
                />
                <p className="text-[11px] text-slate-500">
                  完全相同的动作重复达到该次数时，先自动升级模型；已在强模型时终止止损。
                </p>
              </div>

              {/* 5. Security rejection breaker */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">安全拒绝熔断阈值</span>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs font-medium text-blue-700 dark:text-blue-400">
                    <input
                      type="checkbox"
                      className="size-4 accent-blue-600"
                      checked={rejectionsUnlimited}
                      onChange={(e) => {
                        setRejectionsUnlimited(e.target.checked);
                        setDirty(true);
                        setMessage('');
                      }}
                    />
                    无上限（仅拦截）
                  </label>
                </div>
                <input
                  className="ui-input font-mono"
                  type="number"
                  min={1}
                  max={100}
                  disabled={rejectionsUnlimited}
                  value={rejectionsUnlimited ? '' : rejectionsVal}
                  placeholder="无上限 (0)"
                  onChange={(e) => {
                    setRejectionsVal(e.target.value);
                    setDirty(true);
                    setMessage('');
                  }}
                />
                <p className="text-[11px] text-slate-500">
                  高危命令（如 <code>rm -rf /</code>）始终会被拦截；达到阈值后终止任务，勾选无上限则仅拦截不强制终止。
                </p>
              </div>

              {/* 6. Auto-retry on non-fatal logical failures */}
              <div className="space-y-2.5 rounded-xl border border-slate-200 bg-slate-50 p-3.5 dark:border-slate-800 dark:bg-slate-950">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-semibold">逻辑失败自动重试次数</span>
                  <span className="font-mono text-[11px] text-slate-500">
                    {computedRetries === 0 ? '已关闭' : `最多 ${computedRetries} 次`}
                  </span>
                </div>
                <input
                  className="ui-input font-mono"
                  type="number"
                  min={0}
                  max={20}
                  value={retriesVal}
                  onChange={(e) => {
                    setRetriesVal(e.target.value);
                    setDirty(true);
                    setMessage('');
                  }}
                />
                <p className="text-[11px] text-slate-500">
                  非致命逻辑/质检/网络错误会自动升档重做，不会立刻拖垮整个项目；安全违规、鉴权错误、硬超时等致命错误仍直接失败。设为 <code>0</code> 关闭自动重试。
                </p>
              </div>
            </div>

            {/* Summary & actions bar */}
            <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-dashed border-slate-300 bg-slate-50/70 p-3.5 dark:border-slate-700 dark:bg-slate-950/60">
              <div className="space-y-0.5 text-[11px] text-slate-500">
                <div className="font-semibold text-slate-700 dark:text-slate-200">生效范围与防呆说明</div>
                <p>立即作用于新建目标、阶段里程碑、v2 迭代、Swarm 提交及失败任务的「重试」；即使全设为无上限，停滞检测器仍会拦截真正卡死的空转。</p>
              </div>
              {canWrite && (
                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    className="ui-btn"
                    onClick={resetToDefaults}
                  >
                    <RotateCcw className="size-3.5" />
                    恢复默认
                  </button>
                  <button
                    type="submit"
                    className="ui-primary"
                    disabled={!dirty}
                  >
                    保存策略
                  </button>
                </div>
              )}
            </div>
          </fieldset>
        </form>
      )}

      {problem && <p role="alert" className="ui-warning break-all">{problem}</p>}
      {message && <p role="status" className="ui-note">{message}</p>}
    </section>
  );
}
