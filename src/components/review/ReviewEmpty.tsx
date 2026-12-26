import { useState } from "react";
import { useLingui } from "@lingui/react";
import { reviewMessages as m } from "../../i18n/messages/review";
import { queueMessages as q } from "../../i18n/messages/queue";
import { reviewHistory, type ReviewHistory, type ReviewSnapshot } from "../../lib/review/ipc";

export function ReviewEmpty({ snapshot: s, busy, reconnect, refresh, onWorktree }: {
  snapshot: ReviewSnapshot;
  busy: boolean;
  reconnect: boolean;
  refresh: () => void;
  onWorktree: () => void;
}) {
  const { i18n } = useLingui();
  const [history, setHistory] = useState<ReviewHistory | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  async function showHistory() {
    setLoading(true); setError(null);
    try { setHistory(await reviewHistory(s.id)); }
    catch (e) { setError(String(e)); }
    finally { setLoading(false); }
  }
  if (s.mode === "targetChanged") return <main className="review-empty" role="alert">
    <p>{i18n._(q.moved)}</p>
    <p><code>{s.branch} · {s.liveHead?.slice(0, 10) ?? i18n._(q.unborn)}</code></p>
    <button disabled={busy} onClick={refresh}>{i18n._(m.chooseAgain)}</button>
  </main>;
  if (reconnect) return null;
  const since = s.mode === "sinceReviewed";
  const reverted = since && s.baselineStatus === "ready" && s.base !== s.head;
  return <main className="review-empty">
    <p role="status">{i18n._(s.mode === "worktree" ? m.noWork : !since ? m.noChanges :
      s.baselineStatus !== "ready" ? m.diverged : reverted ? m.cancelledOut : m.upToDate)}</p>
    {reverted && !history && <button disabled={busy || loading} onClick={() => void showHistory()}>
      {i18n._(loading ? q.loading : q.showHistory)}
    </button>}{" "}
    {since && <button disabled={busy} onClick={onWorktree}>{i18n._(m.current)}</button>}
    {error && <p role="alert">{error}</p>}
    {history && <div className="review-intervening">
      {history.commits.map(commit => <div key={commit.hash}>
        <code title={commit.hash}>{commit.hash.slice(0, 10)}</code> {commit.subject}
      </div>)}
      {history.truncated && <p>{i18n._(q.limit)}</p>}
    </div>}
  </main>;
}
