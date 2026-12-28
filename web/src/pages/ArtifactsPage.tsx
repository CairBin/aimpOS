import React, { useCallback, useEffect, useState } from 'react';
import { Copy, Download, FileArchive, FileCode2, GitCompare, RefreshCw, Search } from 'lucide-react';
import { useSearchParams } from 'react-router-dom';
import { apiFetch, apiJson, downloadWithAuth, fmtBytes, fmtTime, isSmokeTestGraph } from '../api/client';
import type { ArtifactFileEntry, AssetItem } from '../types';

interface DiffResp {
  left: AssetItem;
  right: AssetItem;
  stats: {
    added_lines: number;
    removed_lines: number;
    unchanged_lines: number;
    left_bytes: number;
    right_bytes: number;
    truncated: boolean;
  };
  diff_lines: Array<{
    kind: 'equal' | 'added' | 'removed';
    left_line?: number | null;
    right_line?: number | null;
    text: string;
  }>;
  left_html?: string | null;
  right_html?: string | null;
}

export const ArtifactsPage: React.FC = () => {
  const [searchParams] = useSearchParams();
  const [subTab, setSubTab] = useState<'explorer' | 'diff'>('explorer');
  const [assets, setAssets] = useState<AssetItem[]>([]);
  const [loading, setLoading] = useState(false);
  const [query, setQuery] = useState('');
  const [onlyRealFiles, setOnlyRealFiles] = useState(false);
  const [onlyHtml, setOnlyHtml] = useState(false);
  const [hideDemo, setHideDemo] = useState(true);

  const [selectedPid, setSelectedPid] = useState<string | null>(searchParams.get('pid'));
  const [files, setFiles] = useState<ArtifactFileEntry[]>([]);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [previewText, setPreviewText] = useState<string | null>(null);
  const [previewImgUrl, setPreviewImgUrl] = useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [copied, setCopied] = useState(false);

  const [diffLeft, setDiffLeft] = useState<string | null>(null);
  const [diffRight, setDiffRight] = useState<string | null>(null);
  const [diffResult, setDiffResult] = useState<DiffResp | null>(null);
  const [diffLoading, setDiffLoading] = useState(false);

  const loadAssets = useCallback(async () => {
    setLoading(true);
    try {
      const p = new URLSearchParams();
      if (query.trim()) p.set('q', query.trim());
      if (onlyHtml) p.set('has_html', 'true');
      p.set('limit', '100');
      const list = await apiJson<AssetItem[]>(`/api/v1/assets?${p.toString()}`);
      setAssets(Array.isArray(list) ? list : []);
    } catch {
      // handled
    } finally {
      setLoading(false);
    }
  }, [query, onlyHtml]);

  useEffect(() => {
    loadAssets();
  }, [loadAssets]);

  const visibleAssets = assets.filter((a) => {
    if (hideDemo && isSmokeTestGraph(a.graph_title)) return false;
    if (onlyRealFiles && (!a.artifact_files || !a.artifact_files.length)) return false;
    return true;
  });

  useEffect(() => {
    if (!visibleAssets.length) return;
    if (!selectedPid || !visibleAssets.some((a) => a.process_id === selectedPid)) {
      setSelectedPid(visibleAssets[0].process_id);
    }
  }, [visibleAssets, selectedPid]);

  useEffect(() => {
    if (!selectedPid) {
      setFiles([]);
      setSelectedPath(null);
      return;
    }
    let alive = true;
    apiJson<{ files: ArtifactFileEntry[] }>(`/api/v1/processes/${selectedPid}/files`)
      .then((d) => {
        if (!alive) return;
        const fl = Array.isArray(d.files) ? d.files : [];
        setFiles(fl);
        setSelectedPath(fl[0]?.path || null);
      })
      .catch(() => {
        if (alive) setFiles([]);
      });
    return () => {
      alive = false;
    };
  }, [selectedPid]);

  useEffect(() => {
    if (!selectedPid || !selectedPath) {
      setPreviewText(null);
      setPreviewImgUrl(null);
      return;
    }
    const meta = files.find((f) => f.path === selectedPath);
    if (!meta) return;
    let alive = true;
    let createdUrl: string | null = null;
    setPreviewText(null);
    setPreviewImgUrl(null);

    const rawUrl = `/api/v1/processes/${selectedPid}/files/raw?path=${encodeURIComponent(selectedPath)}`;
    if (meta.content_type.toLowerCase().startsWith('image/')) {
      setPreviewLoading(true);
      apiFetch(rawUrl)
        .then((r) => r.blob())
        .then((b) => {
          if (!alive) return;
          createdUrl = URL.createObjectURL(b);
          setPreviewImgUrl(createdUrl);
        })
        .finally(() => {
          if (alive) setPreviewLoading(false);
        });
    } else if (!meta.is_binary) {
      setPreviewLoading(true);
      apiFetch(rawUrl)
        .then((r) => r.text())
        .then((t) => {
          if (alive) setPreviewText(t);
        })
        .finally(() => {
          if (alive) setPreviewLoading(false);
        });
    }
    return () => {
      alive = false;
      if (createdUrl) URL.revokeObjectURL(createdUrl);
    };
  }, [selectedPid, selectedPath, files]);

  const activeAsset = visibleAssets.find((a) => a.process_id === selectedPid) || null;
  const activeFile = files.find((f) => f.path === selectedPath) || null;

  const runDiff = async () => {
    if (!diffLeft || !diffRight) return;
    setDiffLoading(true);
    try {
      const res = await apiJson<DiffResp>('/api/v1/assets/diff', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ left_process_id: diffLeft, right_process_id: diffRight }),
      });
      setDiffResult(res);
    } finally {
      setDiffLoading(false);
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative w-72">
            <Search className="pointer-events-none absolute top-2.5 left-3 h-4 w-4 text-slate-400" />
            <input
              type="search"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="搜索项目名、小组或文件名 (.rs / Cargo.toml)..."
              className="w-full rounded-xl border border-slate-200 bg-white py-2 pr-3 pl-9 text-xs outline-none focus:border-blue-500 dark:border-slate-700 dark:bg-slate-900"
            />
          </div>
          <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-slate-600 dark:text-slate-400">
            <input type="checkbox" checked={onlyRealFiles} onChange={(e) => setOnlyRealFiles(e.target.checked)} />
            仅真实多文件包
          </label>
          <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-slate-600 dark:text-slate-400">
            <input type="checkbox" checked={onlyHtml} onChange={(e) => setOnlyHtml(e.target.checked)} />
            仅含 HTML
          </label>
          <label className="inline-flex cursor-pointer items-center gap-1.5 text-xs text-slate-600 dark:text-slate-400">
            <input type="checkbox" checked={hideDemo} onChange={(e) => setHideDemo(e.target.checked)} />
            隐藏测试图
          </label>
        </div>

        <div className="flex items-center gap-2">
          <div className="inline-flex rounded-xl border border-slate-200 bg-white p-1 text-xs dark:border-slate-700 dark:bg-slate-900">
            <button
              type="button"
              onClick={() => setSubTab('explorer')}
              className={`rounded-lg px-3 py-1 font-semibold ${subTab === 'explorer' ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/20 dark:text-blue-300' : 'text-slate-500'}`}
            >
              文件产物浏览器
            </button>
            <button
              type="button"
              onClick={() => setSubTab('diff')}
              className={`inline-flex items-center gap-1 rounded-lg px-3 py-1 font-semibold ${subTab === 'diff' ? 'bg-blue-50 text-blue-700 dark:bg-blue-500/20 dark:text-blue-300' : 'text-slate-500'}`}
            >
              <GitCompare className="h-3.5 w-3.5" />
              版本对比 (v1 vs v2)
            </button>
          </div>
          <button
            type="button"
            onClick={loadAssets}
            className="rounded-xl border border-slate-200 bg-white p-2 text-slate-500 hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-900"
          >
            <RefreshCw className={`h-4 w-4 ${loading ? 'animate-spin' : ''}`} />
          </button>
        </div>
      </div>

      {subTab === 'explorer' ? (
        <div className="grid gap-4 lg:grid-cols-[330px_minmax(0,1fr)]">
          {/* Bundle List */}
          <div className="max-h-[680px] space-y-2 overflow-y-auto pr-1">
            {visibleAssets.map((a) => {
              const isSel = a.process_id === selectedPid;
              const realN = a.artifact_files?.length || 0;
              return (
                <div
                  key={a.process_id}
                  onClick={() => setSelectedPid(a.process_id)}
                  className={`cursor-pointer rounded-2xl border p-3.5 transition ${
                    isSel
                      ? 'border-blue-500 bg-blue-50/70 shadow-xs dark:border-blue-500/60 dark:bg-blue-500/15'
                      : 'border-slate-200 bg-white hover:border-slate-300 dark:border-slate-800 dark:bg-slate-900'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="truncate text-xs font-bold">{a.version_family}</span>
                    <span className="rounded-full bg-slate-100 px-2 py-0.5 font-mono text-[10px] font-semibold dark:bg-slate-800">
                      {a.version_tag}
                    </span>
                  </div>
                  <div className="mt-1 truncate font-mono text-[11px] text-slate-500">
                    {a.task_id} · {a.task_name}
                  </div>
                  <div className="mt-2.5 flex items-center justify-between gap-2">
                    <div className="flex flex-wrap gap-1">
                      {realN > 0 && (
                        <span className="rounded bg-violet-100 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-violet-700 dark:bg-violet-500/20 dark:text-violet-300">
                          {realN} 真实文件
                        </span>
                      )}
                      {(a.file_extensions?.length ? a.file_extensions.slice(0, 4) : a.has_html ? ['.html', '.md'] : ['.md']).map(
                        (ext) => (
                          <span
                            key={ext}
                            className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] text-slate-600 dark:bg-slate-800 dark:text-slate-300"
                          >
                            {ext}
                          </span>
                        )
                      )}
                    </div>
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        downloadWithAuth(`/api/v1/processes/${a.process_id}/bundle.zip`, `${a.task_id}_artifacts.zip`);
                      }}
                      className="rounded-lg border border-slate-200 bg-white px-2 py-0.5 font-mono text-[10.5px] font-semibold hover:border-blue-400 dark:border-slate-700 dark:bg-slate-950"
                    >
                      .zip
                    </button>
                  </div>
                </div>
              );
            })}
            {!visibleAssets.length && (
              <div className="rounded-2xl border border-dashed border-slate-300 bg-white p-8 text-center text-xs text-slate-500 dark:border-slate-700 dark:bg-slate-900">
                暂无产物包（可取消勾选筛选条件查看全部）。
              </div>
            )}
          </div>

          {/* Right Explorer Workspace */}
          <div className="flex min-h-[600px] flex-col overflow-hidden rounded-2xl border border-slate-200 bg-white shadow-2xs dark:border-slate-800 dark:bg-slate-900">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 bg-slate-50 px-4 py-3 dark:border-slate-800 dark:bg-slate-950">
              <div className="min-w-0">
                <div className="truncate text-xs font-bold">
                  {activeAsset ? `${activeAsset.graph_title} · ${activeAsset.task_id}` : '请选择左侧产物包'}
                </div>
                <div className="truncate font-mono text-[11px] text-slate-500">
                  {activeAsset
                    ? `${activeAsset.artifact_bundle_uri || activeAsset.artifact_uri || 'object_store'} · ${fmtTime(activeAsset.updated_at)}`
                    : '支持源码、JSON/TOML、图片、Markdown 与二进制产物下载'}
                </div>
              </div>
              {activeAsset && (
                <div className="flex gap-2">
                  <button
                    type="button"
                    onClick={() =>
                      downloadWithAuth(
                        `/api/v1/processes/${activeAsset.process_id}/bundle.zip`,
                        `${activeAsset.task_id}_artifacts.zip`
                      )
                    }
                    className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-semibold text-blue-700 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
                  >
                    <FileArchive className="h-3.5 w-3.5" />
                    下载小组 .zip
                  </button>
                  <button
                    type="button"
                    onClick={() =>
                      downloadWithAuth(
                        `/api/v1/graphs/${activeAsset.graph_id}/bundle.zip`,
                        `aimp_${activeAsset.graph_id.slice(0, 8)}_deliverables.zip`
                      )
                    }
                    className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-blue-700"
                  >
                    <Download className="h-3.5 w-3.5" />
                    下载整图 .zip
                  </button>
                </div>
              )}
            </div>

            <div className="grid flex-1 md:grid-cols-[230px_minmax(0,1fr)]">
              <div className="space-y-1 overflow-y-auto border-b border-slate-200 bg-slate-50/60 p-2 md:border-r md:border-b-0 dark:border-slate-800 dark:bg-slate-950/40">
                {files.map((f) => {
                  const ext = (f.path.split('.').pop() || 'TXT').toUpperCase().slice(0, 4);
                  return (
                    <button
                      key={f.path}
                      type="button"
                      onClick={() => setSelectedPath(f.path)}
                      className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs transition ${
                        selectedPath === f.path
                          ? 'bg-blue-50 font-semibold text-blue-700 dark:bg-blue-500/20 dark:text-blue-300'
                          : 'text-slate-700 hover:bg-white dark:text-slate-300 dark:hover:bg-slate-900'
                      }`}
                    >
                      <span className="rounded bg-slate-200/80 px-1 py-0.5 font-mono text-[9.5px] font-bold text-slate-700 dark:bg-slate-800 dark:text-slate-300">
                        {ext}
                      </span>
                      <span className="flex-1 truncate font-mono text-[11px]">{f.path}</span>
                      <span className="font-mono text-[10px] text-slate-400">{fmtBytes(f.size_bytes)}</span>
                    </button>
                  );
                })}
                {!files.length && (
                  <div className="p-4 text-center text-xs text-slate-400">暂无文件条目</div>
                )}
              </div>

              <div className="flex flex-col overflow-y-auto p-4">
                {activeFile && selectedPid ? (
                  <>
                    <div className="mb-3 flex flex-wrap items-center justify-between gap-2 border-b border-slate-200 pb-3 dark:border-slate-800">
                      <div>
                        <div className="flex items-center gap-1.5 font-mono text-xs font-bold">
                          <FileCode2 className="h-4 w-4 text-blue-500" />
                          {activeFile.path}
                        </div>
                        <div className="mt-0.5 font-mono text-[11px] text-slate-500">
                          {activeFile.content_type} · {fmtBytes(activeFile.size_bytes)}
                          {activeFile.sha256 ? ` · sha256:${activeFile.sha256.slice(0, 12)}` : ''}
                        </div>
                      </div>
                      <div className="flex gap-1.5">
                        {!activeFile.is_binary && previewText != null && (
                          <button
                            type="button"
                            onClick={async () => {
                              await navigator.clipboard.writeText(previewText);
                              setCopied(true);
                              setTimeout(() => setCopied(false), 1500);
                            }}
                            className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs font-semibold hover:bg-slate-100 dark:border-slate-700"
                          >
                            <Copy className="h-3.5 w-3.5" />
                            {copied ? '已复制' : '复制'}
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() =>
                            downloadWithAuth(
                              `/api/v1/processes/${selectedPid}/files/raw?path=${encodeURIComponent(activeFile.path)}&download=1`,
                              activeFile.path.split('/').pop() || 'file'
                            )
                          }
                          className="inline-flex items-center gap-1 rounded-lg bg-blue-600 px-2.5 py-1 text-xs font-semibold text-white hover:bg-blue-700"
                        >
                          <Download className="h-3.5 w-3.5" />
                          下载此文件
                        </button>
                      </div>
                    </div>

                    {previewLoading ? (
                      <div className="py-12 text-center text-xs text-slate-500">正在加载文件内容...</div>
                    ) : previewImgUrl ? (
                      <div className="flex justify-center rounded-xl border border-slate-200 bg-slate-50 p-4 dark:border-slate-800 dark:bg-slate-950">
                        <img src={previewImgUrl} alt={activeFile.path} className="max-h-[460px] rounded-lg" />
                      </div>
                    ) : activeFile.is_binary ? (
                      <div className="space-y-2 rounded-xl border border-slate-200 bg-slate-50 p-5 dark:border-slate-800 dark:bg-slate-950">
                        <div className="text-sm font-bold">二进制产物文件</div>
                        <div className="font-mono text-xs text-slate-500">
                          类型：{activeFile.content_type} · 大小：{fmtBytes(activeFile.size_bytes)}
                        </div>
                        {activeFile.sha256 && (
                          <div className="break-all font-mono text-[11px] text-slate-500">
                            SHA-256: {activeFile.sha256}
                          </div>
                        )}
                      </div>
                    ) : activeFile.path.toLowerCase().endsWith('.html') && previewText != null ? (
                      <iframe
                        title={activeFile.path}
                        sandbox="allow-scripts"
                        srcDoc={previewText}
                        className="h-[480px] w-full rounded-xl border border-slate-200 bg-white dark:border-slate-700"
                      />
                    ) : (
                      <pre className="max-h-[500px] overflow-auto rounded-xl border border-slate-200 bg-slate-950 p-4 font-mono text-xs leading-relaxed text-slate-100 dark:border-slate-800">
                        {previewText ?? ''}
                      </pre>
                    )}
                  </>
                ) : (
                  <div className="py-16 text-center text-xs text-slate-400">
                    在左侧选择文件以预览或下载。
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
      ) : (
        <div className="space-y-4">
          <div className="rounded-2xl border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900">
            <div className="mb-3 flex flex-wrap items-center justify-between gap-2">
              <span className="text-xs font-bold">选择左右两版历史交付物进行行级 LCS Diff</span>
              <button
                type="button"
                disabled={!diffLeft || !diffRight || diffLoading}
                onClick={runDiff}
                className="rounded-xl bg-blue-600 px-3.5 py-1.5 text-xs font-semibold text-white hover:bg-blue-700 disabled:opacity-50"
              >
                {diffLoading ? '拉取对比中...' : '执行对比'}
              </button>
            </div>
            <div className="max-h-60 overflow-y-auto">
              <table className="w-full text-left text-xs">
                <thead className="border-b border-slate-200 text-[11px] text-slate-500 dark:border-slate-800">
                  <tr>
                    <th className="py-2">项目 / 版本</th>
                    <th className="py-2">小组</th>
                    <th className="py-2">时间</th>
                    <th className="py-2 text-right">设为对比栏</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-100 dark:divide-slate-800">
                  {visibleAssets.map((a) => (
                    <tr key={a.process_id}>
                      <td className="py-2 font-semibold">
                        {a.version_family}{' '}
                        <span className="rounded bg-slate-100 px-1.5 py-0.5 font-mono text-[10px] dark:bg-slate-800">
                          {a.version_tag}
                        </span>
                      </td>
                      <td className="py-2 font-mono text-[11px]">{a.task_id}</td>
                      <td className="py-2 font-mono text-[11px] text-slate-500">{fmtTime(a.updated_at)}</td>
                      <td className="py-2 text-right">
                        <div className="inline-flex gap-1.5">
                          <button
                            type="button"
                            onClick={() => setDiffLeft(a.process_id)}
                            className={`rounded-lg border px-2 py-0.5 text-[11px] font-semibold ${diffLeft === a.process_id ? 'border-blue-600 bg-blue-600 text-white' : 'border-slate-200 dark:border-slate-700'}`}
                          >
                            {diffLeft === a.process_id ? '✓ 左栏 v1' : '左栏 v1'}
                          </button>
                          <button
                            type="button"
                            onClick={() => setDiffRight(a.process_id)}
                            className={`rounded-lg border px-2 py-0.5 text-[11px] font-semibold ${diffRight === a.process_id ? 'border-emerald-600 bg-emerald-600 text-white' : 'border-slate-200 dark:border-slate-700'}`}
                          >
                            {diffRight === a.process_id ? '✓ 右栏 v2' : '右栏 v2'}
                          </button>
                        </div>
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          </div>

          {diffResult && (
            <div className="rounded-2xl border border-slate-200 bg-white p-4 dark:border-slate-800 dark:bg-slate-900">
              <div className="mb-3 flex flex-wrap items-center gap-2 text-xs">
                <span className="rounded-full bg-emerald-100 px-2.5 py-0.5 font-mono font-bold text-emerald-700 dark:bg-emerald-500/20 dark:text-emerald-300">
                  +{diffResult.stats.added_lines} 新增
                </span>
                <span className="rounded-full bg-red-100 px-2.5 py-0.5 font-mono font-bold text-red-700 dark:bg-red-500/20 dark:text-red-300">
                  -{diffResult.stats.removed_lines} 删除
                </span>
                <span className="font-mono text-slate-500">
                  体积：{fmtBytes(diffResult.stats.left_bytes)} → {fmtBytes(diffResult.stats.right_bytes)}
                </span>
              </div>
              <div className="max-h-[460px] overflow-auto rounded-xl border border-slate-200 bg-slate-950 font-mono text-[11.5px] dark:border-slate-800">
                {diffResult.diff_lines.map((d, i) => (
                  <div
                    key={i}
                    className={`flex gap-2 px-3 py-0.5 whitespace-pre ${
                      d.kind === 'added'
                        ? 'bg-emerald-950/70 text-emerald-300'
                        : d.kind === 'removed'
                          ? 'bg-red-950/70 text-red-300'
                          : 'text-slate-300'
                    }`}
                  >
                    <span className="w-8 select-none text-right text-slate-500">{d.left_line ?? ''}</span>
                    <span className="w-8 select-none text-right text-slate-500">{d.right_line ?? ''}</span>
                    <span className="w-3 select-none">{d.kind === 'added' ? '+' : d.kind === 'removed' ? '-' : ' '}</span>
                    <span>{d.text}</span>
                  </div>
                ))}
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
};
