import React, { useEffect, useState } from 'react';
import { Copy, Download, FileArchive, FileCode2, FolderOpen, X } from 'lucide-react';
import { useNavigate } from 'react-router-dom';
import { apiFetch, apiJson, downloadWithAuth, extractHtmlDocument, fmtBytes, fmtTime, stripNodePrefix } from '../api/client';
import { useAimp } from '../context/AimpContext';
import { StatusPill, TierBadge } from './StatusPill';

export const ProcessDrawer: React.FC = () => {
  const { drawerProcessId, openProcessDrawer, graphs, approvals, audit, canWrite, refreshAll } = useAimp();
  const navigate = useNavigate();
  const [tab, setTab] = useState<'output' | 'files' | 'checkpoint' | 'audit'>('output');
  const [viewMode, setViewMode] = useState<'raw' | 'html'>('raw');
  const [fullOutput, setFullOutput] = useState<string | null>(null);
  const [loadingOut, setLoadingOut] = useState(false);
  const [copied, setCopied] = useState(false);

  const match = React.useMemo(() => {
    if (!drawerProcessId) return null;
    for (const g of graphs) {
      const p = g.processes.find((x) => x.process_id === drawerProcessId);
      if (p) {
        const u = g.units.find((x) => x.id === p.task_id) || null;
        return { graph: g, proc: p, unit: u };
      }
    }
    return null;
  }, [drawerProcessId, graphs]);

  useEffect(() => {
    setTab('output');
    setViewMode('raw');
    setFullOutput(null);
    if (!match?.proc.artifact_uri) return;
    let alive = true;
    setLoadingOut(true);
    apiJson<{ output: string }>(`/api/v1/processes/${match.proc.process_id}/output`)
      .then((d) => {
        if (alive) setFullOutput(d.output || '');
      })
      .catch(() => {})
      .finally(() => {
        if (alive) setLoadingOut(false);
      });
    return () => {
      alive = false;
    };
  }, [match?.proc.process_id, match?.proc.artifact_uri]);

  if (!drawerProcessId || !match) return null;
  const { graph, proc, unit } = match;
  const outText = stripNodePrefix(fullOutput ?? proc.output ?? '');
  const htmlDoc = extractHtmlDocument(outText);
  const procApprovals = approvals.filter((a) => a.process_id === proc.process_id);
  const procAudits = audit.filter((a) => a.task_id === proc.task_id).slice().reverse();
  const files = proc.artifact_files?.length
    ? proc.artifact_files
    : outText
      ? [{ path: 'output.md', size_bytes: proc.output_bytes || outText.length, content_type: 'text/markdown', is_binary: false, sha256: '' }]
      : [];
  const terminal = ['completed', 'failed', 'killed'].includes(proc.state);

  const handleKill = async () => {
    await apiFetch(`/api/v1/processes/${proc.process_id}/kill`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ reason: 'killed from Web Console' }),
    });
    await refreshAll();
  };

  const handleResume = async () => {
    await apiFetch(`/api/v1/processes/${proc.process_id}/resume`, { method: 'POST' });
    await refreshAll();
  };

  const handleDecide = async (reqId: string, decision: 'approve' | 'reject' | 'terminate') => {
    const verdict =
      decision === 'approve'
        ? { decision: 'approve', reason: 'approved from Web Console', stdin_response: 'y' }
        : decision === 'reject'
          ? { decision: 'reject', reason: 'rejected from Web Console', feedback: 'please revise and retry' }
          : { decision: 'terminate', reason: 'terminated from Web Console' };
    await apiFetch(`/api/v1/approvals/${reqId}/decide`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(verdict),
    });
    await refreshAll();
  };

  const copyOut = async () => {
    try {
      await navigator.clipboard.writeText(outText || proc.error || '');
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // ignore
    }
  };

  return (
    <div className="fixed inset-0 z-40 flex justify-end">
      <div
        className="fixed inset-0 bg-slate-900/35 backdrop-blur-[1px]"
        onClick={() => openProcessDrawer(null)}
      />
      <aside className="relative z-10 flex h-full w-full max-w-2xl flex-col border-l border-slate-200 bg-white shadow-2xl dark:border-slate-800 dark:bg-slate-900">
        <div className="flex items-start justify-between gap-3 border-b border-slate-200 px-5 py-4 dark:border-slate-800">
          <div className="min-w-0">
            <div className="flex flex-wrap items-center gap-2">
              <h2 className="truncate font-mono text-sm font-bold">{proc.task_id}</h2>
              <TierBadge tier={proc.active_tier} />
              <StatusPill state={proc.state} />
            </div>
            <p className="mt-1 truncate font-mono text-[11px] text-slate-500">
              {graph.title} · node={proc.node_id || '-'} · #{proc.attempt} · {fmtTime(proc.updated_at)}
            </p>
          </div>
          <div className="flex items-center gap-2">
            {canWrite && proc.state === 'paused_quota' && (
              <button
                onClick={handleResume}
                className="rounded-lg bg-amber-500 px-2.5 py-1 text-xs font-semibold text-white hover:bg-amber-600"
              >
                立即唤醒
              </button>
            )}
            {canWrite && !terminal && (
              <button
                onClick={handleKill}
                className="rounded-lg border border-red-200 bg-red-50 px-2.5 py-1 text-xs font-semibold text-red-700 hover:bg-red-100 dark:border-red-900 dark:bg-red-950 dark:text-red-300"
              >
                终止进程
              </button>
            )}
            <button
              onClick={() => openProcessDrawer(null)}
              className="rounded-lg border border-slate-200 p-1.5 text-slate-500 hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        <div className="flex gap-1 border-b border-slate-200 bg-slate-50 px-5 py-2 dark:border-slate-800 dark:bg-slate-950/60">
          {(
            [
              ['output', '交付输出'],
              ['files', `文件产物 (${files.length})`],
              ['checkpoint', `检查点与审批${procApprovals.length ? ` (${procApprovals.length})` : ''}`],
              ['audit', `关联审计 (${procAudits.length})`],
            ] as const
          ).map(([k, label]) => (
            <button
              key={k}
              onClick={() => setTab(k)}
              className={`rounded-lg px-3 py-1.5 text-xs font-semibold transition ${
                tab === k
                  ? 'bg-white text-slate-900 shadow-xs dark:bg-slate-800 dark:text-white'
                  : 'text-slate-500 hover:text-slate-900 dark:text-slate-400 dark:hover:text-white'
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        <div className="flex-1 overflow-y-auto p-5">
          {tab === 'output' && (
            <div className="space-y-4">
              <div className="grid grid-cols-2 gap-2.5 text-xs">
                <div className="col-span-2 rounded-xl border border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-950">
                  <div className="text-[11px] font-semibold text-slate-500">任务职责</div>
                  <div className="mt-1 text-slate-800 dark:text-slate-200">{unit?.description || proc.task_id}</div>
                </div>
                {proc.artifact_uri && (
                  <div className="col-span-2 rounded-xl border border-slate-200 bg-slate-50 p-3 font-mono text-[11px] dark:border-slate-800 dark:bg-slate-950">
                    <div className="font-sans text-[11px] font-semibold text-slate-500">
                      对象存储 URI {proc.output_bytes ? `(${fmtBytes(proc.output_bytes)})` : ''}
                    </div>
                    <div className="mt-1 break-all text-slate-700 dark:text-slate-300">{proc.artifact_uri}</div>
                  </div>
                )}
              </div>

              {proc.error && (
                <div className="rounded-xl border border-red-200 bg-red-50 p-3 font-mono text-xs text-red-700 dark:border-red-900/50 dark:bg-red-950/40 dark:text-red-300">
                  {proc.error}
                </div>
              )}

              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <span className="text-xs font-bold">交付内容</span>
                  {htmlDoc && (
                    <div className="inline-flex rounded-lg border border-slate-200 bg-slate-100 p-0.5 text-[11px] dark:border-slate-700 dark:bg-slate-800">
                      <button
                        onClick={() => setViewMode('raw')}
                        className={`rounded-md px-2 py-0.5 font-semibold ${viewMode === 'raw' ? 'bg-white shadow-xs dark:bg-slate-700' : 'text-slate-500'}`}
                      >
                        文本
                      </button>
                      <button
                        onClick={() => setViewMode('html')}
                        className={`rounded-md px-2 py-0.5 font-semibold ${viewMode === 'html' ? 'bg-white shadow-xs dark:bg-slate-700' : 'text-slate-500'}`}
                      >
                        HTML 预览
                      </button>
                    </div>
                  )}
                </div>
                <div className="flex items-center gap-1.5">
                  <button
                    onClick={() =>
                      downloadWithAuth(
                        `/api/v1/processes/${proc.process_id}/bundle.zip`,
                        `${proc.task_id}_artifacts.zip`
                      )
                    }
                    className="inline-flex items-center gap-1 rounded-lg border border-blue-200 bg-blue-50 px-2.5 py-1 text-xs font-semibold text-blue-700 hover:bg-blue-100 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
                  >
                    <FileArchive className="h-3.5 w-3.5" />
                    下载 .zip
                  </button>
                  {outText && (
                    <button
                      onClick={copyOut}
                      className="inline-flex items-center gap-1 rounded-lg border border-slate-200 px-2.5 py-1 text-xs font-semibold hover:bg-slate-100 dark:border-slate-700 dark:hover:bg-slate-800"
                    >
                      <Copy className="h-3.5 w-3.5" />
                      {copied ? '已复制' : '复制'}
                    </button>
                  )}
                </div>
              </div>

              {loadingOut ? (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
                  正在从对象存储加载完整内容...
                </div>
              ) : !outText ? (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
                  暂无文本输出（请查看「文件产物」页签获取二进制或源码文件）。
                </div>
              ) : viewMode === 'html' && htmlDoc ? (
                <iframe
                  title="HTML Preview"
                  sandbox="allow-scripts"
                  srcDoc={htmlDoc}
                  className="h-[480px] w-full rounded-xl border border-slate-200 bg-white dark:border-slate-700"
                />
              ) : (
                <pre className="max-h-[520px] overflow-auto rounded-xl border border-slate-200 bg-slate-950 p-4 font-mono text-xs leading-relaxed whitespace-pre-wrap text-slate-100 dark:border-slate-800">
                  {outText}
                </pre>
              )}
            </div>
          )}

          {tab === 'files' && (
            <div className="space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-xs font-bold">真实文件清单（{files.length} 个）</span>
                <div className="flex gap-2">
                  <button
                    onClick={() =>
                      downloadWithAuth(
                        `/api/v1/processes/${proc.process_id}/bundle.zip`,
                        `${proc.task_id}_artifacts.zip`
                      )
                    }
                    className="inline-flex items-center gap-1.5 rounded-lg border border-blue-200 bg-blue-50 px-3 py-1.5 text-xs font-semibold text-blue-700 dark:border-blue-500/30 dark:bg-blue-500/15 dark:text-blue-300"
                  >
                    <FileArchive className="h-3.5 w-3.5" />
                    下载此小组 .zip
                  </button>
                  <button
                    onClick={() => {
                      openProcessDrawer(null);
                      navigate(`/artifacts?pid=${proc.process_id}`);
                    }}
                    className="inline-flex items-center gap-1.5 rounded-lg bg-blue-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-blue-700"
                  >
                    <FolderOpen className="h-3.5 w-3.5" />
                    在产物中心打开
                  </button>
                </div>
              </div>
              {proc.artifact_bundle_uri && (
                <div className="rounded-xl border border-slate-200 bg-slate-50 px-3 py-2 font-mono text-[11px] text-slate-600 dark:border-slate-800 dark:bg-slate-950 dark:text-slate-400">
                  OSS Bundle: {proc.artifact_bundle_uri}
                </div>
              )}
              {files.length ? (
                <div className="space-y-2">
                  {files.map((f) => (
                    <div
                      key={f.path}
                      className="flex items-center justify-between gap-3 rounded-xl border border-slate-200 bg-slate-50/70 px-3.5 py-2.5 dark:border-slate-800 dark:bg-slate-950/60"
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-1.5 font-mono text-xs font-semibold">
                          <FileCode2 className="h-3.5 w-3.5 shrink-0 text-blue-500" />
                          <span className="truncate">{f.path}</span>
                        </div>
                        <div className="mt-0.5 font-mono text-[11px] text-slate-500">
                          {fmtBytes(f.size_bytes)} · {f.content_type}
                          {f.is_binary ? ' · 二进制' : ''}
                        </div>
                      </div>
                      <button
                        onClick={() =>
                          downloadWithAuth(
                            `/api/v1/processes/${proc.process_id}/files/raw?path=${encodeURIComponent(f.path)}&download=1`,
                            f.path.split('/').pop() || 'artifact'
                          )
                        }
                        className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-slate-200 bg-white px-2.5 py-1 text-xs font-semibold hover:border-blue-500 hover:text-blue-600 dark:border-slate-700 dark:bg-slate-900"
                      >
                        <Download className="h-3.5 w-3.5" />
                        下载
                      </button>
                    </div>
                  ))}
                </div>
              ) : (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
                  暂无归档文件。
                </div>
              )}
            </div>
          )}

          {tab === 'checkpoint' && (
            <div className="space-y-3">
              {procApprovals.map((a) => (
                <div
                  key={a.request_id}
                  className="space-y-2.5 rounded-xl border border-amber-300 bg-amber-50/70 p-4 dark:border-amber-700/60 dark:bg-amber-950/30"
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="font-mono text-xs font-bold">
                      {a.action_kind} · {a.worker_model}
                    </span>
                    <StatusPill state="waiting_approval" labelOverride={a.reason} />
                  </div>
                  <pre className="max-h-40 overflow-auto rounded-lg bg-slate-950 p-3 font-mono text-[11px] text-slate-100">
                    {a.payload}
                    {a.diff_preview ? `\n--- DIFF ---\n${a.diff_preview}` : ''}
                  </pre>
                  {canWrite && (
                    <div className="flex gap-2">
                      <button
                        onClick={() => handleDecide(a.request_id, 'approve')}
                        className="rounded-lg bg-emerald-600 px-3 py-1.5 text-xs font-semibold text-white hover:bg-emerald-700"
                      >
                        批准继续
                      </button>
                      <button
                        onClick={() => handleDecide(a.request_id, 'reject')}
                        className="rounded-lg border border-slate-300 bg-white px-3 py-1.5 text-xs font-semibold hover:bg-slate-100 dark:border-slate-700 dark:bg-slate-800"
                      >
                        驳回返工
                      </button>
                      <button
                        onClick={() => handleDecide(a.request_id, 'terminate')}
                        className="rounded-lg border border-red-300 bg-red-50 px-3 py-1.5 text-xs font-semibold text-red-700 dark:border-red-800 dark:bg-red-950 dark:text-red-300"
                      >
                        终止任务
                      </button>
                    </div>
                  )}
                </div>
              ))}
              {proc.checkpoint ? (
                <div className="rounded-xl border border-slate-200 bg-slate-50 p-4 dark:border-slate-800 dark:bg-slate-950">
                  <div className="font-mono text-[11px] font-semibold text-slate-500">
                    Checkpoint #{proc.checkpoint.step_index} · {fmtTime(proc.checkpoint.timestamp || proc.checkpoint.saved_at)}
                  </div>
                  <div className="mt-1.5 text-xs text-slate-800 dark:text-slate-200">{proc.checkpoint.summary}</div>
                </div>
              ) : (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
                  暂无已保存的检查点。
                </div>
              )}
            </div>
          )}

          {tab === 'audit' && (
            <div className="space-y-2">
              {procAudits.length ? (
                procAudits.slice(0, 60).map((r) => (
                  <div
                    key={r.seq}
                    className="rounded-xl border border-slate-200 bg-slate-50 p-3 dark:border-slate-800 dark:bg-slate-950"
                  >
                    <div className="flex justify-between font-mono text-[11px]">
                      <span className="font-bold">#{r.seq} {String((r.event as { kind?: string }).kind || 'event')}</span>
                      <span className="text-slate-500">{fmtTime(r.timestamp)} · {r.actor}</span>
                    </div>
                    <div className="mt-1 break-all font-mono text-[11px] text-slate-500">
                      {JSON.stringify(r.event).slice(0, 260)}
                    </div>
                  </div>
                ))
              ) : (
                <div className="rounded-xl border border-dashed border-slate-300 p-8 text-center text-xs text-slate-500 dark:border-slate-700">
                  暂无关联审计记录。
                </div>
              )}
            </div>
          )}
        </div>
      </aside>
    </div>
  );
};
