// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, it, vi } from "vitest";
import type { SearchWindowStatus } from "../lib/ipc";
import { useSearchWindow } from "./useSearchWindow";

const ipc = vi.hoisted(() => ({
  request: vi.fn<(ids: number[], days: number, demand: number) => Promise<SearchWindowStatus>>(),
  release: vi.fn(async (_demand: number) => {}),
}));
vi.mock("../lib/ipc", () => ({
  requestSearchWindow: ipc.request,
  releaseSearchWindow: ipc.release,
  onTimelineInvalidated: async () => () => {},
}));

it("discards late date results, checks only the chosen scope and releases on hide", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.useFakeTimers();
  const root = createRoot(document.createElement("div"));
  let state!: ReturnType<typeof useSearchWindow>;
  function Probe({ days, active }: { days: number; active: boolean }) {
    state = useSearchWindow({
      active, repoIds: [5], windowDays: days, refreshNonce: 1, scopeKey: "5:active",
    });
    return null;
  }
  const show = async (days: number, active = true) => {
    await act(async () => root.render(<Probe days={days} active={active} />));
    await act(async () => vi.advanceTimersByTimeAsync(200).then(() => {}));
  };
  const pending: Array<(value: SearchWindowStatus) => void> = [];
  ipc.request.mockImplementation(() => new Promise(resolve => pending.push(resolve)));
  const complete = { unavailableRepos: 0, limitedRepos: 0, inserted: 2, scannedRepos: 1 };
  try {
    await show(7, false);
    expect(ipc.request).not.toHaveBeenCalled();
    await show(7);
    await show(30);
    await show(7);
    await show(7);
    expect(ipc.request.mock.calls.map(([ids, days]) => [ids, days])).toEqual([
      [[5], 7], [[5], 30], [[5], 7],
    ]);
    expect(ipc.release).toHaveBeenCalledTimes(2);
    await act(async () => { pending[1](complete); pending[0](complete); });
    expect(state.epoch).toBe(0);
    expect(state.notice).toBe("pending");
    await act(async () => pending[2]({ ...complete, unavailableRepos: 1 }));
    expect(state.epoch).toBe(1);
    expect(state.notice).toMatchObject({ unavailableRepos: 1 });
    await act(async () => state.checkFull());
    expect(state.verifyAll).toBe(true);
    expect(state.notice).toBeNull();
    await show(30);
    expect(state.verifyAll).toBe(false);
    expect(state.notice).toBe("pending");
    await show(30, false);
    expect(ipc.release).toHaveBeenLastCalledWith(ipc.request.mock.calls[3][2]);
    await act(async () => pending[3](complete));
    expect(state.epoch).toBe(1);
    await show(30);
    await act(async () => pending[4](complete));
    expect(state.notice).toBeNull();
    expect(state.epoch).toBe(2);
  } finally {
    await act(async () => root.unmount());
    vi.useRealTimers();
    vi.unstubAllGlobals();
  }
});
