import { useEffect, useState } from "react";
import { allocateHistoryDemandId } from "../lib/searchDemand";
import {
  requestSearchWindow,
  releaseSearchWindow,
  onTimelineInvalidated,
  type SearchWindowStatus,
} from "../lib/ipc";

type WindowResult = "pending" | "error" | SearchWindowStatus;

interface SearchWindowOptions {
  active: boolean;
  paused?: boolean;
  repoIds: number[] | null;
  scopeKey: string;
  windowDays: number | null;
  refreshNonce: number;
}

/** One Git demand per date and repository scope, never per keystroke or
 * author. An active search can display its cached page while the missing
 * rows are read. The timeline pins a new generation after the fill. */
export function useSearchWindow({
  active, paused, repoIds, scopeKey, windowDays, refreshNonce,
}: SearchWindowOptions) {
  const [retry, setRetry] = useState(0);
  const [epoch, setEpoch] = useState(0);
  const [fullScope, setFullScope] = useState<string | null>(null);
  const [result, setResult] = useState<{ key: string; value: WindowResult } | null>(null);
  const scope = active && windowDays != null && repoIds?.length !== 0
    ? JSON.stringify([scopeKey, windowDays]) : null;
  const verifyAll = scope != null && scope === fullScope;
  const key = scope && !verifyAll && !paused ? JSON.stringify([scope, refreshNonce, retry]) : null;

  useEffect(() => {
    if (!verifyAll) setFullScope(null);
  }, [scope, verifyAll]);

  useEffect(() => {
    if (!scope || verifyAll || paused) return;
    let disposed = false;
    let stop: (() => void) | undefined;
    void onTimelineInvalidated(() => {
      if (!disposed) setRetry(n => n + 1);
    }).then(off => {
      if (disposed) off();
      else stop = off;
    }).catch(() => {});
    return () => { disposed = true; stop?.(); };
  }, [scope, verifyAll, paused]);

  useEffect(() => {
    if (key == null || windowDays == null) {
      setResult(null);
      return;
    }
    const demandId = allocateHistoryDemandId();
    let disposed = false;
    let started = false;
    setResult({ key, value: "pending" });
    const timer = window.setTimeout(() => {
      started = true;
      void requestSearchWindow(repoIds, windowDays, demandId)
        .then(status => {
          if (disposed) return;
          setResult({ key, value: status });
          setEpoch(n => n + 1);
        })
        .catch(() => {
          if (!disposed) setResult({ key, value: "error" });
        });
    }, 140);
    return () => {
      disposed = true;
      window.clearTimeout(timer);
      if (started) void releaseSearchWindow(demandId).catch(() => {});
    };
    // The semantic key includes repository identities and availability.
    // Recreated arrays must not restart a live Git walk.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  const current = key == null ? null : result?.key === key ? result.value : "pending";
  const notice = current && typeof current !== "string" &&
    !current.unavailableRepos && !current.limitedRepos ? null : current;
  return {
    epoch, notice, verifyAll,
    retry: () => setRetry(n => n + 1),
    checkFull: () => setFullScope(scope),
  };
}
