import React, { useEffect, useState } from 'react';
import { Check, CheckCircle2, Copy, Download, Rocket, Server, Terminal } from 'lucide-react';
import { apiJson } from '../api/client';
import type { DeployWizardBundle, DeployWizardPreset } from '../types';

export const DeployWizard: React.FC = () => {
  const [presets, setPresets] = useState<DeployWizardPreset[]>([]);
  const [profile, setProfile] = useState('win_main');
  const [nodeName, setNodeName] = useState('win-main');
  const [kernelHost, setKernelHost] = useState('');
  const [storageEndpoint, setStorageEndpoint] = useState('');
  const [webPort, setWebPort] = useState('');
  const [wsPort, setWsPort] = useState('');
  const [managed, setManaged] = useState(false);
  const [useTls, setUseTls] = useState(false);
  const [scale, setScale] = useState(4);
  const [maxProcesses, setMaxProcesses] = useState(6);
  const [gpuCount, setGpuCount] = useState(0);
  const [runtimes, setRuntimes] = useState<string[]>(['host_process']);
  const [labelsText, setLabelsText] = useState('role=primary\nos=windows\ncli=codex');

  const [bundle, setBundle] = useState<DeployWizardBundle | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [copiedKey, setCopiedKey] = useState('');

  useEffect(() => {
    let active = true;
    void (async () => {
      try {
        const list = await apiJson<DeployWizardPreset[]>('/api/v1/cluster/deploy-wizard/presets');
        if (!active || !Array.isArray(list)) return;
        setPresets(list);
      } catch {
        // ignore
      }
    })();
    return () => {
      active = false;
    };
  }, []);

  const applyPreset = (p: DeployWizardPreset) => {
    setProfile(p.id);
    setNodeName(p.default_node_name);
    setRuntimes(p.default_runtimes);
    setScale(p.default_scale);
    setMaxProcesses(p.default_max_processes || 4);
    setGpuCount(p.default_gpu_count);
    setLabelsText(
      Object.entries(p.default_labels)
        .map(([k, v]) => `${k}=${v}`)
        .join('\n')
    );
    setBundle(null);
  };

  const generate = async (e?: React.FormEvent) => {
    e?.preventDefault();
    setBundle(null);
    setBusy(true);
    setError('');
    try {
      if (profile !== 'pi_synology_kernel' && !runtimes.length) throw new Error('请至少选择一种运行时。');
      const labels: Record<string, string> = Object.create(null);
      for (const line of labelsText.split('\n')) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        const idx = trimmed.indexOf('=');
        const k = trimmed.slice(0, idx).trim();
        const v = trimmed.slice(idx + 1).trim();
        if (idx < 1 || !k || !v || k in labels) throw new Error('请逐行填写不重复的「名称=值」标签。');
        labels[k] = v;
      }
      const res = await apiJson<DeployWizardBundle>('/api/v1/cluster/deploy-wizard', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          profile,
          node_name: nodeName.trim() || undefined,
          kernel_host: kernelHost.trim() || undefined,
          storage_endpoint: profile === 'pi_synology_kernel' ? storageEndpoint.trim() || undefined : undefined,
          web_port: webPort.trim() ? Number(webPort) : undefined,
          ws_port: wsPort.trim() ? Number(wsPort) : undefined,
          use_tls: useTls,
          managed_updates: managed,
          runtimes: runtimes.length ? runtimes : undefined,
          labels,
          scale,
          gpu_count: gpuCount,
          max_processes: maxProcesses,
        }),
      });
      setBundle(res);
    } catch (err) {
      setError(err instanceof Error ? err.message : '生成配置失败');
    } finally {
      setBusy(false);
    }
  };

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      setTimeout(() => setCopiedKey(''), 1500);
    } catch {
      setError('无法自动复制，请手动选择文本。');
    }
  };

  const downloadFile = (filename: string, content: string) => {
    const blob = new Blob([content], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    a.click();
    URL.revokeObjectURL(url);
  };

  const toggleRuntime = (rt: string) => {
    setRuntimes((prev) => (prev.includes(rt) ? prev.filter((x) => x !== rt) : [...prev, rt]));
  };

  return (
    <section className="space-y-5 rounded-2xl border border-slate-200 bg-white p-5 shadow-2xs dark:border-slate-800 dark:bg-slate-900">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h2 className="flex items-center gap-2 text-base font-bold">
            <Rocket className="h-4 w-4 text-blue-600" />
            集群部署向导
          </h2>
          <p className="mt-0.5 text-xs text-slate-500">
            按目标机器类型一键生成专属 <code>aimp-worker.toml</code> / <code>docker-compose.yml</code> 与启动命令（自动适配当前 Web/WS 双端口，绝不暴露明文密钥）。
          </p>
        </div>
      </div>

      {/* Machine Preset Cards */}
      {presets.length > 0 && (
        <div className="grid gap-2.5 sm:grid-cols-2 lg:grid-cols-5">
          {presets.map((p) => {
            const active = profile === p.id;
            return (
              <button
                key={p.id}
                type="button"
                onClick={() => applyPreset(p)}
                className={`rounded-xl border p-3 text-left transition ${
                  active
                    ? 'border-blue-500 bg-blue-50/70 dark:bg-blue-500/15'
                    : 'border-slate-200 bg-slate-50/50 hover:border-blue-300 dark:border-slate-800 dark:bg-slate-950'
                }`}
              >
                <div className="flex items-center gap-1.5 text-xs font-bold">
                  <Server className={`h-3.5 w-3.5 shrink-0 ${active ? 'text-blue-600' : 'text-slate-400'}`} />
                  <span className="truncate">{p.title}</span>
                </div>
                <div className="mt-1 text-[11px] leading-snug text-slate-500 dark:text-slate-400">
                  {p.subtitle}
                </div>
                <div className="mt-2 font-mono text-[10px] text-slate-400">{p.os_hint}</div>
              </button>
            );
          })}
        </div>
      )}

      {/* Custom Parameters Form */}
      <form onChange={() => setBundle(null)} onSubmit={generate} className="grid gap-3 rounded-xl border border-slate-200 bg-slate-50 p-4 sm:grid-cols-2 lg:grid-cols-4 dark:border-slate-800 dark:bg-slate-950">
        <label className="space-y-1 text-xs">
          <span className="font-semibold text-slate-600 dark:text-slate-300">节点名称</span>
          <input
            className="min-h-11 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
            value={nodeName}
            onChange={(e) => setNodeName(e.target.value)}
            placeholder="win-main"
          />
        </label>
        <label className="space-y-1 text-xs">
          <span className="font-semibold text-slate-600 dark:text-slate-300">内核局域网 IP / 域名</span>
          <input
            className="min-h-11 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
            value={kernelHost}
            onChange={(e) => setKernelHost(e.target.value)}
            placeholder="留空自动探测本机局域网 IP"
          />
        </label>
        <label className="space-y-1 text-xs">
          <span className="font-semibold text-slate-600 dark:text-slate-300">Web / WS 端口（留空自动）</span>
          <div className="flex gap-1.5">
            <input
              type="number" min={1} max={65535}
              className="min-h-11 w-1/2 rounded-lg border border-slate-300 bg-white px-2 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
              value={webPort}
              onChange={(e) => setWebPort(e.target.value)}
              placeholder="Web 7070"
            />
            <input
              type="number" min={1} max={65535}
              className="min-h-11 w-1/2 rounded-lg border border-slate-300 bg-white px-2 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
              value={wsPort}
              onChange={(e) => setWsPort(e.target.value)}
              placeholder="WS 自动"
            />
          </div>
        </label>
        <div className="flex items-end gap-2">
          {profile === 'pi_synology_kernel' ? (
            <label className="min-w-0 flex-1 space-y-1 text-xs">
              <span className="font-semibold text-slate-600 dark:text-slate-300">NAS 端点（留空使用本地存储）</span>
              <input type="url" value={storageEndpoint} onChange={(e) => setStorageEndpoint(e.target.value)}
                placeholder="http://nas.lan:9000"
                className="min-h-11 w-full rounded-lg border border-slate-300 bg-white px-2.5 font-mono dark:border-slate-700 dark:bg-slate-900" />
            </label>
          ) : profile === 'linux_docker_pool' ? (
            <label className="flex-1 space-y-1 text-xs">
              <span className="font-semibold text-slate-600 dark:text-slate-300">容器数（各自注册并签发令牌）</span>
              <input
                type="number"
                min={1}
                max={32}
                className="min-h-11 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                value={scale}
                onChange={(e) => setScale(Math.max(1, Number(e.target.value) || 1))}
              />
            </label>
          ) : (
            <label className="flex-1 space-y-1 text-xs">
              <span className="font-semibold text-slate-600 dark:text-slate-300">并发槽位 / GPU</span>
              <div className="flex gap-1.5">
                <input
                  type="number"
                  min={1}
                  max={64}
                  className="min-h-11 w-1/2 rounded-lg border border-slate-300 bg-white px-2 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                  value={maxProcesses}
                  onChange={(e) => setMaxProcesses(Math.max(1, Number(e.target.value) || 1))}
                />
                <input
                  type="number"
                  min={0}
                  max={16}
                  className="min-h-11 w-1/2 rounded-lg border border-slate-300 bg-white px-2 py-1.5 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                  value={gpuCount}
                  onChange={(e) => setGpuCount(Math.max(0, Number(e.target.value) || 0))}
                />
              </div>
            </label>
          )}
        </div>

        {profile !== 'pi_synology_kernel' && (
          <>
            <div className="space-y-1 text-xs sm:col-span-2">
              <span className="font-semibold text-slate-600 dark:text-slate-300">启用运行时</span>
              <div className="flex flex-wrap gap-2 pt-1">
                {['host_process', 'wsl', 'docker'].map((rt) => (
                  <label key={rt} className="inline-flex min-h-11 items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs dark:border-slate-700 dark:bg-slate-900">
                    <input
                      type="checkbox"
                      checked={runtimes.includes(rt)}
                      onChange={() => toggleRuntime(rt)}
                      className="accent-blue-600"
                    />
                    <span className="font-mono">{rt}</span>
                  </label>
                ))}
                <label className="inline-flex min-h-11 items-center gap-1.5 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs dark:border-slate-700 dark:bg-slate-900">
                  <input type="checkbox" checked={useTls} onChange={(e) => setUseTls(e.target.checked)} className="accent-blue-600" />
                  <span>HTTPS / WSS</span>
                </label>
                <label className="inline-flex min-h-11 items-center gap-2 rounded-lg border border-slate-200 bg-white px-3 dark:border-slate-700 dark:bg-slate-900">
                  <input type="checkbox" checked={managed} onChange={e => setManaged(e.target.checked)} className="size-4 accent-blue-600" />
                  <span>托管更新（需要签名包）</span>
                </label>
              </div>
            </div>
            <label className="space-y-1 text-xs sm:col-span-2">
              <span className="font-semibold text-slate-600 dark:text-slate-300">亲和标签（每行 key=value）</span>
              <textarea
                rows={2}
                className="min-h-11 w-full rounded-lg border border-slate-300 bg-white px-2.5 py-1 font-mono text-xs dark:border-slate-700 dark:bg-slate-900"
                value={labelsText}
                onChange={(e) => setLabelsText(e.target.value)}
              />
            </label>
          </>
        )}

        <div className="flex items-center justify-between gap-2 sm:col-span-2 lg:col-span-4">
          {error ? <span className="text-xs text-red-600">{error}</span> : <span className="text-xs text-slate-500">点击生成可直接复制或下载配置文件。</span>}
          <button
            type="submit"
            disabled={busy}
            className="inline-flex min-h-11 items-center gap-1.5 rounded-xl bg-blue-600 px-4 py-2 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-60"
          >
            <Rocket className="h-3.5 w-3.5" />
            {busy ? '生成中...' : '生成配置与启动命令'}
          </button>
        </div>
      </form>

      {/* Generated Output */}
      {bundle && (
        <div className="space-y-4">
          <div className="rounded-xl border border-blue-200 bg-blue-50/60 px-4 py-3 text-xs text-blue-900 dark:border-blue-500/30 dark:bg-blue-500/10 dark:text-blue-200">
            <div className="font-semibold">{bundle.summary}</div>
            <div className="mt-1 flex flex-wrap gap-4 font-mono text-[11px]">
              <span>Web: {bundle.kernel_web_url}</span>
              <span>WS Relay: {bundle.kernel_ws_url}</span>
            </div>
          </div>

          <div className="grid gap-4 lg:grid-cols-2">
            {bundle.files.map((f) => (
              <div key={f.filename} className="overflow-hidden rounded-xl border border-slate-200 dark:border-slate-800">
                <div className="flex items-center justify-between gap-2 border-b border-slate-200 bg-slate-50 px-3.5 py-2 dark:border-slate-800 dark:bg-slate-950">
                  <div>
                    <div className="font-mono text-xs font-bold">{f.filename}</div>
                    <div className="text-[11px] text-slate-500">{f.description}</div>
                  </div>
                  <div className="flex gap-1.5">
                    <button
                      type="button"
                      onClick={() => void copyText(`file:${f.filename}`, f.content)}
                      className="inline-flex min-h-11 items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-[11px] font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900"
                    >
                      {copiedKey === `file:${f.filename}` ? <Check className="h-3 w-3 text-emerald-500" /> : <Copy className="h-3 w-3" />}
                      复制
                    </button>
                    <button
                      type="button"
                      onClick={() => downloadFile(f.filename, f.content)}
                      className="inline-flex min-h-11 items-center gap-1 rounded-lg bg-blue-600 px-2.5 py-1 text-[11px] font-semibold text-white hover:bg-blue-700"
                    >
                      <Download className="h-3 w-3" />下载
                    </button>
                  </div>
                </div>
                <pre className="max-h-72 overflow-auto bg-slate-950 p-3.5 font-mono text-[11px] leading-relaxed text-slate-100">
                  {f.content}
                </pre>
              </div>
            ))}
          </div>

          <div className="space-y-2.5">
            {bundle.commands.map((cmd, idx) => (
              <div key={idx} className="overflow-hidden rounded-xl border border-slate-200 dark:border-slate-800">
                <div className="flex items-center justify-between gap-2 bg-slate-50 px-3.5 py-2 text-xs dark:bg-slate-950">
                  <span className="flex items-center gap-1.5 font-semibold">
                    <Terminal className="h-3.5 w-3.5 text-blue-500" />
                    {cmd.title}
                    <span className="rounded bg-slate-200 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300">
                      {cmd.os}
                    </span>
                  </span>
                  <button
                    type="button"
                    onClick={() => void copyText(`cmd:${idx}`, cmd.command)}
                    className="inline-flex min-h-11 items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-[11px] font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-900"
                  >
                    {copiedKey === `cmd:${idx}` ? <Check className="h-3 w-3 text-emerald-500" /> : <Copy className="h-3 w-3" />}
                    复制命令
                  </button>
                </div>
                <pre className="overflow-x-auto bg-slate-950 p-3.5 font-mono text-[11.5px] leading-relaxed text-emerald-200">
                  {cmd.command}
                </pre>
              </div>
            ))}
          </div>

          {bundle.checklist.length > 0 && (
            <div className="rounded-xl border border-slate-200 bg-slate-50 p-3.5 text-xs dark:border-slate-800 dark:bg-slate-950">
              <div className="mb-2 font-semibold text-slate-700 dark:text-slate-200">上线前检查清单</div>
              <ul className="space-y-1.5 text-slate-600 dark:text-slate-300">
                {bundle.checklist.map((item, idx) => (
                  <li key={idx} className="flex items-start gap-2">
                    <CheckCircle2 className="mt-0.5 h-3.5 w-3.5 shrink-0 text-emerald-500" />
                    <span>{item}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}
    </section>
  );
};
