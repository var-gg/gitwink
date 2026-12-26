import { useLingui } from "@lingui/react";

import { panelMessages as m } from "../../i18n/messages/panel";
import { onboardingMessages } from "../../i18n/messages/onboarding";
import { translate } from "../../i18n/translate";
import type { HistoryIndexStatus } from "../../types";
import type { useSearchWindow } from "../../hooks/useSearchWindow";

export interface ControlNotice {
  tone: "ready" | "error";
  source: string;
  detail: string;
}

interface PanelNoticesProps {
  searchWindow?: ReturnType<typeof useSearchWindow>;
  showFacetError: boolean;
  onRetryFacets: () => void;
  historyDemanded: boolean;
  historyIndexError: boolean;
  historyIndexStatus: HistoryIndexStatus | null;
  onRetryHistoryIndex: () => void;
  showAutoFetchNotice: boolean;
  onOpenSettings: () => void;
  onDismissAutoFetchNotice: () => void;
  controlNotice: ControlNotice | null;
  onDismissControlNotice: () => void;
}

/** Status surfaces between the fixed header and scrollable body. They share
 * placement, not domain state: App still owns retry/dismiss effects and this
 * component remains a deterministic projection of that state. */
export function PanelNotices({
  searchWindow,
  showFacetError,
  onRetryFacets,
  historyDemanded,
  historyIndexError,
  historyIndexStatus,
  onRetryHistoryIndex,
  showAutoFetchNotice,
  onOpenSettings,
  onDismissAutoFetchNotice,
  controlNotice,
  onDismissControlNotice,
}: PanelNoticesProps) {
  const { i18n } = useLingui();

  return (
    <>
      {showFacetError && (
        <div className="facet-error-notice" role="status">
          <span>{i18n._(m.facetsError)}</span>
          <button
            type="button"
            className="facet-error-retry"
            onClick={onRetryFacets}
          >
            {i18n._(m.retry)}
          </button>
        </div>
      )}

      {searchWindow?.notice && (
        <div className="history-index-notice search-window-notice" role="status" aria-live="polite">
          <span className="history-index-notice-text">
            {searchWindow.notice === "pending" ? i18n._(m.refilling)
              : searchWindow.notice === "error" ? i18n._(m.windowFailed)
              : translate(i18n, searchWindow.notice.unavailableRepos ? m.unverified : m.recentOnly, {
                count: searchWindow.notice.unavailableRepos + searchWindow.notice.limitedRepos,
              })}
          </span>
          {searchWindow.notice !== "pending" && (
            <>
              {(searchWindow.notice === "error" || searchWindow.notice.unavailableRepos > 0) &&
                <button type="button" className="history-index-retry" onClick={searchWindow.retry}>
                  {i18n._(m.retry)}
                </button>}
              <button type="button" className="history-index-retry"
                title={i18n._(m.checkFullHint)} onClick={searchWindow.checkFull}>
                {i18n._(m.checkFull)}
              </button>
            </>
          )}
        </div>
      )}

      {historyDemanded &&
        (historyIndexError || !historyIndexStatus?.allComplete) && (
          <div className="history-index-notice" role="status" aria-live="polite">
            <span className="history-index-notice-text">
              {historyStatusText(i18n, historyIndexError, historyIndexStatus)}
            </span>
            {(historyIndexError ||
              (historyIndexStatus?.settled &&
                !historyIndexStatus.allComplete)) && (
              <button
                type="button"
                className="history-index-retry"
                onClick={onRetryHistoryIndex}
              >
                {i18n._(m.retry)}
              </button>
            )}
          </div>
        )}

      {showAutoFetchNotice && (
        <div className="autofetch-notice" role="status">
          <span className="autofetch-notice-text" title={i18n._(m.autoFetchDisclosure)}>
            <span className="autofetch-full">{i18n._(m.autoFetchDisclosure)}</span>
            <span className="autofetch-short">{i18n._(onboardingMessages.compactFetch)}</span>
          </span>
          <span className="autofetch-notice-actions">
            <button
              type="button"
              className="autofetch-notice-link"
              onClick={onOpenSettings}
            >
              {i18n._(m.settings)}
            </button>
            <button
              type="button"
              className="autofetch-notice-dismiss"
              onClick={onDismissAutoFetchNotice}
            >
              {i18n._(m.gotIt)}
            </button>
          </span>
        </div>
      )}

      {controlNotice && (
        <div
          className={`control-handoff ${controlNotice.tone}`}
          role={controlNotice.tone === "error" ? "alert" : "status"}
          aria-live={controlNotice.tone === "error" ? "assertive" : "polite"}
        >
          <span
            className="control-handoff-text"
            title={`${controlNotice.source}: ${controlNotice.detail}`}
          >
            <strong>
              {translate(
                i18n,
                controlNotice.tone === "ready" ? m.controlOpened : m.controlFailed,
                { source: controlNotice.source },
              )}
            </strong>
            <span aria-hidden="true"> · </span>
            {controlNotice.detail}
          </span>
          <button
            type="button"
            className="control-handoff-dismiss"
            aria-label={i18n._(m.controlDismiss)}
            onClick={onDismissControlNotice}
          >
            ✕
          </button>
        </div>
      )}
    </>
  );
}

function historyStatusText(
  i18n: ReturnType<typeof useLingui>["i18n"],
  failed: boolean,
  status: HistoryIndexStatus | null,
): string {
  if (failed) return i18n._(m.historyPaused);
  if (!status) return i18n._(m.historyPreparing);
  if (!status.settled) {
    return translate(i18n, m.historyIndexing, {
      published: status.publishedRepos,
      total: status.totalRepos,
      commits: status.commitsScanned.toLocaleString(i18n.locale),
    });
  }
  const failedSuffix =
    status.failedRepos > 0
      ? translate(i18n, m.historyFailed, { count: status.failedRepos })
      : "";
  const offlineSuffix =
    status.unavailableRepos > 0
      ? translate(i18n, m.historyOffline, {
          count: status.unavailableRepos,
        })
      : "";
  return translate(i18n, m.historyAvailable, {
    published: status.publishedRepos,
    total: status.totalRepos,
    failed: failedSuffix,
    offline: offlineSuffix,
  });
}
