// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { setupI18n } from "@lingui/core";
import { I18nProvider } from "@lingui/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { PanelViews, ReviewQueue } from "./ReviewQueue";
import { useReviewQueue } from "../../hooks/useReviewQueue";
import { queueRepos, type QueueRow, type QueueState } from "../../lib/review/queue";
import type { Repo } from "../../types";

const bridge = vi.hoisted(() => ({
  handlers: new Map<string, (payload: unknown) => void>(),
  request: vi.fn(), release: vi.fn(), open: vi.fn(),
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
