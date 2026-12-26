import { useEffect, useMemo, useRef, useState } from "react";
import { useLingui } from "@lingui/react";
import { listen } from "@tauri-apps/api/event";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { reviewMessages as m } from "../../i18n/messages/review";
import { diffMessages } from "../../i18n/messages/diff";
import { translate } from "../../i18n/translate";
import { markReviewed, reviewCopyPatches, reviewSnapshot, takePendingReview, validateReview,
  type ReviewRequest, type ReviewSnapshot } from "../../lib/review/ipc";
import { buildReviewContext } from "../../lib/review/context";
import { initialReviewSelection, reviewScope } from "../../lib/review/selection";
import { ReviewFiles } from "./ReviewFiles";
import { ReviewPatch } from "./ReviewPatch";
import "./review.css";
import "../diffFeedback.css";

export function ReviewApp() {
  const { i18n } = useLingui();
  const [request, setRequest] = useState<ReviewRequest | null>(null);
  const [snapshot, setSnapshot] = useState<ReviewSnapshot | null>(null);
  const [nonce, setNonce] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [selected, setSelected] = useState(new Set<string>());
  const [active, setActive] = useState<string | null>(null);
  const [base, setBase] = useState("HEAD~1");
  const [head, setHead] = useState("HEAD");
  const generation = useRef(0);
  const [query, setQuery] = useState("");
  const refreshFrom = useRef<{
    request: ReviewRequest; snapshot: ReviewSnapshot; selected: Set<string>; active: string | null;
  } | null>(null);
  const scope = useMemo(() => reviewScope(snapshot?.files ?? [], query, selected), [snapshot, query, selected]);
  const shown = scope.visible.find(f => f.id === active)
    ?? scope.visible.find(f => f.group !== "untracked");

  function refresh() {
    if (snapshot && request) refreshFrom.current = { request, snapshot, selected, active };
    setNotice(null);
    setNonce(n => n + 1);
  }

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    let draining = false;
    let again = false;
    const drain = async () => {
      if (draining) { again = true; return; }
      draining = true;
      try {
        do {
          again = false;
          const pending = await takePendingReview();
          if (!cancelled && pending) {
            setRequest(pending); setNotice(null);
            if (pending.kind === "range") { setBase(pending.base); setHead(pending.head); }
          }
        } while (again && !cancelled);
      } catch (e) { if (!cancelled) setError(String(e)); }
      finally { draining = false; }
    };
    void listen("review://pending", () => void drain()).then(un => {
      if (cancelled) { un(); return; }
      unlisten = un; void drain();
    }).catch(e => { if (!cancelled) setError(String(e)); });
    return () => { cancelled = true; unlisten?.(); };
  }, []);

  useEffect(() => {
    const id = ++generation.current;
    setSnapshot(null); setError(null); setActive(null); setSelected(new Set()); setBusy(false);
    if (!request) return;
    const prior = refreshFrom.current;
    if (prior?.request !== request) { refreshFrom.current = null; setQuery(""); }
    void reviewSnapshot(request).then(s => {
      if (id !== generation.current) return;
      const restore = prior?.request === request && prior.snapshot.identity === s.identity
        && prior.snapshot.repoPath === s.repoPath && prior.snapshot.branch === s.branch && prior.snapshot.mode === s.mode;
      const initial = initialReviewSelection(s.files, restore ? prior : undefined);
      if (!restore) setQuery("");
      refreshFrom.current = null;
      setSnapshot(s); setSelected(initial.selected); setActive(initial.active);
    }).catch(e => { if (id === generation.current) setError(String(e)); });
    return () => { generation.current++; };
  }, [request, nonce]);

  async function copy() {
    if (!snapshot || busy || !scope.copyIds.size) return;
    const id = generation.current;
    setBusy(true); setNotice(null); setError(null);
    try {
      await validateReview(snapshot.id);
      const ids = scope.visible.filter(f => scope.copyIds.has(f.id) && !f.isBinary && f.insertions + f.deletions <= 1200).slice(0, 32).map(f => f.id);
      const patches = await reviewCopyPatches(snapshot.id, ids);
      const text = await buildReviewContext(snapshot, scope.copyIds, async file => {
        if (!patches[file]) throw new Error("Selected patch is unavailable. Refresh the review.");
        return patches[file];
      });
      await validateReview(snapshot.id);
      if (id !== generation.current) return;
      await writeText(text);
      setNotice(i18n._(m.copied));
    } catch (e) { if (id === generation.current) setError(String(e)); }
    finally { if (id === generation.current) setBusy(false); }
  }
  async function mark() {
    if (!snapshot) return;
    const id = generation.current;
    setBusy(true); setError(null);
    try {
      await markReviewed(snapshot.id);
      if (id !== generation.current) return;
      setNotice(i18n._(m.saved));
      setRequest({ kind: "sinceReviewed", repoPath: snapshot.repoPath });
    } catch (e) { if (id === generation.current) setError(String(e)); }
    finally { if (id === generation.current) setBusy(false); }
  }
  const modes = { sinceReviewed: m.since, range: m.range, worktree: m.worktree };
  return <div className="review-shell">
    <header className="review-header">
      <div><span className="review-eyebrow">gitwink / {i18n._(m.title)}</span>
        <h1>{snapshot?.repoName ?? request?.repoPath.split(/[\\/]/).pop() ?? "gitwink"}</h1>
        {snapshot && <div className="review-branch">{snapshot.branch.replace(/^refs\/heads\//, "")}</div>}
      </div>
      <div className="review-actions">
        <button onClick={refresh} disabled={!request || busy}>{i18n._(m.refresh)}</button>
        <button onClick={() => void copy()} disabled={!snapshot || !scope.copyIds.size || busy}>{translate(i18n, m.copyCount, { count: scope.copyIds.size })}</button>
        {snapshot?.canMarkReviewed && <button className="review-primary" onClick={() => void mark()} disabled={busy}>
          {i18n._(snapshot.baselineStatus === "missing" && snapshot.mode === "sinceReviewed" ? m.start : m.mark)}</button>}
      </div>
    </header>
    <nav className="review-tabs" aria-label={i18n._(m.title)}>
      {Object.entries(modes).map(([kind, label]) => <button key={kind} disabled={!request || busy}
        aria-pressed={request?.kind === kind} className={request?.kind === kind ? "active" : ""}
        onClick={() => { if (request) { setNotice(null); setRequest(kind === "range"
          ? { kind, repoPath: request.repoPath, base, head } : { kind: kind as "sinceReviewed" | "worktree", repoPath: request.repoPath }); } }}>
        {i18n._(label)}</button>)}
    </nav>
    {request?.kind === "range" && <form className="review-range" onSubmit={e => { e.preventDefault(); setRequest({ ...request, base, head }); }}>
      <label>{i18n._(m.base)}<input value={base} onChange={e => setBase(e.target.value)} required maxLength={512} /></label>
      <span>→</span><label>{i18n._(m.head)}<input value={head} onChange={e => setHead(e.target.value)} required maxLength={512} /></label>
      <button disabled={busy}>{i18n._(m.compare)}</button>
    </form>}
    {snapshot?.mode === "sinceReviewed" && snapshot.baselineStatus !== "ready" &&
      <div className="review-notice">{i18n._(snapshot.baselineStatus === "missing" ? m.missing : m.diverged)}</div>}
    {notice && <div className="review-notice" role="status">{notice}</div>}
    {error && <div className="review-error" role="alert">{i18n._(m.failed)}<pre>{error}</pre></div>}
    <div className="review-body">{snapshot ? <>
      <ReviewFiles files={snapshot.files} visible={scope.visible} busy={busy} hidden={scope.hidden}
        active={shown?.id ?? null} onOpen={setActive} selected={selected} query={query}
        onQuery={value => { setNotice(null); setQuery(value); }}
        onSelect={ids => { setNotice(null); setSelected(ids); }} />
      <ReviewPatch key={snapshot.id + ":" + shown?.id} snapshot={snapshot} file={shown} />
    </> : !error && <div className="review-empty" role="status">{i18n._(diffMessages.loading)}</div>}</div>
    <footer className="review-footer"><span>{i18n._(m.readonly)}</span>
      {snapshot && <span>{translate(i18n, m.snapshot, { time: new Date(snapshot.createdAt * 1000).toLocaleTimeString(i18n.locale) })}</span>}
    </footer>
  </div>;
}
