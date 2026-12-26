import { useEffect, useMemo, useRef, useState } from "react";
import { useLingui } from "@lingui/react";
import { listen } from "@tauri-apps/api/event";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import { reviewMessages as m } from "../../i18n/messages/review";
import { diffMessages } from "../../i18n/messages/diff";
import { translate } from "../../i18n/translate";
import { markReviewed, prepareUntracked, reviewCopyPatches, reviewSnapshot, takePendingReview, validateReview,
  type ReviewRequest, type ReviewSnapshot } from "../../lib/review/ipc";
import { buildReviewContext, planReviewCopy } from "../../lib/review/context";
import { initialReviewSelection, reviewScope } from "../../lib/review/selection";
import { ReviewFiles } from "./ReviewFiles";
import { ReviewPatch } from "./ReviewPatch";
import { ComparisonLabel, isReviewStart, ReviewStart, useReviewConfirmation } from "./ReviewStart";
import { ReviewEmpty } from "./ReviewEmpty";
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
  const [resetId, setResetId] = useState<string | null>(null);
  const reset = useReviewConfirmation(resetId != null && resetId === snapshot?.id, busy, () => setResetId(null));
  const dirty = request?.kind === "range" && (base !== request.base || head !== request.head);
  const invalid = request?.kind === "range" && (!base.trim() || !head.trim());
  const rangeDraft = request?.kind === "range" && !request.base;
  const first = snapshot != null && isReviewStart(snapshot);
  const activeMode = request?.kind === "fromQueue"
    ? request.worktree ? "worktree" : "sinceReviewed" : request?.kind;
  const empty = snapshot != null && !snapshot.files.length;
  function editRange(field: "base" | "head", value: string) {
    setResetId(null); setNotice(null);
    if (field === "base") setBase(value); else setHead(value);
  }
  const [query, setQuery] = useState("");
  const refreshFrom = useRef<{
    request: ReviewRequest; snapshot: ReviewSnapshot; selected: Set<string>; active: string | null;
  } | null>(null);
  const scope = useMemo(() => reviewScope(snapshot?.files ?? [], query, selected), [snapshot, query, selected]);
  // Filtering narrows clipboard scope. A baseline always covers the whole
  // commit interval, including unchecked paths and files hidden by a query.
  const hiddenByFilter = (snapshot?.files.length ?? 0) - scope.visible.length;
  function changeFilter(value: string) {
    setNotice(null); setResetId(null); setQuery(value);
  }
  const shown = scope.visible.find(f => f.id === active)
    ?? scope.visible.find(f => f.group !== "untracked");

  function refresh() {
    if (!request || busy || invalid) return;
    if (request.kind === "fromQueue" && (snapshot?.mode === "targetChanged" || !snapshot)) {
      choose(request.worktree ? "worktree" : "sinceReviewed");
      return;
    }
    if (request.kind === "latest" && error) {
      setRequest({ kind: "sinceReviewed", repoPath: request.repoPath });
      return;
    }
    if (dirty && request.kind === "range") {
      setNotice(null);
      setRequest({ ...request, base, head });
      return;
    }
    if (snapshot && request) refreshFrom.current = { request, snapshot, selected, active };
    setNotice(null);
    setNonce(n => n + 1);
  }

  function choose(kind: "sinceReviewed" | "latest" | "worktree" | "range") {
    if (!request || busy) return;
    const { repoPath } = request;
    setNotice(null);
    if (kind === "latest") {
      if (snapshot?.liveHead) setRequest({ kind, repoPath, head: snapshot.liveHead });
    } else if (kind === "range") {
      // Don't submit a speculative HEAD~1, which fails on a root commit.
      const from = first ? "" : base;
      const to = first ? snapshot?.liveHead ?? "HEAD" : head;
      setBase(from); setHead(to);
      setRequest({ kind, repoPath, base: from, head: to });
    } else setRequest({ kind, repoPath });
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
            setBase(pending.kind === "range" ? pending.base : "HEAD~1");
            setHead(pending.kind === "range" ? pending.head : "HEAD");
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
    setResetId(null);
    setSnapshot(null); setError(null); setActive(null); setSelected(new Set()); setBusy(false);
    if (!request || (request.kind === "range" && !request.base)) return;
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

  async function prepare(fileId: string, select: boolean) {
    if (!snapshot || busy) return;
    const id = generation.current;
    setBusy(true); setNotice(i18n._(m.loadingFile)); setError(null);
    try {
      const file = await prepareUntracked(snapshot.id, fileId);
      if (id !== generation.current) return;
      if (file.id !== fileId || file.untrackedState) throw new Error("Unexpected review file");
      setSnapshot({ ...snapshot, files: snapshot.files.map(f => f.id === fileId ? file : f) });
      if (select) setSelected(prev => new Set(prev).add(fileId));
      else setActive(fileId);
    } catch (e) { if (id === generation.current) setError(String(e)); }
    finally { if (id === generation.current) { setBusy(false); setNotice(null); } }
  }

  async function copy() {
    if (!snapshot || busy || dirty || !scope.copyIds.size) return;
    const id = generation.current;
    setBusy(true); setNotice(null); setError(null);
    try {
      const plan = planReviewCopy(snapshot, scope.copyIds);
      const patches = await reviewCopyPatches(snapshot.id, [...plan.patchIds]);
      const text = await buildReviewContext(plan, async file => {
        if (!patches[file]) throw new Error("Selected patch is unavailable. Refresh the review.");
        return patches[file];
      });
      // Metadata can describe selected files even when their patch was omitted.
      await validateReview(snapshot.id, plan.files.map(f => f.id));
      if (id !== generation.current) return;
      await writeText(text);
      if (id === generation.current) setNotice(i18n._(m.copied));
    } catch (e) { if (id === generation.current) setError(String(e)); }
    finally { if (id === generation.current) setBusy(false); }
  }
  const reconnect = snapshot?.baselineStatus === "repository_changed"
    && snapshot.baseline?.head === snapshot.head && snapshot.canResetBaseline;
  async function mark(resetFrom: string | null = null) {
    if (!snapshot || busy || dirty || hiddenByFilter) return;
    if (resetFrom === null ? !snapshot.canMarkReviewed : resetId !== snapshot.id || !snapshot.canResetBaseline) return;
    const id = generation.current;
    setBusy(true); setError(null);
    try {
      await markReviewed(snapshot.id, resetFrom);
      if (id !== generation.current) return;
      setNotice(i18n._(first ? m.startSaved : reconnect ? m.reconnected : resetFrom ? m.moved : m.saved));
      setRequest({ kind: "sinceReviewed", repoPath: snapshot.repoPath });
    } catch (e) {
      if (id === generation.current) {
        setError(String(e)); setResetId(null);
        // A failed start must never leave a stale confirmation available.
        if (first) setSnapshot(null);
      }
    }
    finally { if (id === generation.current) setBusy(false); }
  }
  const modes = { sinceReviewed: m.since, range: m.range, worktree: m.worktree,
    ...(request?.kind === "latest" ? { latest: m.latestTab } : {}) };
  return <div className="review-shell">
    <header className="review-header">
      <div><span className="review-eyebrow">gitwink / {i18n._(m.title)}</span>
        <h1 title={snapshot?.repoName}>{snapshot?.repoName ?? request?.repoPath.split(/[\\/]/).pop() ?? "gitwink"}</h1>
        {snapshot && <div className="review-branch" title={snapshot.branch}>
          <span>{snapshot.branch.replace(/^refs\/heads\//, "")}</span>
          <ComparisonLabel snapshot={snapshot} />
        </div>}
      </div>
      <div className="review-actions">
        <button onClick={refresh} disabled={!request || busy || invalid}>{i18n._(error ? request?.kind === "latest" ? m.chooseAgain : m.retry : m.refresh)}</button>
        {snapshot && !empty && <button onClick={() => void copy()} disabled={!scope.copyIds.size || busy || dirty}>{translate(i18n, m.copyCount, { count: scope.copyIds.size })}</button>}
        {!first && snapshot?.canMarkReviewed && <button className="review-primary" onClick={() => void mark()} disabled={busy || dirty || hiddenByFilter > 0}>
          {i18n._(m.mark)}</button>}
      </div>
    </header>
    {!first && snapshot?.mode !== "targetChanged" && <nav className="review-tabs" aria-label={i18n._(m.title)}>
      {Object.entries(modes).map(([kind, label]) => <button key={kind} disabled={!request || busy}
        aria-pressed={activeMode === kind} className={activeMode === kind ? "active" : ""}
        onClick={() => { if (activeMode !== kind) choose(kind as Exclude<ReviewRequest["kind"], "fromQueue">); }}>
        {i18n._(kind === "sinceReviewed" && (snapshot?.baselineStatus === "missing" || rangeDraft || request?.kind === "latest") ? m.back : label)}</button>)}
    </nav>}
    {request?.kind === "range" && <form className="review-range" onSubmit={e => { e.preventDefault(); refresh(); }}>
      <label>{i18n._(m.base)}<input autoFocus={rangeDraft} disabled={busy} value={base} onChange={e => editRange("base", e.target.value)} required maxLength={512} /></label>
      <span>→</span><label>{i18n._(m.head)}<input disabled={busy} value={head} onChange={e => editRange("head", e.target.value)} required maxLength={512} /></label>
      <button disabled={busy || invalid}>{i18n._(m.compare)}</button>
    </form>}
    {dirty && !rangeDraft && <div role="status" className="review-notice">{i18n._(m.applyDraft)}</div>}
    {!dirty && hiddenByFilter > 0 && (snapshot?.canMarkReviewed || snapshot?.canResetBaseline) &&
      <div className="review-notice review-baseline" role="status">
        <span>{translate(i18n, m.filteredRange, { count: hiddenByFilter })}</span>
        <button disabled={busy} onClick={() => changeFilter("")}>{i18n._(m.showRange)}</button>
      </div>}
    {!dirty && hiddenByFilter === 0 && snapshot?.canResetBaseline && snapshot.baseline && snapshot.head &&
      <div className="review-notice review-baseline" role="status">
        {resetId === snapshot.id ? <>
          <span>{reconnect ? translate(i18n, m.confirmReconnect, { head: snapshot.head.slice(0, 10) })
            : translate(i18n, m.confirmMove, {
            from: snapshot.baseline.head.slice(0, 10), to: snapshot.head.slice(0, 10),
          })}</span>
          <button ref={reset.cancel} disabled={busy} onClick={() => setResetId(null)}>{i18n._(m.cancel)}</button>
          <button disabled={busy} onClick={() => void mark(snapshot.baseline!.head)}>{i18n._(reconnect ? m.connect : m.replaceBaseline)}</button>
        </> : <>
          <span>{i18n._(reconnect ? m.newClone : snapshot.baselineStatus === "ready" ? m.differentBase : m.diverged)}</span>
          {snapshot.baselineStatus === "ready" && <button disabled={busy} onClick={() => {
            setNotice(null); setRequest({ kind: "sinceReviewed", repoPath: snapshot.repoPath });
          }}>{i18n._(m.includeEarlier)}</button>}
          <button ref={reset.trigger} disabled={busy} onClick={() => setResetId(snapshot.id)}>{i18n._(reconnect ? m.reconnect : m.moveBaseline)}</button>
        </>}
      </div>}
    {notice && <div className="review-notice" role="status">{notice}</div>}
    {error && <div className="review-error" role="alert">{i18n._(m.failed)}<pre>{error}</pre></div>}
    <div className="review-body">{snapshot && first
      ? <ReviewStart key={snapshot.id} snapshot={snapshot} busy={busy} onChoose={choose} onStart={() => mark()} />
      : snapshot && empty ? <ReviewEmpty key={snapshot.id} snapshot={snapshot} busy={busy}
          reconnect={!!reconnect} refresh={refresh} onWorktree={() => choose("worktree")} />
      : snapshot ? <>
      <ReviewFiles onPrepare={prepare} files={snapshot.files} visible={scope.visible} busy={busy} hidden={scope.hidden}
        active={shown?.id ?? null} onOpen={setActive} selected={selected} query={query}
        onQuery={changeFilter}
        onSelect={ids => { setNotice(null); setSelected(ids); }} />
      <ReviewPatch key={snapshot.id + ":" + shown?.id} snapshot={snapshot} file={shown} />
    </> : !error && <div className="review-empty" role="status">{i18n._(rangeDraft ? m.rangePrompt : diffMessages.loading)}</div>}</div>
    <footer className="review-footer"><span>{i18n._(m.readonly)}</span>
      {snapshot && <span>{translate(i18n, m.snapshot, { time: new Date(snapshot.createdAt * 1000).toLocaleTimeString(i18n.locale) })}</span>}
    </footer>
  </div>;
}
