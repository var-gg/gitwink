import { expect, it } from "vitest";
import type { CommitSummary } from "../types";
import { buildAiContext } from "./copy";
import { boundedContext, patchForClipboard, utf8Bytes } from "./contextBudget";

it("limits UTF-8 bytes including the omission notice, without broken characters", () => {
  const result = boundedContext("한글😀".repeat(10000), 1000);
  expect(utf8Bytes(result)).toBeLessThanOrEqual(1000);
  expect(result).not.toContain("�");
  expect(result).toContain("OMITTED");
});

it("copies exact old and new references and explicit truncation", () => {
  const text = patchForClipboard({ text: "@@ -1 +1 @@\n", truncated: true,
    reason: "patch_byte_limit", oldPath: "before", newPath: "after",
    oldRevision: "base", newRevision: "head" });
  expect(text).toContain("base:before → head:after");
  expect(text).toContain("incomplete");
});

it("does not trim a final patch line, including Markdown hard breaks and CRLF", () => {
  const commit = { summary: "whitespace", timestamp: 1 } as CommitSummary;
  for (const ending of ["  \n", "\t\n", "  \r\n", " \t", "\n+\n"]) {
    const patch = "@@ -1 +1 @@\n-before\n+after" + ending;
    const body = buildAiContext(commit, [], patch);
    expect(body).toContain(patch + (patch.endsWith("\n") ? "" : "\n") + "```");
  }
});
