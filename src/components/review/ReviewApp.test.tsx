// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { setupI18n } from "@lingui/core";
import { I18nProvider } from "@lingui/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { writeText } from "@tauri-apps/plugin-clipboard-manager";
import * as ipc from "../../lib/review/ipc";
import { ReviewApp } from "./ReviewApp";

vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
vi.mock("@tauri-apps/plugin-clipboard-manager", () => ({ writeText: vi.fn() }));
vi.mock("./ReviewPatch", () => ({ ReviewPatch: () => null }));
vi.mock("../../lib/review/ipc", () => ({
  takePendingReview: vi.fn(), prepareUntracked: vi.fn(), reviewSnapshot: vi.fn(), markReviewed: vi.fn(),
  reviewCopyPatches: vi.fn(), validateReview: vi.fn(), reviewHistory: vi.fn(),
}));

const file = (path: string, group = "unstaged"): ipc.ReviewFile => ({
  id: group + ":" + path, group, path, oldPath: null, status: "modified",
  insertions: 1, deletions: 0, isBinary: false, oldSize: 1, newSize: 2,
});
const files = [file("notes.md"), file("panel.ts"), file("local.txt", "untracked")];
const worktree: ipc.ReviewSnapshot = {
  id: "snapshot", repoPath: "/repo", repoName: "repo", identity: "physical", branch: "main",
  mode: "worktree", base: "A", head: "A", liveHead: "A", baseline: null, baselineStatus: "missing",
  fingerprint: "content", files, createdAt: 1, canMarkReviewed: false, canResetBaseline: false,
};

let root: Root;
let container: HTMLElement;
const find = <T extends HTMLElement = HTMLButtonElement,>(selector: string) => container.querySelector<T>(selector)!;
const click = (selector: string) => act(async () => find(selector).click());
async function type(selector: string, value: string) {
  await act(async () => {
    const input = find<HTMLInputElement>(selector);
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}
async function open(request: ipc.ReviewRequest) {
  vi.mocked(ipc.takePendingReview).mockResolvedValueOnce(request);
  const i18n = setupI18n({ locale: "en", messages: { en: {} } });
  await act(async () => root.render(<I18nProvider i18n={i18n}><ReviewApp /></I18nProvider>));
}
beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue(worktree);
  vi.mocked(ipc.prepareUntracked).mockResolvedValue(files[2]);
  vi.mocked(ipc.reviewCopyPatches).mockImplementation(async (_, ids) =>
    Object.fromEntries(ids.map(id => [id, {
      text: "+" + id, truncated: false, reason: null, oldPath: id, newPath: id, oldRevision: "a", newRevision: "b",
    }])));
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});
const copy = ".review-actions button:nth-child(2)";
const refresh = ".review-actions button:first-child";
const all = ".review-file-tools button:first-of-type";
const filter = ".review-file-tools input";

it("copies only selected matches and keeps untracked content opt-in, including after refresh", async () => {
  await open({ repoPath: "/repo", kind: "worktree" });
  await type(filter, "panel");
  expect(container.querySelectorAll(".review-file-row")).toHaveLength(1);
  await click(all);
  await click(copy);
  expect(ipc.reviewCopyPatches).toHaveBeenLastCalledWith("snapshot", ["unstaged:panel.ts"]);
  expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Selected: 1/3"));
  expect(vi.mocked(writeText).mock.calls[0][0]).not.toMatch(/notes\.md|local\.txt/);
  await type(filter, "");
  await click(all);
  const untracked = 'input[aria-label="local.txt"]';
  expect(find<HTMLInputElement>(untracked).checked).toBe(false);
  await click(untracked);
  await click('input[aria-label="notes.md"]');
  await click(copy);
  expect(ipc.reviewCopyPatches).toHaveBeenLastCalledWith("snapshot", ["unstaged:panel.ts", "untracked:local.txt"]);
  await click(refresh);
  await click(copy);
  expect(ipc.reviewCopyPatches).toHaveBeenLastCalledWith("snapshot", ["unstaged:panel.ts"]);
  await type(filter, "nonexistent");
  expect(find(copy).disabled).toBe(true);
});

it("locks the selection while waiting for the clipboard", async () => {
  let written!: () => void;
  vi.mocked(writeText).mockReturnValueOnce(new Promise<void>(resolve => { written = resolve; }));
  await open({ repoPath: "/repo", kind: "worktree" });
  await click(copy);
  expect(find<HTMLInputElement>(filter).disabled).toBe(true);
  expect(find<HTMLInputElement>(".review-file-row input").disabled).toBe(true);
  expect(find(all).disabled).toBe(true);
  await act(async () => written());
  expect(find<HTMLInputElement>(filter).disabled).toBe(false);
});

const range: ipc.ReviewSnapshot = {
  ...worktree, mode: "range", base: "B", head: "C", liveHead: "C", fingerprint: null,
  baselineStatus: "ready", baseline: { identity: "physical", head: "B" }, canMarkReviewed: true,
  files: [file("badge.ts", "range")],
};

it("blocks stale actions during a range edit and refreshes the exact draft", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue(range);
  await open({ kind: "range", repoPath: "/repo", base: "B", head: "HEAD" });
  await type(".review-range input", "A");
  expect(find(copy).disabled).toBe(true);
  expect(find(".review-primary").disabled).toBe(true);
  await click(copy);
  await click(".review-primary");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  expect(writeText).not.toHaveBeenCalled();
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...range, base: "A" });
  await click(refresh);
  expect(ipc.reviewSnapshot).toHaveBeenLastCalledWith({ kind: "range", repoPath: "/repo", base: "A", head: "HEAD" });
  await click(copy);
  expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Base: A"));
});

it("lets the file filter narrow copy but requires the whole range to be visible before acknowledgement", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...range, files: [...range.files, file("billing.ts", "range")] });
  await open({ kind: "range", repoPath: "/repo", base: "B", head: "HEAD" });
  await type(filter, "badge");
  expect(find(".review-primary").disabled).toBe(true);
  expect(find(".review-baseline").textContent).toContain("hides 1");
  await click(".review-primary");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  await click(copy);
  expect(ipc.reviewCopyPatches).toHaveBeenCalledWith("snapshot", ["range:badge.ts"]);
  await click(".review-baseline button");
  expect(find<HTMLInputElement>(filter).value).toBe("");
  expect(container.querySelectorAll(".review-file-row")).toHaveLength(2);
  expect(find(".review-primary").disabled).toBe(false);
  await click(".review-primary");
  expect(ipc.markReviewed).toHaveBeenCalledExactlyOnceWith("snapshot", null);
});

it("offers the earlier changes and only resets a different baseline after a separate confirmation", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...range,
    baseline: { identity: "physical", head: "A" }, canMarkReviewed: false, canResetBaseline: true });
  await open({ kind: "range", repoPath: "/repo", base: "B", head: "HEAD" });
  expect(container.querySelector(".review-primary")).toBeNull();
  expect(container.querySelectorAll(".review-baseline button")).toHaveLength(2);
  await click(".review-baseline button:last-child");
  expect(document.activeElement).toBe(find(".review-baseline button:first-of-type"));
  await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  expect(document.activeElement).toBe(find(".review-baseline button:last-child"));
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  await click(".review-baseline button:last-child");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  await click(".review-baseline button:first-of-type");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  await click(".review-baseline button:last-child");
  await click(".review-baseline button:last-child");
  expect(ipc.markReviewed).toHaveBeenCalledExactlyOnceWith("snapshot", "A");
  expect(ipc.reviewSnapshot).toHaveBeenLastCalledWith({ kind: "sinceReviewed", repoPath: "/repo" });
});

it("requires a separate confirmation to bind a replaced clone at the same HEAD", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...range, mode: "sinceReviewed", base: "C", files: [],
    baseline: { identity: "previous", head: "C" }, baselineStatus: "repository_changed",
    canMarkReviewed: false, canResetBaseline: true });
  await open({ kind: "sinceReviewed", repoPath: "/repo" });
  expect(container.querySelector(".review-primary")).toBeNull();
  expect(find(".review-baseline").textContent).toContain("different repository");
  await click(".review-baseline button");
  expect(find(".review-baseline").textContent).toContain("Use C as the baseline");
  await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  expect(find(".review-baseline").textContent).toContain("different repository");
  await click(".review-baseline button");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  await click(".review-baseline button:last-child");
  expect(ipc.markReviewed).toHaveBeenCalledExactlyOnceWith("snapshot", "C");
});

it("loads one untracked path on explicit access and keeps over-budget files out of the batch", async () => {
  const deferred: ipc.ReviewFile = { ...files[2], untrackedState: "deferred" };
  const large: ipc.ReviewFile = { ...file("capture.bin", "untracked"), untrackedState: "size_limit" };
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...worktree, files: [files[1], deferred, large] });
  await open({ kind: "worktree", repoPath: "/repo" });
  await click(all);
  expect(ipc.prepareUntracked).not.toHaveBeenCalled();
  expect(find<HTMLInputElement>('input[aria-label="capture.bin"]').disabled).toBe(true);
  await click('input[aria-label="local.txt"]');
  expect(ipc.prepareUntracked).toHaveBeenCalledExactlyOnceWith("snapshot", deferred.id);
  await click(copy);
  expect(ipc.reviewCopyPatches).toHaveBeenCalledWith("snapshot", [files[1].id, deferred.id]);
  expect(ipc.validateReview).toHaveBeenCalledExactlyOnceWith("snapshot", [files[1].id, deferred.id]);
  expect(writeText).toHaveBeenCalledWith(expect.stringContaining("exceed the 256 MiB review budget"));
  await click(refresh);
  await click('.review-file-row input[aria-label="local.txt"] + button');
  expect(ipc.prepareUntracked).toHaveBeenCalledTimes(2);
  expect(find<HTMLInputElement>('input[aria-label="local.txt"]').checked).toBe(false);
});

const first: ipc.ReviewSnapshot = {
  ...range, mode: "sinceReviewed", id: "first", branch: "refs/heads/main", base: null,
  files: [], baselineStatus: "missing", baseline: null,
};
const since: ipc.ReviewRequest = { kind: "sinceReviewed", repoPath: "/repo" };

it("shows real choices without empty diff tools and starts only after explicit confirmation", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue(first);
  await open(since);
  expect(container.querySelector(".review-files")).toBeNull();
  expect(container.textContent).not.toContain("Copy as AI context");
  await click(".review-start");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
  expect(find(".review-confirm").textContent).toContain("main");
  expect(find(".review-confirm").textContent).toContain("/repo");
  await act(async () => { window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" })); });
  expect(container.querySelector(".review-confirm")).toBeNull();
  await click(".review-start");
  await click(".review-confirm button:last-child");
  expect(ipc.markReviewed).toHaveBeenCalledExactlyOnceWith("first", null);
});

it("pins the root and merge preview, returns without saving and waits for an explicit range", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue(first)
    .mockResolvedValueOnce(first)
    .mockResolvedValueOnce({ ...range, mode: "latest", base: null, parentCount: 0, canMarkReviewed: false });
  await open(since);
  await click(".review-choice-latest");
  expect(ipc.reviewSnapshot).toHaveBeenLastCalledWith({ kind: "latest", repoPath: "/repo", head: "C" });
  expect(find(".review-interval").textContent).toContain("Empty tree");
  await click(copy);
  expect(writeText).toHaveBeenCalledWith(expect.stringContaining("Base: empty tree"));
  await click(".review-tabs button");
  vi.mocked(ipc.reviewSnapshot).mockResolvedValueOnce({ ...range, mode: "latest", parentCount: 2, canMarkReviewed: false });
  await click(".review-choice-latest");
  expect(find(".review-interval").textContent).toContain("First parent");
  await click(".review-tabs button");
  await click(".review-choice-range");
  expect(ipc.reviewSnapshot).toHaveBeenCalledTimes(5);
  expect(find<HTMLInputElement>(".review-range input").value).toBe("");
  await type(".review-range input", "A");
  await click(".review-range button");
  expect(ipc.reviewSnapshot).toHaveBeenLastCalledWith({ kind: "range", repoPath: "/repo", base: "A", head: "C" });
  expect(ipc.markReviewed).not.toHaveBeenCalled();
});

it("keeps an unborn checkout useful and never starts a detached review", async () => {
  vi.mocked(ipc.reviewSnapshot)
    .mockResolvedValueOnce({ ...first, baselineStatus: "unborn", head: null, liveHead: null, canMarkReviewed: false })
    .mockResolvedValueOnce({ ...worktree, files: [] })
    .mockResolvedValueOnce({ ...first, baselineStatus: "detached", canMarkReviewed: false });
  await open(since);
  expect(container.querySelectorAll(".review-choice")).toHaveLength(1);
  expect(container.querySelector(".review-start")).toBeNull();
  await click(".review-choice-worktree");
  expect(find(".review-empty").textContent).toContain("No current changes");
  expect(container.querySelector(".review-files")).toBeNull();
  await click(".review-tabs button");
  expect(container.querySelector(".review-start")).toBeNull();
  expect(find(".review-choice-latest")).toBeTruthy();
  expect(ipc.markReviewed).not.toHaveBeenCalled();
});

it("retires a stale start and reloads another window's baseline", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValueOnce(first)
    .mockResolvedValueOnce({ ...range, mode: "sinceReviewed" });
  vi.mocked(ipc.markReviewed).mockRejectedValueOnce(new Error("baseline changed"));
  await open(since);
  await click(".review-start");
  await click(".review-confirm button:last-child");
  expect(find("[role=alert]").textContent).toContain("baseline changed");
  expect(container.querySelector(".review-confirm")).toBeNull();
  await click(refresh);
  expect(find(".review-file-path").textContent).toBe("badge.ts");
  expect(ipc.markReviewed).toHaveBeenCalledTimes(1);
});

it("disables a stale queue target, then shows changes only after explicitly refreshing", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValueOnce({ ...range, mode: "targetChanged",
    files: [], head: "D", liveHead: "D", canMarkReviewed: false })
    .mockResolvedValueOnce({ ...range, head: "D", liveHead: "D", mode: "sinceReviewed" });
  await open({ kind: "fromQueue", repoPath: "/repo", target: {
    identity: "physical", branch: "main", head: "C", baseline: range.baseline,
  }, worktree: false });
  expect(find("[role=alert]").textContent).toContain("main · D");
  expect(container.querySelector(".review-primary")).toBeNull();
  expect(container.querySelector(".review-tabs")).toBeNull();
  await click(".review-empty button");
  expect(ipc.reviewSnapshot).toHaveBeenLastCalledWith(since);
  expect(find(".review-primary")).toBeTruthy();
  expect(ipc.markReviewed).not.toHaveBeenCalled();
});

it("only reads the intervening history for a reverted change on demand", async () => {
  vi.mocked(ipc.reviewSnapshot).mockResolvedValue({ ...range, mode: "sinceReviewed", files: [] });
  vi.mocked(ipc.reviewHistory).mockResolvedValue({
    commits: [{ hash: "C", subject: "revert" }, { hash: "B", subject: "temporary" }], truncated: false,
  });
  await open(since);
  expect(find(".review-empty").textContent).toContain("no net file changes");
  expect(ipc.reviewHistory).not.toHaveBeenCalled();
  await click(".review-empty button:first-of-type");
  expect(ipc.reviewHistory).toHaveBeenCalledExactlyOnceWith("snapshot");
  expect(find(".review-intervening").textContent).toContain("temporary");
  expect(ipc.markReviewed).not.toHaveBeenCalled();
});
