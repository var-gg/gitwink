// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import { usePanelVisibility } from "./usePanelVisibility";

const native = vi.hoisted(() => ({
  notify: (_event: { payload: boolean }) => {},
  initial: (_visible: boolean) => {},
  unlisten: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (_name: string, fn: typeof native.notify) => {
    native.notify = fn;
    return native.unlisten;
  },
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    isVisible: () => new Promise<boolean>(resolve => { native.initial = resolve; }),
  }),
}));

it("requires both native and document visibility and ignores stale startup reads", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  let hidden = false;
  vi.spyOn(document, "hidden", "get").mockImplementation(() => hidden);
  const el = document.createElement("div");
  const root = createRoot(el);
  function Probe() {
    return <div>{usePanelVisibility() ? "active" : "paused"}</div>;
  }
  const hidePage = async (next: boolean) => {
    hidden = next;
    await act(async () => { document.dispatchEvent(new Event("visibilitychange")); });
  };
  try {
    await act(async () => root.render(<Probe />));
    expect(el.textContent).toBe("paused");
    await act(async () => native.notify({ payload: true }));
    await act(async () => native.initial(false));
    expect(el.textContent).toBe("active");
    await hidePage(true);
    expect(el.textContent).toBe("paused");
    await act(async () => native.notify({ payload: false }));
    await hidePage(false);
    expect(el.textContent).toBe("paused");
    await act(async () => native.notify({ payload: true }));
    expect(el.textContent).toBe("active");
    await act(async () => native.notify({ payload: false }));
    expect(el.textContent).toBe("paused");
  } finally {
    await act(async () => root.unmount());
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
  expect(native.unlisten).toHaveBeenCalledTimes(1);
});
