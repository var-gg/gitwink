import { useLingui } from "@lingui/react";
import { invoke } from "@tauri-apps/api/core";
import type { IntakeError } from "../../hooks/useRepositoryIntake";
import { onboardingMessages } from "../../i18n/messages/onboarding";

import { panelMessages as m } from "../../i18n/messages/panel";

interface FirstRunTipProps {
  onDismiss: () => void;
}

export function FirstRunTip({ onDismiss }: FirstRunTipProps) {
  const { i18n } = useLingui();
  return (
    <div className="firstrun-tip">
      <span className="firstrun-tip-text">
        <kbd>/</kbd> {i18n._(m.firstRunTip)}
      </span>
      <button
        type="button"
        className="firstrun-tip-dismiss"
        aria-label={i18n._(m.dismissTip)}
        title={i18n._(m.gotIt)}
        onClick={onDismiss}
      >
        ✕
      </button>
    </div>
  );
}

interface ErrorProps {
  addError: IntakeError | null;
  clearAddError: () => void;
}

function FolderError({ addError, clearAddError, footer }: ErrorProps & { footer?: boolean }) {
  const { i18n } = useLingui();
  if (!addError) return null;
  return <div className={footer ? "panel-footer-hint-error" : "empty-drop-error"}
    role="status" title={addError.message}>
    {addError.message}
    {addError.excluded && <>
      {" "}<button type="button" className="intro-link"
        onClick={() => void invoke("open_settings_window").then(clearAddError)}>
        {i18n._(onboardingMessages.openSettings)}
      </button>
      <button className="firstrun-tip-dismiss" aria-label={i18n._(m.dismissTip)}
        onClick={clearAddError}>✕</button>
    </>}
  </div>;
}

interface EmptyDropPanelProps extends ErrorProps {
  scanning: boolean;
  onBrowse: () => void;
  onPaste: () => void;
  pasteShortcut: string;
  pasting: boolean;
}

/** First-paint state for a fresh machine. The explicit-add path stays primary
 * and the caller keeps the panel sticky while a file manager is in front. */
export function EmptyDropPanel({
  scanning,
  addError,
  clearAddError,
  onBrowse,
  onPaste,
  pasteShortcut,
  pasting,
}: EmptyDropPanelProps) {
  const { i18n } = useLingui();
  return (
    <div className="empty-drop">
      <div className="empty-drop-icon" aria-hidden="true">
        <svg viewBox="0 0 48 40" width="46" height="40" fill="none" stroke="currentColor"
          strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
          <path d="M3 31V9a4 4 0 0 1 4-4h11l5 5h15a4 4 0 0 1 4 4v3" />
          <path d="M3 31a4 4 0 0 0 4 4h30a4 4 0 0 0 4-3l4-15H10a3 3 0 0 0-3 2Z" />
          <path d="M25 22v8m-4-4h8" />
        </svg>
      </div>
      <div className="empty-drop-title">{i18n._(m.dropTitle)}</div>
      <div className="empty-drop-sub">{i18n._(m.pastePath)}</div>
      <div className="empty-drop-actions">
        <button
          type="button"
          className="add-repo-btn empty-drop-btn"
          onClick={onBrowse}
        >
          {i18n._(m.browseFolder)}
        </button>
        <PasteRepoButton
          className="empty-drop-paste-btn"
          onPaste={onPaste}
          pasteShortcut={pasteShortcut}
          pasting={pasting}
        />
      </div>
      {scanning && !addError && (
        <div className="empty-drop-status" role="status">{i18n._(m.scanningRepos)}</div>
      )}
      <FolderError addError={addError} clearAddError={clearAddError} />
    </div>
  );
}

interface PanelFooterProps extends ErrorProps {
  onAddRepo: () => void;
  onPaste: () => void;
  pasteShortcut: string;
  pasting: boolean;
}

interface PasteRepoButtonProps {
  className?: string;
  onPaste: () => void;
  pasteShortcut: string;
  pasting: boolean;
}

export function PasteRepoButton({
  className = "",
  onPaste,
  pasteShortcut,
  pasting,
}: PasteRepoButtonProps) {
  const { i18n } = useLingui();
  const title = i18n._({
    ...m.pasteTitle,
    values: { shortcut: pasteShortcut },
  });
  return (
    <button
      type="button"
      className={`paste-repo-btn ${className}`.trim()}
      title={title}
      aria-label={title}
      disabled={pasting}
      onClick={onPaste}
    >
      <span>{pasting ? i18n._(m.pasteBusy) : i18n._(m.pasteShort)}</span>
      <kbd>{pasteShortcut}</kbd>
    </button>
  );
}

export function PanelFooter({
  addError,
  clearAddError,
  onAddRepo,
  onPaste,
  pasteShortcut,
  pasting,
}: PanelFooterProps) {
  const { i18n } = useLingui();
  return (
    <div className="panel-footer-hint">
      <div className="panel-footer-actions">
        <button type="button" className="add-repo-btn" onClick={onAddRepo}>
          {i18n._(m.addRepo)}
        </button>
        <span className="panel-footer-or">{i18n._(m.or)}</span>
        <PasteRepoButton
          onPaste={onPaste}
          pasteShortcut={pasteShortcut}
          pasting={pasting}
        />
      </div>
      <FolderError footer addError={addError} clearAddError={clearAddError} />
    </div>
  );
}
