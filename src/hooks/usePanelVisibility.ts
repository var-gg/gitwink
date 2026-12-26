import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

/** Tauri may hide a persistent WebView without changing document.hidden.
 * Losing focus alone (e.g. a pinned panel) must not pause visible work. */
export function usePanelVisibility(): boolean {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    let disposed = false;
    let nativeVisible: boolean | null = null;
    let unlisten: (() => void) | undefined;
    const sync = () => {
      if (!disposed) setVisible(nativeVisible === true && !document.hidden);
    };
    document.addEventListener("visibilitychange", sync);
    void (async () => {
      try {
        unlisten = await listen<boolean>("panel://visibility", ({ payload }) => {
          nativeVisible = payload;
          sync();
        });
        if (disposed) {
          unlisten();
          return;
        }
        const initial = await getCurrentWindow().isVisible();
        nativeVisible ??= initial;
      } catch {
        // Even if native visibility is unavailable, honor document events.
        nativeVisible ??= true;
      }
      sync();
    })();
    return () => {
      disposed = true;
      document.removeEventListener("visibilitychange", sync);
      unlisten?.();
    };
  }, []);
  return visible;
}
