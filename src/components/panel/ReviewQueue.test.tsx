// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { setupI18n } from "@lingui/core";
import { I18nProvider } from "@lingui/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { PanelViews, ReviewQueue } from "./ReviewQueue";
import { PanelIntroduction, displayShortcut } from "./PanelIntroduction";
import { usePanelIntroduction } from "../../hooks/usePanelIntroduction";
import { useReviewQueue } from "../../hooks/useReviewQueue";
import { queueRepos, type QueueRow, type QueueState } from "../../lib/review/queue";
import type { Repo } from "../../types";

const bridge = vi.hoisted(() => ({
  handlers: new Map<string, (payload: unknown) => void>(),
  request: vi.fn(), release: vi.fn(), open: vi.fn(),
  ready: vi.fn(), ack: vi.fn(), seen: vi.fn(), settings: vi.fn(),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: async (event: string, fn: (event: { payload: unknown }) => void) => {
    bridge.handlers.set(event, payload => fn({ payload }));
    return () => bridge.handlers.delete(event);
  },
}));
vi.mock("../../lib/ipc", () => ({
  onPanelShown: async (fn: () => void) => {
    bridge.handlers.set("shown", fn);
    return () => bridge.handlers.delete("shown");
  },
  onTimelineInvalidated: async (fn: (e: unknown) => void) => {
    bridge.handlers.set("invalid", fn);
    return () => bridge.handlers.delete("invalid");
  },
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (name: string, args: unknown) => {
    if (name === "panel_ready") return bridge.ready();
    if (name === "acknowledge_panel_intro") return bridge.ack(args);
    if (name === "open_settings_window") return bridge.settings();
    if (name === "request_review_queue") return bridge.request(args);
    if (name === "release_review_queue") return bridge.release(args);
    if (name === "open_review") return bridge.open(args);
    throw new Error("Unexpected IPC " + name);
  },
}));

const paths = ["/one/orbit", "/two/orbit", "/third/app"];
const repos: Repo[] = paths.map((path, i) => ({
  path, id: i + 1, name: path.split("/").pop()!, status: "active",
}));
function row(i: number, state: QueueState = "changed", timestamp = i): QueueRow {
  return {
    repoPath: paths[i], state, timestamp, subject: "commit " + i,
    target: ["remote", "unreadable", "offline"].includes(state) ? null :
      { identity: "common", branch: "refs/heads/work", head: state === "current" ? "a" : "c",
        baseline: state === "missing" ? null : { identity: "common", head: "a" } },
  };
}
const i18n = setupI18n({ locale: "en", messages: { en: {} } });
function Probe({ active, scope }: { active: boolean; scope: Repo[] }) {
  const queue = useReviewQueue(active, scope);
  return <>
    <PanelViews queue={queue} active={active} beforeOpen={() => {}} onChange={() => {}} />
    {active && <ReviewQueue queue={queue} />}
  </>;
}
let root: Root;
let host: HTMLElement;
const find = (selector: string) => host.querySelector<HTMLButtonElement>(selector)!;
const render = (active: boolean, scope = repos) => act(async () =>
  root.render(<I18nProvider i18n={i18n}><Probe active={active} scope={scope} /></I18nProvider>));
const click = (selector: string) => act(async () => find(selector).click());
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  bridge.open.mockResolvedValue(undefined);
  bridge.release.mockResolvedValue(undefined);
  bridge.request.mockResolvedValue([row(0),row(1,"missing"),row(2,"remote")]);
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.resetAllMocks();
  bridge.handlers.clear();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("keeps an empty filter narrow, counts only verified advances and pins the exact checkout", async () => {
  expect(queueRepos(repos,{ path: null, paths: ["/unknown"] })).toEqual([]);
  expect(queueRepos(repos,{ path: paths[1], paths: "all" })).toEqual([repos[1]]);
  await render(false);
  expect(bridge.request).not.toHaveBeenCalled();
  await render(true);
  expect(find(".queue-badge").textContent).toBe("1");
  expect(find(".queue-summary").textContent).toContain("1 to check");
  expect(find(".queue-changed .queue-name small").textContent).toBe("one");
  await click(".queue-changed .queue-primary");
  await click(".queue-changed .queue-actions button:last-child");
  expect(bridge.open.mock.calls).toEqual([false, true].map(worktree => [
    { request: { kind: "fromQueue", target: row(0).target, repoPath: paths[0], worktree } },
  ]));
  await click("[data-group=missing] .queue-heading");
  expect(find(".queue-missing .queue-name small").textContent).toBe("two");
  await click(".queue-changed .queue-actions button");
  expect(find(".queue-details").textContent).toContain(paths[0]);
  bridge.request.mockResolvedValueOnce([row(2,"current")]);
  await click(".queue-unavailable .queue-primary");
  expect(bridge.request).toHaveBeenLastCalledWith(expect.objectContaining({direct:true, paths:[paths[2]]}));
  expect(find(".queue-summary").textContent).toBe("1 ready");
  expect(bridge.handlers.size).toBe(4);
  await render(false);
  expect(bridge.handlers.size).toBe(0);
  expect(bridge.release).toHaveBeenCalledTimes(1);
});

it("collapses invalidations and advances keyboard focus after saving just one path", async () => {
  bridge.request.mockResolvedValueOnce([row(1),row(0),row(2,"current")]);
  await render(true);
  const before = find(".queue-primary");
  expect(before.textContent).toContain("commit 1");
  await act(async () => before.focus());
  await act(async () => {
    bridge.handlers.get("invalid")?.({repoPath:paths[1]});
    bridge.handlers.get("review://baseline-changed")?.(paths[1]);
  });
  expect(before.getAttribute("aria-disabled")).toBe("true");
  await click(".queue-primary");
  expect(bridge.open).not.toHaveBeenCalled();
  bridge.request.mockResolvedValueOnce([row(1,"current")]);
  await act(async () => vi.advanceTimersByTimeAsync(101).then(() => {}));
  expect(bridge.request).toHaveBeenCalledTimes(2);
  expect(bridge.request).toHaveBeenLastCalledWith(expect.objectContaining({paths:[paths[1]],direct:false}));
  expect(find(".queue-badge").textContent).toBe("1");
  expect(document.activeElement).toBe(find(".queue-primary"));
});

it("ignores stale responses and late progress across an exclusion, close and reopen", async () => {
  let complete!: (rows:QueueRow[]) => void;
  bridge.request.mockReturnValueOnce(new Promise<QueueRow[]>(resolve => { complete = resolve; }));
  await render(true);
  const id = bridge.request.mock.calls[0][0].requestId;
  expect(find(".queue-summary").textContent).toContain("Checking 3");
  const deliver = bridge.handlers.get("review://queue-rows")!;
  await act(async () => deliver({ requestId:id, rows:[row(0)] }));
  expect(find(".queue-badge").textContent).toBe("1");
  bridge.request.mockResolvedValueOnce([row(1,"current")]);
  await render(true, [repos[1]]);
  await act(async () => {
    deliver({requestId:id,rows:[row(0)]});
    complete([row(0),row(1)]);
  });
  expect(host.textContent).not.toContain("commit 0");
  expect(find(".queue-summary").textContent).toContain("No new commits");
  await render(false);
  expect(bridge.request).toHaveBeenCalledTimes(2);
  await render(true);
  expect(bridge.request).toHaveBeenCalledTimes(3);
});

it("never claims completion on a failed or stalled direct drive check", async () => {
  bridge.request.mockResolvedValueOnce([row(2,"remote")]);
  await render(true,[repos[2]]);
  bridge.request.mockReturnValueOnce(new Promise(() => {}));
  await click(".queue-primary");
  expect(find(".queue-summary").textContent).toContain("Checking 1");
  await act(async () => vi.advanceTimersByTimeAsync(8100).then(() => {}));
  expect(find("[role=alert]").textContent).toContain("unchanged");
  expect(find(".queue-summary").textContent).toContain("1 to check");
});

function FirstPanel({ visible, scope }: { visible: boolean; scope: Repo[] }) {
  const intro = usePanelIntroduction(bridge.seen);
  return <>
    {visible && intro.offer && <PanelIntroduction {...intro.offer} key={intro.offer.token}
      repos={scope} onDismiss={intro.dismiss} onPainted={intro.painted} />}
    {intro.allowSearchTip && <span>search tip</span>}
  </>;
}

const firstRender = (visible: boolean, scope = repos) => act(async () =>
  root.render(<I18nProvider i18n={i18n}><FirstPanel visible={visible} scope={scope} /></I18nProvider>));
const offer = (token: number, shortcut: string | null = null) => ({
  token, revision: token, pending: true, shortcut,
});
function observePaint() {
  let update: (isIntersecting: boolean) => void;
  vi.stubGlobal("IntersectionObserver", class {
    constructor(callback: (entries: { isIntersecting: boolean }[]) => void) {
      update = isIntersecting => callback([{ isIntersecting }]);
    }
    observe(el: HTMLElement) {
      el.getBoundingClientRect = () => new DOMRect(0, 0, 160, 40);
    }
    disconnect() {}
  });
  return (visible: boolean) => act(async () => {
    update(visible);
    await vi.advanceTimersByTimeAsync(50);
  });
}

it("consumes only a painted visible offer and retries failed storage on a new summon", async () => {
  const paint = observePaint();
  bridge.ready.mockResolvedValue(offer(2, "CmdOrCtrl+Shift+G"));
  bridge.ack.mockRejectedValueOnce(new Error("disk")).mockResolvedValueOnce(true);
  await firstRender(false);
  expect(bridge.ready).toHaveBeenCalledTimes(1);
  expect(bridge.ack).not.toHaveBeenCalled();
  expect(bridge.request).not.toHaveBeenCalled();
  await firstRender(true);
  expect(host.textContent).not.toContain("search tip");
  expect(find("kbd").textContent).toBe("Ctrl + Shift + G");
  expect(displayShortcut("CmdOrCtrl+Shift+G", true)).toBe("⌘ + Shift + G");
  expect(displayShortcut("Super+Alt+J", true)).toBe("⌘ + ⌥ + J");
  await paint(false);
  expect(bridge.ack).not.toHaveBeenCalled();
  await paint(true);
  expect(bridge.ack).toHaveBeenCalledWith({token: 2});
  expect(bridge.seen).not.toHaveBeenCalled();
  await click(".intro-dismiss");
  expect(bridge.ack).toHaveBeenCalledTimes(1);
  expect(find(".panel-intro")).toBeNull();
  await act(async () => bridge.handlers.get("panel://introduction")!(offer(4)));
  expect(find("kbd")).toBeNull();
  await click(".intro-hint .intro-link");
  expect(bridge.settings).toHaveBeenCalledOnce();
  await paint(true);
  expect(bridge.ack).toHaveBeenLastCalledWith({token: 4});
  expect(bridge.seen).toHaveBeenCalledOnce();
});

it("a newer control or hide cancels the hint even when ready resolves later", async () => {
  observePaint();
  let ready!: (value: unknown) => void;
  bridge.ready.mockReturnValue(new Promise(resolve => { ready = resolve; }));
  await firstRender(true);
  await act(async () => {
    bridge.handlers.get("panel://introduction")!({ ...offer(4), token: null });
    ready(offer(2));
  });
  expect(find(".panel-intro")).toBeNull();
  expect(bridge.ack).not.toHaveBeenCalled();
  expect(bridge.request).not.toHaveBeenCalled();
});

it("asks before choosing between namesakes, inspects only the choice and keeps the focused checkout", async () => {
  observePaint();
  bridge.ready.mockResolvedValue(offer(3));
  await firstRender(true);
  expect(bridge.request).not.toHaveBeenCalled();
  const picker = host.querySelector("select")!;
  expect(picker.value).toBe("");
  expect(picker.textContent).toContain("orbit · two");
  await act(async () => {
    picker.value = paths[1];
    picker.dispatchEvent(new Event("change", { bubbles: true }));
  });
  expect(bridge.request).toHaveBeenCalledWith(expect.objectContaining({ paths: [paths[1]] }));
  expect(find(".intro-caption").textContent).toContain("commit 1");
  await click(".intro-target button");
  expect(bridge.open).toHaveBeenCalledWith({ request: {
    kind: "fromQueue", repoPath: paths[1], target: row(1, "missing").target, worktree: false,
  } });
  await firstRender(true, [repos[0]]);
  const button = find(".intro-target button");
  await act(async () => button.focus());
  await firstRender(true, [...repos].reverse());
  expect(document.activeElement).toBe(button);
  expect(host.querySelector("select")!.value).toBe(paths[0]);
  expect(bridge.request).toHaveBeenCalledTimes(2);
});

it("keeps a directly checked share across recovery and baseline events only for the visible scope", async () => {
  const missing = { ...repos[2], status: "missing" as const };
  await render(true, [missing]);
  let finish!: (rows: QueueRow[]) => void;
  bridge.request.mockReturnValueOnce(new Promise<QueueRow[]>(resolve => { finish = resolve; }));
  await click(".queue-unavailable .queue-primary");
  await render(true, [repos[2]]);
  await act(async () => {
    bridge.handlers.get("invalid")?.({ repoPath: paths[2] });
    finish([row(2)]);
  });
  bridge.request.mockResolvedValue([row(2)]);
  await act(async () => { await vi.advanceTimersByTimeAsync(120); });
  expect(bridge.request.mock.calls.slice(1).every(([args]) => args.direct)).toBe(true);
  expect(find(".queue-badge").textContent).toBe("1");
  bridge.request.mockResolvedValue([row(2, "current")]);
  await act(async () => {
    bridge.handlers.get("review://baseline-changed")?.(paths[2]);
    await vi.advanceTimersByTimeAsync(120);
  });
  expect(bridge.request).toHaveBeenLastCalledWith(expect.objectContaining({ direct: true, paths: [paths[2]] }));
  expect(find(".queue-badge")).toBeNull();
  await render(false);
  await render(true, [repos[2]]);
  expect(bridge.request).toHaveBeenLastCalledWith(expect.objectContaining({ direct: false }));
});
