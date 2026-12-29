import { useEffect, useRef, useState } from 'react';
import { Check, Copy } from 'lucide-react';

export function TokenDialog({ id, token, node, dismiss }: { id: string; token: string; node?: boolean; dismiss: () => void }) {
  const ref = useRef<HTMLDialogElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const [status, setStatus] = useState('');
  useEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => dialog.close();
  }, []);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(token);
      setStatus('已复制，请妥善保存');
    } catch {
      input.current?.focus();
      input.current?.select();
      setStatus('浏览器无法自动复制，请手动复制选中的内容');
    }
  };
  return <dialog ref={ref} aria-labelledby="token-title" onCancel={e => e.preventDefault()}
    className="ui-panel m-auto max-h-[90dvh] w-[min(30rem,92vw)] space-y-5 p-6 text-inherit shadow-xl backdrop:bg-slate-950/50">
    <h2 id="token-title" className="text-lg font-semibold">保存访问令牌</h2>
    {node ? <p className="ui-muted break-all">将令牌保存到节点 <strong>{id}</strong> 的环境变量 <code>AIMP_NODE_TOKEN</code>。仅用于该节点连接内核，关闭后无法再次查看。</p>
      : <p className="ui-muted break-all">账号 <strong>{id}</strong> 可使用该令牌登录控制台或连接 MCP。关闭后无法再次查看。</p>}
    <textarea ref={input} readOnly spellCheck={false} rows={3} aria-label="新访问令牌" className="ui-input break-all font-mono" value={token} />
    <p role="status" className="ui-muted">{status}</p>
    <div className="flex flex-wrap justify-end gap-3">
      <button className="ui-btn" onClick={copy}><Copy className="size-4" />复制令牌</button>
      <button className="ui-primary" onClick={dismiss}><Check className="size-4" />已保存，关闭</button>
    </div>
  </dialog>;
}
