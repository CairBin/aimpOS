import React, { useEffect, useState } from 'react';
import {
  CheckCircle2,
  Cpu,
  KeyRound,
  MessageSquare,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Sparkles,
  Trash2,
  Wallet,
  XCircle,
  Zap,
} from 'lucide-react';
import { apiFetch, apiJson } from '../api/client';
import { TierBadge } from '../components/StatusPill';
import { useAimp } from '../context/AimpContext';
import type { ModelProbeResult, ModelProviderPreset, ModelTestChatResponse } from '../types';

interface FallbackDraft {
  provider: string;
  model: string;
  base_url: string;
  api_key: string;
  max_rpm: number;
}

const TIER_META: Record<string, { title: string; desc: string }> = {
  supervisor: { title: '00 总控与监管者', desc: '负责自动规划拆组、审批高危操作与 Git Merge 验收' },
  weak: { title: 'Weak 弱模型（主力/低成本）', desc: '高并发常规写码、测试脚本与子任务，可接本地 Ollama 零费用兜底' },
  medium: { title: 'Medium 中档模型', desc: '平衡速度与推理质量，承接弱模型升级任务' },
  strong: { title: 'Strong 强模型（攻坚）', desc: '复杂架构设计、疑难 Bug 修复与深度推理' },
};

export const ModelsPage: React.FC = () => {
  const { runtimeConfig, balances, modelPresets, canWrite, refreshConfigAndBalances } = useAimp();

  const [selectedTier, setSelectedTier] = useState<'supervisor' | 'weak' | 'medium' | 'strong'>('weak');
  const [provider, setProvider] = useState('openai_compat');
  const [model, setModel] = useState('');
  const [baseUrl, setBaseUrl] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [maxRpm, setMaxRpm] = useState(60);
  const [fallbacks, setFallbacks] = useState<FallbackDraft[]>([]);
  const [persistToToml, setPersistToToml] = useState(false);

  const [saving, setSaving] = useState(false);
  const [saveMsg, setSaveMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [probes, setProbes] = useState<ModelProbeResult[]>([]);
  const [probing, setProbing] = useState(false);

  const [testPrompt, setTestPrompt] = useState('请用一句中文回复 OK 并报出你的模型名');
  const [testingTier, setTestingTier] = useState<string | null>(null);
  const [chatResult, setChatResult] = useState<ModelTestChatResponse | null>(null);

  // Sync editor form when switching tier or reloading runtimeConfig
  useEffect(() => {
    const slot = runtimeConfig?.models.find((m) => m.tier === selectedTier);
    if (slot) {
      setProvider(slot.provider || 'openai_compat');
      setModel(slot.model || '');
      setBaseUrl(slot.base_url || '');
      setMaxRpm(slot.max_rpm || 60);
      setApiKey('');
      setFallbacks(
        (slot.fallbacks || []).map((fb) => ({
          provider: fb.provider || 'openai_compat',
          model: fb.model || '',
          base_url: fb.base_url || '',
          api_key: '',
          max_rpm: fb.max_rpm || 60,
        }))
      );
    } else {
      setProvider('openai_compat');
      setModel('');
      setBaseUrl('');
      setMaxRpm(60);
      setApiKey('');
      setFallbacks([]);
    }
  }, [selectedTier, runtimeConfig]);

  const applyPreset = (preset: ModelProviderPreset) => {
    setProvider(preset.provider);
    setBaseUrl(preset.default_base_url || '');
    if (preset.recommended_models[0]) {
      setModel(preset.recommended_models[0]);
    }
    setSaveMsg({ ok: true, text: `已套用「${preset.label}」预设，请按需微调模型名或 API Key 后点击保存。` });
  };

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!model.trim()) return;
    setSaving(true);
    setSaveMsg(null);
    try {
      await apiJson('/api/v1/config/models', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          tier: selectedTier,
          provider,
          model: model.trim(),
          base_url: baseUrl.trim(),
          api_key: apiKey.trim() || undefined,
          max_rpm: Number(maxRpm) || 60,
          fallbacks:
            selectedTier === 'supervisor'
              ? undefined
              : fallbacks
                  .filter((f) => f.model.trim())
                  .map((f) => ({
                    provider: f.provider,
                    model: f.model.trim(),
                    base_url: f.base_url.trim() || undefined,
                    api_key: f.api_key.trim() || undefined,
                    max_rpm: Number(f.max_rpm) || 60,
                  })),
          persist_to_toml: persistToToml,
        }),
      });
      setApiKey('');
      await refreshConfigAndBalances(true);
      setSaveMsg({
        ok: true,
        text: `档位 [${selectedTier}] 已更新，仅向获授权的节点同步对应主档位的配置${persistToToml ? '，同时已持久化写入本地配置文件' : '（已写入脱敏热覆盖）'}。`,
      });
    } catch (err) {
      setSaveMsg({ ok: false, text: `保存失败：${err instanceof Error ? err.message : String(err)}` });
    } finally {
      setSaving(false);
    }
  };

  const handleProbeAll = async () => {
    setProbing(true);
    try {
      const res = await apiJson<ModelProbeResult[]>('/api/v1/config/models/probe', { method: 'POST' });
      setProbes(Array.isArray(res) ? res : []);
    } finally {
      setProbing(false);
    }
  };

  const handleTestChat = async (tier: string) => {
    setTestingTier(tier);
    setChatResult(null);
    try {
      const res = await apiJson<ModelTestChatResponse>('/api/v1/config/models/test-chat', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ tier, prompt: testPrompt }),
      });
      setChatResult(res);
    } catch (err) {
      setChatResult({
        ok: false,
        tier,
        provider: '-',
        model: '-',
        latency_ms: 0,
        prompt_tokens: 0,
        completion_tokens: 0,
        error: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setTestingTier(null);
    }
  };

  const handleClearOverrides = async () => {
    await apiFetch('/api/v1/config/overrides', { method: 'DELETE' });
    setSaveMsg({ ok: true, text: '已清空 aimp.overrides.json，下次重启将恢复 aimp.toml 原始配置。' });
  };

  return (
    <div className="space-y-5">
      {/* Top Action & Real Balances Strip */}
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex items-center gap-2 text-xs font-bold">
            <Wallet className="h-4 w-4 text-emerald-500" />
            上游账户余额：
          </div>
          {balances.length ? (
            balances.map((b) => (
              <div
                key={b.provider_label}
                className="inline-flex items-center gap-2 rounded-xl border border-slate-200 bg-slate-50 px-3 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-950"
              >
                <span className="font-semibold">{b.provider_label}</span>
                <span
                  className={`font-mono font-bold ${
                    b.status === 'available'
                      ? 'text-emerald-600 dark:text-emerald-400'
                      : b.status === 'low_balance'
                        ? 'text-amber-600'
                        : 'text-red-600'
                  }`}
                >
                  {b.total_balance != null
                    ? `${b.currency === 'CNY' ? '¥' : '$'}${Number(b.total_balance).toFixed(2)}`
                    : b.status}
                </span>
              </div>
            ))
          ) : (
            <span className="text-xs text-slate-400">未检测到支持余额查询的上游账户</span>
          )}
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            onClick={() => refreshConfigAndBalances(true)}
            className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold hover:border-blue-400 dark:border-slate-700"
          >
            <RefreshCw className="h-3.5 w-3.5" />
            刷新余额
          </button>
          <button
            type="button"
            onClick={handleProbeAll}
            disabled={probing}
            className="inline-flex items-center gap-1.5 rounded-xl border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-semibold text-blue-700 hover:bg-blue-100 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
          >
            <Zap className="h-3.5 w-3.5" />
            {probing ? '测速中...' : '全档位连通测速'}
          </button>
          {canWrite && (
            <button
              type="button"
              onClick={handleClearOverrides}
              className="inline-flex items-center gap-1.5 rounded-xl border border-slate-200 px-3 py-1.5 text-xs font-semibold text-slate-500 hover:text-slate-900 dark:border-slate-700"
            >
              <RotateCcw className="h-3.5 w-3.5" />
              重置热覆盖
            </button>
          )}
        </div>
      </div>

      {/* 4 Tier Cards */}
      <div className="grid gap-4 md:grid-cols-2 xl:grid-cols-4">
        {(['supervisor', 'weak', 'medium', 'strong'] as const).map((tierKey) => {
          const slot = runtimeConfig?.models.find((m) => m.tier === tierKey);
          const probe = probes.find((p) => p.tier === tierKey);
          const isSelected = selectedTier === tierKey;
          return (
            <div
              key={tierKey}
              onClick={() => setSelectedTier(tierKey)}
              className={`cursor-pointer rounded-2xl border p-4 transition ${
                isSelected
                  ? 'border-blue-500 bg-blue-50/50 shadow-sm dark:border-blue-500/60 dark:bg-blue-500/10'
                  : 'border-slate-200 bg-white hover:border-slate-300 dark:border-slate-800 dark:bg-slate-900'
              }`}
            >
              <div className="mb-2 flex items-center justify-between gap-2">
                <TierBadge tier={tierKey} />
                {slot?.key_configured ? (
                  <span className="inline-flex items-center gap-1 font-mono text-[10.5px] font-semibold text-emerald-600 dark:text-emerald-400">
                    <KeyRound className="h-3 w-3" />
                    {slot.key_masked || 'Ready'}
                  </span>
                ) : (
                  <span className="font-mono text-[10.5px] font-semibold text-amber-600">未配密钥</span>
                )}
              </div>
              <div className="truncate font-mono text-sm font-bold text-slate-900 dark:text-slate-100">
                {slot?.model || '未配置'}
              </div>
              <div className="mt-0.5 truncate font-mono text-[11px] text-slate-500">
                {slot ? `${slot.provider} · ${slot.max_rpm} rpm` : TIER_META[tierKey].desc}
              </div>
              {slot?.fallbacks && slot.fallbacks.length > 0 && (
                <div className="mt-2 inline-flex items-center gap-1 rounded-md bg-slate-100 px-2 py-0.5 font-mono text-[10.5px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                  +{slot.fallbacks.length} 个备选容灾模型
                </div>
              )}
              {probe && (
                <div
                  className={`mt-2 flex items-center gap-1 font-mono text-[10.5px] ${probe.ok ? 'text-emerald-600 dark:text-emerald-400' : 'text-red-600'}`}
                >
                  {probe.ok ? <CheckCircle2 className="h-3 w-3" /> : <XCircle className="h-3 w-3" />}
                  {probe.ok ? `${probe.latency_ms}ms · ${probe.detail}` : probe.detail}
                </div>
              )}
              <div className="mt-3 flex items-center justify-between border-t border-slate-100 pt-2.5 dark:border-slate-800">
                <span className="text-[11px] text-slate-500">{isSelected ? '正在编辑此档位' : '点击编辑'}</span>
                <button
                  type="button"
                  disabled={testingTier === tierKey}
                  onClick={(e) => {
                    e.stopPropagation();
                    handleTestChat(tierKey);
                  }}
                  className="inline-flex items-center gap-1 rounded-lg border border-slate-200 bg-white px-2 py-1 text-[11px] font-semibold hover:border-blue-500 hover:text-blue-600 dark:border-slate-700 dark:bg-slate-950"
                >
                  <MessageSquare className="h-3 w-3" />
                  {testingTier === tierKey ? '测试中...' : '实时对话测试'}
                </button>
              </div>
            </div>
          );
        })}
      </div>

      {/* Live Smoke-Test Chat Banner */}
      {chatResult && (
        <div
          className={`rounded-2xl border p-4 text-xs ${
            chatResult.ok
              ? 'border-emerald-200 bg-emerald-50/70 dark:border-emerald-500/30 dark:bg-emerald-500/10'
              : 'border-red-200 bg-red-50/70 dark:border-red-500/30 dark:bg-red-500/10'
          }`}
        >
          <div className="flex flex-wrap items-center justify-between gap-2 font-bold">
            <span>
              实时对话测试 [{chatResult.tier}] · {chatResult.provider} / {chatResult.model}
            </span>
            <span className="font-mono">
              {chatResult.ok
                ? `PASS · ${chatResult.latency_ms}ms · ${chatResult.prompt_tokens}+${chatResult.completion_tokens} tok`
                : `FAIL · ${chatResult.latency_ms}ms`}
            </span>
          </div>
          <div className="mt-1.5 font-mono text-slate-700 dark:text-slate-200">
            {chatResult.ok ? chatResult.reply_preview : chatResult.error}
          </div>
        </div>
      )}

      {/* Editor + Presets 2-Column Workspace */}
      <div className="grid gap-5 lg:grid-cols-[minmax(0,1fr)_320px]">
        <form
          onSubmit={handleSave}
          className="space-y-5 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900"
        >
          <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 pb-3 dark:border-slate-800">
            <div>
              <h2 className="flex items-center gap-2 text-sm font-bold">
                <Cpu className="h-4 w-4 text-blue-600" />
                配置档位：{TIER_META[selectedTier].title}
              </h2>
              <p className="mt-0.5 text-xs text-slate-500">{TIER_META[selectedTier].desc}</p>
            </div>
            <span className="font-mono text-[11px] text-slate-400">
              配置源：{runtimeConfig?.config_source || 'aimp.toml'}
            </span>
          </div>

          <div className="grid gap-3 md:grid-cols-2">
            <div>
              <label className="mb-1 block text-xs font-semibold text-slate-600 dark:text-slate-300">厂商协议</label>
              <select
                value={provider}
                onChange={(e) => setProvider(e.target.value)}
                disabled={!canWrite}
                className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 text-xs dark:border-slate-700 dark:bg-slate-950"
              >
                <option value="openai_compat">OpenAI 兼容（DeepSeek / OpenRouter / Ollama / vLLM）</option>
                <option value="anthropic">Anthropic Claude</option>
                <option value="gemini">Google Gemini</option>
                <option value="mock">Mock 离线模拟</option>
              </select>
            </div>
            <div>
              <label className="mb-1 block text-xs font-semibold text-slate-600 dark:text-slate-300">模型名称</label>
              <input
                value={model}
                onChange={(e) => setModel(e.target.value)}
                disabled={!canWrite}
                placeholder="如 deepseek-chat / qwen2.5-coder:7b"
                required
                className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
              />
            </div>
            <div>
              <label className="mb-1 block text-xs font-semibold text-slate-600 dark:text-slate-300">
                Base URL（留空使用厂商默认端点）
              </label>
              <input
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                disabled={!canWrite}
                placeholder="如 https://api.deepseek.com/v1 或 http://127.0.0.1:11434/v1"
                className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
              />
            </div>
            <div className="grid grid-cols-[1fr_100px] gap-2">
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-600 dark:text-slate-300">
                  API Key（只写不回传，仅在供应商和接口地址不变时可留空沿用）
                </label>
                <input
                  type="password"
                  value={apiKey}
                  onChange={(e) => setApiKey(e.target.value)}
                  disabled={!canWrite}
                  placeholder="sk-..."
                  autoComplete="new-password"
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-semibold text-slate-600 dark:text-slate-300">限流 RPM</label>
                <input
                  type="number"
                  min={1}
                  max={6000}
                  value={maxRpm}
                  onChange={(e) => setMaxRpm(Number(e.target.value))}
                  disabled={!canWrite}
                  className="w-full rounded-xl border border-slate-300 bg-white px-3 py-2 font-mono text-xs dark:border-slate-700 dark:bg-slate-950"
                />
              </div>
            </div>
          </div>

          {/* Fallback Chain Manager (weak / medium / strong) */}
          {selectedTier !== 'supervisor' && (
            <div className="space-y-2.5 border-t border-slate-200 pt-4 dark:border-slate-800">
              <div className="flex items-center justify-between">
                <div>
                  <div className="text-xs font-bold">同档位备选容灾模型（主模型限流/撞墙时自动顺序交棒）</div>
                  <div className="text-[11px] text-slate-500">
                    例如主用 DeepSeek，备选挂载本机 Ollama `qwen2.5-coder:7b` 实现永不停机。
                  </div>
                </div>
                {canWrite && (
                  <button
                    type="button"
                    onClick={() =>
                      setFallbacks((prev) => [
                        ...prev,
                        {
                          provider: 'openai_compat',
                          model: 'qwen2.5-coder:7b',
                          base_url: 'http://127.0.0.1:11434/v1',
                          api_key: '',
                          max_rpm: 120,
                        },
                      ])
                    }
                    className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-semibold text-blue-700 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    添加备选模型
                  </button>
                )}
              </div>

              {fallbacks.map((fb, idx) => (
                <div
                  key={idx}
                  className="grid gap-2 rounded-xl border border-slate-200 bg-slate-50 p-3 md:grid-cols-[120px_1fr_1fr_130px_auto] dark:border-slate-800 dark:bg-slate-950"
                >
                  <select
                    value={fb.provider}
                    onChange={(e) =>
                      setFallbacks((arr) => arr.map((x, i) => (i === idx ? { ...x, provider: e.target.value } : x)))
                    }
                    className="rounded-lg border border-slate-300 bg-white px-2 py-1.5 text-xs dark:border-slate-700 dark:bg-slate-900"
                  >
                    <option value="openai_compat">OpenAI 兼容</option>
                    <option value="anthropic">Anthropic</option>
                    <option value="gemini">Gemini</option>
                    <option value="mock">Mock</option>
                  </select>
                  <input
                    value={fb.model}
                    onChange={(e) =>
                      setFallbacks((arr) => arr.map((x, i) => (i === idx ? { ...x, model: e.target.value } : x)))
                    }
                    placeholder="备选模型名"
                    className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                  />
                  <input
                    value={fb.base_url}
                    onChange={(e) =>
                      setFallbacks((arr) => arr.map((x, i) => (i === idx ? { ...x, base_url: e.target.value } : x)))
                    }
                    placeholder="Base URL"
                    className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                  />
                  <input
                    type="password"
                    value={fb.api_key}
                    onChange={(e) =>
                      setFallbacks((arr) => arr.map((x, i) => (i === idx ? { ...x, api_key: e.target.value } : x)))
                    }
                    placeholder="独立 Key（可选）"
                    className="rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                  />
                  <button
                    type="button"
                    onClick={() => setFallbacks((arr) => arr.filter((_, i) => i !== idx))}
                    className="rounded-lg border border-red-200 p-1.5 text-red-500 hover:bg-red-50 dark:border-red-900 dark:hover:bg-red-950"
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </button>
                </div>
              ))}
            </div>
          )}

          {/* Smoke Test Prompt Customization */}
          <div className="border-t border-slate-200 pt-4 dark:border-slate-800">
            <label className="mb-1 block text-[11px] font-semibold text-slate-500">
              实时对话测试 Prompt（点击上方卡片的「实时对话测试」时发送）
            </label>
            <input
              value={testPrompt}
              onChange={(e) => setTestPrompt(e.target.value)}
              className="w-full rounded-xl border border-slate-200 bg-slate-50 px-3 py-1.5 text-xs dark:border-slate-800 dark:bg-slate-950"
            />
          </div>

          <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-200 pt-4 dark:border-slate-800">
            <label className="inline-flex cursor-pointer items-center gap-2 text-xs text-slate-600 dark:text-slate-300">
              <input
                type="checkbox"
                checked={persistToToml}
                onChange={(e) => setPersistToToml(e.target.checked)}
                disabled={!canWrite}
              />
              同时持久写回本地 <code className="rounded bg-slate-100 px-1 dark:bg-slate-800">aimp.toml</code>（保存新填密钥与容灾链）
            </label>

            {canWrite && (
              <button
                type="submit"
                disabled={saving}
                className="inline-flex items-center gap-1.5 rounded-xl bg-blue-600 px-4 py-2 text-xs font-semibold text-white shadow-xs hover:bg-blue-700 disabled:opacity-60"
              >
                <Save className="h-3.5 w-3.5" />
                {saving ? '热同步中...' : '保存并按授权同步'}
              </button>
            )}
          </div>

          {saveMsg && (
            <div
              className={`rounded-xl border px-3 py-2 text-xs ${
                saveMsg.ok
                  ? 'border-emerald-200 bg-emerald-50 text-emerald-700 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-300'
                  : 'border-red-200 bg-red-50 text-red-700 dark:border-red-500/30 dark:bg-red-500/15 dark:text-red-300'
              }`}
            >
              {saveMsg.text}
            </div>
          )}
        </form>

        {/* Right Column: One-Click Provider Presets */}
        <aside className="space-y-3 rounded-2xl border border-slate-200 bg-white p-4 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
          <div className="flex items-center gap-2 text-xs font-bold">
            <Sparkles className="h-4 w-4 text-violet-500" />
            主流厂商一键预设模板
          </div>
          <p className="text-[11px] text-slate-500">
            点击任意模板自动填充协议、Base URL 与推荐模型，再填入你的 API Key 即可热生效。
          </p>
          <div className="space-y-2">
            {modelPresets.map((p) => (
              <div
                key={p.id}
                className="rounded-xl border border-slate-200 bg-slate-50/70 p-3 transition hover:border-blue-400 dark:border-slate-800 dark:bg-slate-950/60"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-bold">{p.label}</span>
                  <button
                    type="button"
                    onClick={() => applyPreset(p)}
                    className="rounded-lg bg-blue-600 px-2 py-0.5 text-[10.5px] font-semibold text-white hover:bg-blue-700"
                  >
                    套用
                  </button>
                </div>
                <div className="mt-1 text-[11px] text-slate-500">{p.notes}</div>
                <div className="mt-2 flex flex-wrap gap-1">
                  {p.recommended_models.map((rm) => (
                    <button
                      key={rm}
                      type="button"
                      onClick={() => {
                        setProvider(p.provider);
                        setBaseUrl(p.default_base_url || '');
                        setModel(rm);
                      }}
                      className="rounded bg-white px-1.5 py-0.5 font-mono text-[10px] text-slate-700 border border-slate-200 hover:border-blue-400 hover:text-blue-600 dark:border-slate-700 dark:bg-slate-900 dark:text-slate-300"
                    >
                      {rm}
                    </button>
                  ))}
                </div>
              </div>
            ))}
          </div>
        </aside>
      </div>
    </div>
  );
};
