import { useState } from "react";
import { useLingui } from "@lingui/react";
import { reviewMessages as m } from "../../i18n/messages/review";
import { diffMessages } from "../../i18n/messages/diff";
import { translate } from "../../i18n/translate";
import type { ReviewFile } from "../../lib/review/ipc";
import { FILE_STATUS_BADGES } from "../../lib/changedFileBadge";

export function ReviewFiles({ files, visible, query, onQuery, onPrepare, active, onOpen, selected, onSelect, busy, hidden }: {
  onPrepare: (id: string, select: boolean) => void;
  visible: ReviewFile[]; query: string; onQuery: (query: string) => void; busy: boolean; hidden: number;
  files: ReviewFile[]; active: string | null; onOpen: (id: string) => void;
  selected: Set<string>; onSelect: (ids: Set<string>) => void;
}) {
  const { i18n } = useLingui();
  const [limit, setLimit] = useState(300);
  const tracked = visible.filter(f => f.group !== "untracked");
  function selectMatches(checked: boolean) {
    const next = new Set(selected);
    if (checked) tracked.forEach(f => next.add(f.id));
    else visible.forEach(f => next.delete(f.id));
    onSelect(next);
  }
  const groups = { range: m.changes, staged: m.staged, unstaged: m.unstaged, untracked: m.untracked };
  return <aside className="review-files">
    <div className="review-file-tools">
      <input aria-label={i18n._(m.filter)} placeholder={i18n._(m.filter)} value={query} disabled={busy} onChange={e => { setLimit(300); onQuery(e.target.value); }} />
      <div>
        <button disabled={busy || !tracked.length} onClick={() => selectMatches(true)}>
          {translate(i18n, m.selectTracked, { count: tracked.length })}
        </button>
        <button disabled={busy || selected.size === hidden} onClick={() => selectMatches(false)}>
          {i18n._(query ? m.clearMatches : m.none)}
        </button>
      </div>
      <small role="status">{translate(i18n, m.selected, { selected: selected.size - hidden, total: visible.length })}
        {hidden > 0 && <strong className="review-hidden">{translate(i18n, m.hiddenSelection, { count: hidden })}</strong>}
      </small>
    </div>
    <div className="review-file-scroll">
      {Object.entries(groups).map(([group, label]) => {
        const groupFiles = visible.filter(f => f.group === group);
        if (!groupFiles.length) return null;
        return <section key={group}><h2>{i18n._(label)} <span>{groupFiles.length}</span></h2>
          {group === "untracked" && <p className="review-untracked-hint">{i18n._(m.lazyFiles)}</p>}
          {groupFiles.slice(0, limit).map(f => {
            const blocked = f.untrackedState === "size_limit";
            const pending = f.untrackedState === "deferred";
            const badge = FILE_STATUS_BADGES[f.status] ?? FILE_STATUS_BADGES.modified;
            return <div key={f.id} className={`review-file-row${active === f.id ? " active" : ""}`}>
              <input type="checkbox" disabled={busy || blocked} aria-label={f.path} checked={selected.has(f.id)} onChange={e => {
                if (pending && e.target.checked) { onPrepare(f.id, true); return; }
                const next = new Set(selected); if (e.target.checked) next.add(f.id); else next.delete(f.id); onSelect(next);
              }} />
              <button disabled={busy || blocked} onClick={() => pending ? onPrepare(f.id, false) : onOpen(f.id)} title={f.oldPath ? `${f.oldPath} → ${f.path}` : f.path}>
                <span className={`changed-file-badge ${badge.cls}`}>{badge.label}</span>
                <span className="review-file-path">{f.path}{f.oldPath && <small>← {f.oldPath}</small>}</span>
                <small>{blocked ? i18n._(m.overLimit) : pending ? (f.newSize ?? 0).toLocaleString(i18n.locale) + " B" : f.isBinary ? "bin" : `+${f.insertions} −${f.deletions}`}</small>
              </button>
            </div>;
          })}
          {groupFiles.length > limit && <button className="review-more" onClick={() => setLimit(n => n + 300)}>
            {translate(i18n, diffMessages.showingChangedFiles, { shown: limit, total: groupFiles.length })} · {i18n._(m.more)}
          </button>}
        </section>;
      })}
      {!visible.length && <p>{i18n._(files.length ? m.noMatch : m.noChanges)}</p>}
    </div>
  </aside>;
}
