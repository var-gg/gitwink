import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

interface IntroFrame {
  revision: number;
  token: number | null;
  pending: boolean;
  shortcut: string | null;
}

/** Register before declaring the panel ready. A delayed ready response
 * must never undo a control request or a more recent hide/summon. */
export function usePanelIntroduction(onSeen: () => void) {
  const [frame, setFrame] = useState<IntroFrame | null>(null);
  const [dismissed, setDismissed] = useState<number | null>(null);
  const attempted = useRef<number | null>(null);
  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | undefined;
    const apply = (next: IntroFrame) => {
      if (disposed || !next) return;
      setFrame(prev => prev && next.revision <= prev.revision ? prev : next);
    };
    void (async () => {
      try {
        unlisten = await listen<IntroFrame>("panel://introduction", e => apply(e.payload));
        if (disposed) { unlisten(); return; }
        apply(await invoke<IntroFrame>("panel_ready"));
      } catch {
        // Never attempt an automatic show without a working listener.
        apply({ revision: -1, token: null, pending: false, shortcut: null });
      }
    })();
    return () => { disposed = true; unlisten?.(); };
  }, []);

  const painted = useCallback((token: number) => {
    if (attempted.current === token) return;
    attempted.current = token;
    void invoke<boolean>("acknowledge_panel_intro", { token })
      .then(accepted => { if (accepted) onSeen(); })
      .catch(() => {}); // A new explicit summon gets a new token and retries.
  }, [onSeen]);

  const token = frame?.token;
  return {
    offer: token != null && token !== dismissed ? { token, shortcut: frame!.shortcut } : null,
    allowSearchTip: !!frame && !frame.pending && token == null,
    painted,
    dismiss: () => {
      if (token == null) return;
      painted(token); // Direct interaction also proves the hint was visible.
      setDismissed(token);
    },
  };
}
