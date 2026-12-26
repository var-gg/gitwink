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
  takePendingReview: vi.fn(), reviewSnapshot: vi.fn(), markReviewed: vi.fn(),
  reviewCopyPatches: vi.fn(), validateReview: vi.fn(),
}));

const file = (path: string, group = "unstaged"): ipc.ReviewFile => ({
  id: group + ":" + path, group, path, oldPath: null, status: "modified",
  insertions: 1, deletions: 0, isBinary: false, oldSize: 1, newSize: 2,
});
const files = [file("notes.md"), file("panel.ts"), file("local.txt", "untracked")];
const worktree: ipc.ReviewSnapshot = {
  id: "snapshot", repoPath: "/repo", repoName: "repo", identity: "physical", branch: "main",
  mode: "worktree", base: "A", head: "A", liveHead: "A", baseline: null, baselineStatus: "missing",
  fingerprint: "content", files, createdAt: 1, canMarkReviewed: false,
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
