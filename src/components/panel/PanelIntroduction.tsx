import { useEffect, useMemo, useRef, useState } from "react";
import { useLingui } from "@lingui/react";
import { invoke } from "@tauri-apps/api/core";
import { useReviewQueue } from "../../hooks/useReviewQueue";
import { onboardingMessages as m } from "../../i18n/messages/onboarding";
import { panelMessages } from "../../i18n/messages/panel";
import { queueMessages as q } from "../../i18n/messages/queue";
import { openReview } from "../../lib/review/ipc";
import { parentLabels } from "../../lib/review/queue";
import type { Repo } from "../../types";
import "./panelIntroduction.css";

export function displayShortcut(spec: string, mac: boolean) {
  return spec.split("+").map(part => {
    switch (part.trim().toLowerCase()) {
      case "commandorcontrol": case "cmdorctrl": return mac ? "⌘" : "Ctrl";
      case "super": case "meta": case "cmd": case "command": return mac ? "⌘" : "Win";
      case "alt": return mac ? "⌥" : "Alt";
      default: return part.trim();
    }
  }).join(" + ");
}

interface Props {
  repos: Repo[];
  token: number;
  shortcut: string | null;
  onPainted: (token: number) => void;
  onDismiss: () => void;
}

export function PanelIntroduction({ repos, token, shortcut, onPainted, onDismiss }: Props) {
  const { i18n } = useLingui();
  const hint = useRef<HTMLDivElement>(null);
  const mac = /mac/i.test(navigator.platform);
  useEffect(() => {
    const el = hint.current;
    if (!el) return;
    // Native visibility is checked both before mounting this component
    // and when accepting the token. Also require a painted, in-view line.
    let frame = 0;
    const observer = new IntersectionObserver(entries => {
      cancelAnimationFrame(frame);
      if (!entries[entries.length - 1]?.isIntersecting) return;
      frame = requestAnimationFrame(() => {
        frame = requestAnimationFrame(() => {
          const bounds = el.getBoundingClientRect();
          if (!document.hidden && el.isConnected && bounds.width && bounds.height &&
              bounds.top < innerHeight && bounds.bottom > 0) {
            observer.disconnect();
            onPainted(token);
          }
        });
      });
    });
    observer.observe(el);
    return () => { observer.disconnect(); cancelAnimationFrame(frame); };
  }, [token, onPainted]);

  return <aside className="panel-intro">
    <div className="intro-hint" ref={hint}>
      <div>
        {shortcut ? <>
          {i18n._(mac ? m.againMac : m.againWindows)} <kbd>{displayShortcut(shortcut, mac)}</kbd>
        </> : <>
          {i18n._(mac ? m.menu : m.tray)}{" "}
          <button className="intro-link" onClick={() => void invoke("open_settings_window")}>
            {i18n._(m.hotkey)}
          </button>
        </>}
      </div>
      <button className="intro-dismiss" aria-label={i18n._(panelMessages.dismissTip)}
        title={i18n._(panelMessages.dismissTip)} onClick={onDismiss}>✕</button>
    </div>
    <ReviewInvitation repos={repos} />
  </aside>;
}

function ReviewInvitation({ repos }: { repos: Repo[] }) {
  const { i18n } = useLingui();
  const active = useMemo(() => repos.filter(r => r.status === "active"), [repos]);
  const suffixes = useMemo(() => parentLabels(active), [active]);
  // This choice is local to the invitation. Do not change the timeline,
  // fetch, or move focus when discovery publishes another checkout.
  const [chosen, choose] = useState<string | null>(null);
  const target = active.find(r => r.path === chosen) ?? (active.length === 1 ? active[0] : undefined);
  const scope = useMemo(() => target ? [target] : [], [target]);
  const { entries, retry } = useReviewQueue(!!target, scope);
  const entry = entries[0];
  const [opening, setOpening] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  if (!active.length) return null;
  const row = entry?.row;
  const busy = !!entry?.checking || opening;
  const action = busy ? q.loading : row?.state === "remote" ? q.retryRemote
    : !row?.target ? q.retry : row.state === "unborn" ? q.worktree : m.review;

  const open = async () => {
    if (busy || !target) return;
    if (!row?.target) { retry(target.path); return; }
    setFailure(null);
    setOpening(true);
    try {
      await openReview({ kind: "fromQueue", repoPath: target.path, target: row.target,
        worktree: row.state === "unborn" });
    } catch { setFailure(target.path); }
    finally { setOpening(false); }
  };

  return <div className="intro-review">
    {active.length > 1 && <select aria-label={i18n._(m.choose)} value={target?.path ?? ""}
      onChange={e => { choose(e.currentTarget.value); setFailure(null); }}>
      <option value="" disabled>{i18n._(m.choose)}</option>
      {active.map(repo => <option key={repo.path} value={repo.path} title={repo.path}>
        {repo.name}{suffixes.has(repo.path) ? " · " + suffixes.get(repo.path) : ""}
      </option>)}
    </select>}
    {target && <div className="intro-target" key={target.path}>
      <div className="intro-caption" role="status">
        {active.length === 1 && <strong title={target.path}>{target.name}</strong>}
        {row?.subject ? <span title={row.subject}>{row.subject}</span>
          : row && <span>{row.state === "unborn" ? i18n._(q.unborn)
            : !row.target ? i18n._(row.state === "remote" ? q.remote :
              row.state === "offline" ? q.offline : q.unreadable) : row.target.head?.slice(0, 7)}</span>}
      </div>
      <button className="intro-link" aria-disabled={busy}
        onFocus={() => choose(target.path)} onClick={() => void open()}>
        {i18n._(action)}{!busy && " →"}
      </button>
    </div>}
    {failure && target?.path === failure && <span role="alert">{i18n._(q.openFailed)}</span>}
  </div>;
}
