// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { setupI18n } from "@lingui/core";
import { I18nProvider } from "@lingui/react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { expect, it, vi } from "vitest";
import { SupportSection } from "./SupportSection";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

it("opens only the invite on request and offers the same address if the handler fails", async () => {
  const invite = "https://discord.gg/yPByws7Yqa";
  const i18n = setupI18n({ locale: "en", messages: {} });
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  try {
    await act(async () => root.render(
      <I18nProvider i18n={i18n}><SupportSection /></I18nProvider>,
    ));
    expect(openUrl).not.toHaveBeenCalled();
    const button = container.querySelector("button")!;
    expect(container.querySelector("input")).toBeNull();

    vi.mocked(openUrl).mockRejectedValueOnce(new Error("unavailable"));
    await act(async () => button.click());
    expect(vi.mocked(openUrl).mock.calls).toEqual([[invite]]);
    const address = container.querySelector("input")!;
    expect(address.value).toBe(invite);
    expect(address.readOnly).toBe(true);
    expect(address.getAttribute("aria-labelledby")).toBe(
      container.querySelector('[role="alert"]')!.id,
    );
    address.focus();
    expect([address.selectionStart, address.selectionEnd]).toEqual([0, invite.length]);

    vi.mocked(openUrl).mockResolvedValueOnce(undefined);
    await act(async () => button.click());
    expect(vi.mocked(openUrl).mock.calls).toEqual([[invite], [invite]]);
    expect(container.querySelector("input")).toBeNull();
  } finally {
    await act(async () => root.unmount());
    container.remove();
    vi.unstubAllGlobals();
  }
});
