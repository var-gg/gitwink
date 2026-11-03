import { useState } from "react";
import { useLingui } from "@lingui/react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { settingsMessages as m } from "../../i18n/messages/settings";

const FORUM_INVITE = "https://discord.gg/yPByws7Yqa";

export function SupportSection() {
  const { i18n } = useLingui();
  const [openFailed, setOpenFailed] = useState(false);

  async function openForum() {
    try {
      await openUrl(FORUM_INVITE);
      setOpenFailed(false);
    } catch {
      setOpenFailed(true);
    }
  }

  return (
    <section className="settings-section" aria-labelledby="support-title">
      <h2 id="support-title" className="settings-section-title">
        {i18n._(m.supportTitle)}
      </h2>
      <button
        type="button"
        className="settings-link"
        aria-describedby="support-hint"
        onClick={() => void openForum()}
      >
        {i18n._(m.supportForum)}
      </button>
      <p id="support-hint" className="settings-hint">{i18n._(m.supportHint)}</p>
      {openFailed && (
        <>
          <p id="support-fallback" className="settings-error" role="alert">
            {i18n._(m.supportFallback)}
          </p>
          <div className="settings-row">
            <input
              className="settings-input"
              type="text"
              aria-labelledby="support-fallback"
              readOnly
              value={FORUM_INVITE}
              onFocus={(event) => event.currentTarget.select()}
            />
          </div>
        </>
      )}
    </section>
  );
}
