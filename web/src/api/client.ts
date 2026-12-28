let onUnauthorizedCb: (() => void) | null = null;

export function setOnUnauthorized(cb: () => void) {
  onUnauthorizedCb = cb;
}

export function getStoredToken(): string {
  return sessionStorage.getItem('aimp_token') || '';
}

export async function apiFetch(url: string, opts: RequestInit = {}): Promise<Response> {
  const tok = getStoredToken();
  const headers = new Headers(opts.headers || {});
  if (tok && !headers.has('Authorization')) {
    headers.set('Authorization', `Bearer ${tok}`);
  }
  const resp = await fetch(url, {
    credentials: 'same-origin',
    ...opts,
    headers,
  });
  if (resp.status === 401) {
    onUnauthorizedCb?.();
    throw new Error('401 Unauthorized');
  }
  return resp;
}

export async function apiJson<T>(url: string, opts: RequestInit = {}): Promise<T> {
  const resp = await apiFetch(url, opts);
  const text = await resp.text();
  let data: unknown = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!resp.ok) {
    const msg =
      data && typeof data === 'object' && 'error' in data
        ? String((data as { error: unknown }).error)
        : `HTTP ${resp.status}`;
    throw new Error(msg);
  }
  return data as T;
}

export async function downloadWithAuth(url: string, filename: string): Promise<void> {
  const resp = await apiFetch(url);
  if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
  const blob = await resp.blob();
  const blobUrl = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = blobUrl;
  a.download = filename;
  document.body.appendChild(a);
  a.click();
  a.remove();
  setTimeout(() => URL.revokeObjectURL(blobUrl), 2500);
}

export function fmtBytes(n?: number | null): string {
  if (!n || n <= 0) return '0 B';
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  return `${(n / (1024 * 1024)).toFixed(2)} MB`;
}

export function fmtTime(iso?: string | null): string {
  if (!iso) return '-';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return d.toLocaleTimeString('zh-CN', { hour12: false });
}

export function fmtDateTime(iso?: string | null): string {
  if (!iso) return '-';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  return `${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')} ${d.toLocaleTimeString('zh-CN', { hour12: false })}`;
}

export function isSmokeTestGraph(title = ''): boolean {
  const t = title.toLowerCase();
  return (
    t.startsWith('parallel-shell-lock') ||
    t.startsWith('phase6-cost-stream') ||
    t.startsWith('autonomous-coding-worktree') ||
    t.startsWith('demo-') ||
    t.includes('smoke-test')
  );
}

export function extractHtmlDocument(raw?: string | null): string | null {
  if (!raw) return null;
  const lower = raw.toLowerCase();
  let start = lower.indexOf('<!doctype html');
  if (start === -1) start = lower.indexOf('<html');
  if (start === -1) return null;
  const endRel = lower.slice(start).lastIndexOf('</html>');
  if (endRel === -1) return null;
  return raw.slice(start, start + endRel + 7).trim();
}

export function stripNodePrefix(raw?: string | null): string {
  if (!raw) return '';
  const trimmed = raw.trimStart();
  if (trimmed.startsWith('[')) {
    const end = trimmed.indexOf(']');
    if (end > 0 && end <= 64 && !trimmed.slice(0, end).includes('\n')) {
      return trimmed.slice(end + 1).trimStart();
    }
  }
  return raw;
}
