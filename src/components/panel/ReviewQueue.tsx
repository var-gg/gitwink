import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { useLingui } from "@lingui/react";
import { queueMessages as m } from "../../i18n/messages/queue";
import { translate } from "../../i18n/translate";
import type { ReviewQueueResult } from "../../hooks/useReviewQueue";
import { openReview } from "../../lib/review/ipc";
import { groupOf, parentLabels, queueGroups, type QueueEntry, type QueueGroup } from "../../lib/review/queue";
import "./reviewQueue.css";

export function PanelViews({ queue, active, onChange, beforeOpen }: {
  queue: ReviewQueueResult;
  active: boolean;
  onChange: (showQueue: boolean) => void;
  beforeOpen: () => void;
}) {
  const { i18n } = useLingui();
  return <nav className="panel-views" aria-label={i18n._(m.switch)} data-no-drag>
    <button className="view-timeline" aria-pressed={!active}
      onClick={() => onChange(false)}>{i18n._(m.timeline)}</button>
    <button className="view-queue" aria-pressed={active}
      onMouseDown={beforeOpen} onClick={() => onChange(true)}>
      {i18n._(m.queue)}
      {active && queue.ready > 0 && <span className="queue-badge">{queue.ready}</span>}
    </button>
    {active && <button className="queue-refresh" onClick={queue.refresh}
        title={i18n._(m.refresh)} aria-label={i18n._(m.refresh)}>
      <svg viewBox="0 0 20 20" fill="none" stroke="currentColor" strokeWidth="1.6" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
        <path d="M16.5 9a6.5 6.5 0 1 0-1.6 5M16.5 4v5h-5" />
      </svg>
    </button>}
  </nav>;
}

const initial: Record<QueueGroup, boolean> = {
  changed: true, attention: true, unavailable: true, unborn: true, missing: false, current: false,
};
const reasons = {
  detached: m.detached, repository_changed: m.newRepo, diverged: m.diverged,
  missing_commit: m.lost, offline: m.offline, remote: m.remote, unreadable: m.unreadable,
};

function QueueCard({ entry, suffix, retry }: {
  entry: QueueEntry; suffix?: string; retry: (path: string) => void;
}) {
  const { i18n } = useLingui();
  const [expanded, setExpanded] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const { repo, checking, row } = entry;
  if (!row) return null;
  const { target, state, subject } = row;
  const group = groupOf(row);
  const reason = state in reasons ? reasons[state as keyof typeof reasons] : null;
  const primary = state === "changed" ? m.open : state === "missing" ? m.setup
    : state === "unborn" || state === "current" ? m.worktree
    : group === "unavailable" ? state === "remote" ? m.retryRemote : m.retry : m.inspect;
  const blocked = checking || opening;
  async function open(worktree = false) {
    if (blocked) return;
    setFailure(null);
    if (!target) { retry(repo.path); return; }
    setOpening(true);
    try {
      await openReview({ kind: "fromQueue", repoPath: repo.path, target, worktree });
    } catch (e) { setFailure(String(e)); }
    finally { setOpening(false); }
  }
  return <article className={"queue-card queue-" + group} data-path={repo.path} aria-busy={blocked}>
    <button className="queue-primary" aria-disabled={blocked}
      onClick={() => void open(state === "unborn" || state === "current")}>
      <span className="queue-name" title={repo.path}>
        <strong>{repo.name}</strong>
        {suffix && <small>{suffix}</small>}
      </span>
      {target && <span className="queue-ref">
        <span title={target.branch}>{target.branch.replace(/^refs\/heads\//, "")}</span>
        {target.head && <code>
          {target.baseline && target.baseline.head !== target.head && target.baseline.head.slice(0, 7) + " → "}
          {target.head.slice(0, 7)}
        </code>}
      </span>}
      {reason && <span className="queue-reason">{i18n._(reason)}</span>}
      {subject && <span className="queue-subject" title={subject}>{subject}</span>}
      <span className="queue-cta">{i18n._(blocked ? m.loading : primary)}{!blocked && " →"}</span>
    </button>
    <div className="queue-actions">
      <button aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
        <span aria-hidden="true">{expanded ? "▾" : "▸"}</span> {i18n._(m.details)}
      </button>
      {target && state !== "current" && state !== "unborn" &&
        <button aria-disabled={blocked} onClick={() => void open(true)}>{i18n._(m.worktree)}</button>}
    </div>
    {expanded && <div className="queue-details">
      <bdi>{repo.path}</bdi>
      {target && <code>{target.branch}</code>}
      {target?.baseline && <code>{target.baseline.head} →</code>}
      {target?.head && <code>{target.head}</code>}
    </div>}
    {failure && <div role="alert">{i18n._(m.openFailed)} {failure}</div>}
  </article>;
}

export function ReviewQueue({ queue }: { queue: ReviewQueueResult }) {
  const { i18n } = useLingui();
  const [expanded, setExpanded] = useState(initial);
  const host = useRef<HTMLDivElement>(null);
  const focused = useRef<{ path: string; group: string; index: number } | null>(null);
  const { ready, checking, attention, entries, grouped, failed } = queue;
  const suffixes = useMemo(() => parentLabels(entries.map(e => e.repo)), [entries]);
  const hasStarts = entries.some(entry => entry.row?.target?.baseline != null);
  const summary = [
    ready > 0 && translate(i18n, m.ready, { count: ready }),
    attention > 0 && translate(i18n, m.pending, { count: attention }),
    checking > 0 && translate(i18n, m.checking, { count: checking }),
  ].filter(Boolean).join(" · ");
  const message = !entries.length ? i18n._(m.none) : summary ||
    i18n._(hasStarts ? m.clear : entries.some(e => e.row?.state === "missing") ? m.how : m.unborn);

  // When a save removes a row from the pending group, focus the next
  // checkout, not an arbitrary button in another part of the panel.
  useLayoutEffect(() => {
    const previous = focused.current;
    if (!previous || !host.current || document.activeElement !== document.body) return;
    const cards = host.current.querySelectorAll<HTMLElement>(".queue-card");
    const matching = Array.from(cards).find(el => el.dataset.path === previous.path);
    const group = host.current.querySelector<HTMLElement>('[data-group="' + previous.group + '"]');
    const next = group?.querySelectorAll<HTMLElement>(".queue-primary");
    const destination = matching?.querySelector<HTMLElement>(".queue-primary")
      ?? (next?.length ? next[Math.min(previous.index, next.length - 1)] : null)
      ?? group?.querySelector<HTMLElement>(".queue-heading")
      ?? host.current.querySelector<HTMLElement>(".queue-heading") ?? host.current;
    destination.focus();
  }, [grouped]);
  return <div className="review-queue" tabIndex={-1} ref={host} aria-label={i18n._(m.queue)}
    onFocusCapture={e => {
      const card = (e.target as HTMLElement).closest<HTMLElement>(".queue-card");
      const group = card?.closest<HTMLElement>("[data-group]");
      focused.current = card && group ? {
        path: card.dataset.path!, group: group.dataset.group!,
        index: Array.from(group.querySelectorAll(".queue-card")).indexOf(card),
      } : null;
    }}
    onBlurCapture={e => { if (e.relatedTarget && !e.currentTarget.contains(e.relatedTarget as Node)) focused.current = null; }}
    onKeyDown={e => {
      if (e.nativeEvent.isComposing || e.ctrlKey || e.metaKey || e.altKey) return;
      const down = e.key === "j" || e.key === "ArrowDown";
      if (!down && e.key !== "k" && e.key !== "ArrowUp") return;
      const buttons = Array.from(e.currentTarget.querySelectorAll<HTMLElement>(".queue-primary, .queue-heading"));
      const current = (e.target as HTMLElement).closest(".queue-card")?.querySelector<HTMLElement>(".queue-primary");
      const index = buttons.indexOf(current ?? e.target as HTMLElement);
      const next = Math.max(0, Math.min(buttons.length - 1, index + (down ? 1 : -1)));
      if (buttons[next]) { e.preventDefault(); buttons[next].focus(); }
    }}>
    <div role="status" className="queue-summary" aria-live="polite">{message}</div>
    {failed && <div role="alert">{i18n._(m.failed)}</div>}
    {queueGroups.map(group => {
      const rows = grouped.get(group)!;
      if (!rows.length) return null;
      return <section key={group} data-group={group}>
        <button className="queue-heading" aria-expanded={expanded[group]}
          onClick={() => setExpanded(prev => ({ ...prev, [group]: !prev[group] }))}>
          <span aria-hidden="true">{expanded[group] ? "▾" : "▸"}</span>
          {i18n._(m[group])} <strong>{rows.filter(e => !e.checking).length}</strong>
        </button>
        {expanded[group] && rows.map(entry => <QueueCard
          key={entry.repo.path} entry={entry} retry={queue.retry} suffix={suffixes.get(entry.repo.path)} />)}
      </section>;
    })}
    {checking > 0 && !entries.some(e => e.row) &&
      <div className="queue-pending" aria-hidden="true">
        {entries.slice(0, 5).map(entry => <span key={entry.repo.path}>{entry.repo.name}</span>)}
      </div>}
  </div>;
}
