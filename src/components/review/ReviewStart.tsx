import { useEffect, useRef, useState } from "react";
import { useLingui } from "@lingui/react";
import { reviewMessages as m } from "../../i18n/messages/review";
import { translate } from "../../i18n/translate";
import type { ReviewSnapshot } from "../../lib/review/ipc";
import "./reviewStart.css";

export function isReviewStart(snapshot: ReviewSnapshot) {
  return snapshot.mode === "sinceReviewed" &&
    ["missing", "unborn", "detached"].includes(snapshot.baselineStatus);
}

type Choice = "latest" | "worktree" | "range";

function ChoiceIcon({ kind }: { kind: Choice }) {
  return <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
    {kind === "latest" ? <><path d="M2 12h5m10 0h5" /><circle cx="12" cy="12" r="5" /></>
      : kind === "worktree" ? <path d="M2.5 7V5.5A1.5 1.5 0 0 1 4 4h5l2 3h9a1.5 1.5 0 0 1 1.5 1.5v10A1.5 1.5 0 0 1 20 20H4a1.5 1.5 0 0 1-1.5-1.5V7Zm6 6.5h7m-3.5-3.5v7" />
      : <><circle cx="6" cy="6" r="3" /><circle cx="18" cy="18" r="3" /><path d="M6 9v5a4 4 0 0 0 4 4h5M18 15v-5a4 4 0 0 0-4-4H9" /></>}
  </svg>;
}

// Every baseline write with an extra confirmation uses the same safe
// default focus, cancellation and return-to-origin behavior.
export function useReviewConfirmation(open: boolean, busy: boolean, onCancel: () => void) {
  const trigger = useRef<HTMLButtonElement>(null);
  const cancel = useRef<HTMLButtonElement>(null);
  const latest = useRef(onCancel);
  latest.current = onCancel;
  useEffect(() => {
    if (!open || busy) return;
    cancel.current?.focus();
    function escape(e: KeyboardEvent) {
      if (e.key !== "Escape" || e.isComposing) return;
      e.preventDefault();
      latest.current();
    }
    window.addEventListener("keydown", escape);
    return () => {
      window.removeEventListener("keydown", escape);
      trigger.current?.focus();
    };
  }, [open, busy]);
  return { trigger, cancel };
}

export function ReviewStart({ snapshot: s, busy, onChoose, onStart }: {
  snapshot: ReviewSnapshot;
  busy: boolean;
  onChoose: (choice: Choice) => void;
  onStart: () => Promise<void>;
}) {
  const { i18n } = useLingui();
  const [confirming, setConfirming] = useState(false);
  const { trigger: start, cancel } = useReviewConfirmation(confirming, busy, () => setConfirming(false));

  const unborn = s.baselineStatus === "unborn";
  const detached = s.baselineStatus === "detached";
  const short = s.head?.slice(0, 10);
  const choice = (kind: Choice, label: string, detail: string) =>
    <button type="button" className={"review-choice review-choice-" + kind}
      disabled={busy} onClick={() => onChoose(kind)} title={detail}>
      <ChoiceIcon kind={kind} />
      <span><strong>{label}</strong><small>{detail}</small></span>
      <span aria-hidden="true">→</span>
    </button>;

  return <main className="review-start-body">
    <div className="review-start-inner">
      <h2>{i18n._(unborn ? m.unborn : m.firstTitle)}</h2>
      <p>{i18n._(unborn ? m.unbornBody : detached ? m.detached : m.firstBody)}</p>
      {!confirming && <div className="review-choices">
        {s.head && choice("latest", i18n._(m.latest), [short, s.subject].filter(Boolean).join(" · "))}
        {choice("worktree", i18n._(m.current), i18n._(m.currentBody))}
        {!unborn && choice("range", i18n._(m.rangeChoice), i18n._(m.rangeBody))}
      </div>}
      {s.canMarkReviewed && s.head && !detached && !unborn && (confirming
        ? <section className="review-confirm" aria-labelledby="confirm-start">
            <strong id="confirm-start">{i18n._(m.start)}</strong>
            <div><bdi>{s.repoPath}</bdi></div>
            <code>{s.branch.replace(/^refs\/heads\//, "")} · {short}</code>
            <p>{translate(i18n, m.startBody, { head: short })}</p>
            <div className="review-confirm-buttons">
              <button ref={cancel} disabled={busy} onClick={() => setConfirming(false)}>{i18n._(m.cancel)}</button>
              <button disabled={busy} onClick={() => void onStart().finally(() => setConfirming(false))}>{i18n._(m.confirmStart)}</button>
            </div>
          </section>
        : <button ref={start} type="button" className="review-start" disabled={busy}
            onClick={() => setConfirming(true)}>{i18n._(m.start)} · <code>{short}</code></button>)}
    </div>
  </main>;
}

export function ComparisonLabel({ snapshot: s }: { snapshot: ReviewSnapshot }) {
  const { i18n } = useLingui();
  if (!s.head || s.mode === "worktree" || s.mode === "targetChanged" || isReviewStart(s) ||
      (s.mode === "sinceReviewed" && s.baselineStatus !== "ready")) return null;
  const root = s.mode === "latest" && !s.base;
  const merge = s.mode === "latest" && (s.parentCount ?? 0) > 1;
  return <span className="review-interval" title={[s.base, s.head].filter(Boolean).join(" → ")}>
    {merge && i18n._(m.firstParent) + " · "}
    {root ? i18n._(m.root) : s.base && s.base !== s.head ? s.base.slice(0, 10) : null}
    {(root || (s.base && s.base !== s.head)) && " → "}{s.head.slice(0, 10)}
  </span>;
}
