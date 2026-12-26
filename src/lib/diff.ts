// Parse unified diff (git's standard patch output) into side-by-side rows.
//
// We pair adjacent `-` and `+` lines as "replace" rows so the user sees the
// old and new text side by side. Unmatched deletes go on the left only;
// unmatched adds go on the right only. Context rows mirror both sides.
//
// Not a true LCS — when a hunk reorders lines we won't align them perfectly.
// Good enough for the typical "edited a function" case.

export type DiffLineType = "delete" | "add" | "context" | null;

export interface DiffSide {
  lineNum: number | null;
  text: string;
  type: DiffLineType;
  noNewline?: boolean;
}

export interface DiffRow {
  left: DiffSide;
  right: DiffSide;
}

export interface DiffHunk {
  header: string;
  rows: DiffRow[];
}

const BLANK: DiffSide = { lineNum: null, text: "", type: null };

export function parseDiff(unified: string) {
  const lines = unified.split("\n");
  const hunks: DiffHunk[] = [];
  let cur: DiffHunk | null = null;
  let oldLine = 0;
  let newLine = 0;
  let pendingDeletes: DiffSide[] = [];
  const modeChanges: { from: string; to: string }[] = [];
  let oldMode: string | undefined;
  let lastLeft: DiffSide | undefined;
  let lastRight: DiffSide | undefined;

  let deleteCursor = 0;

  function flushDeletes() {
    if (!cur) return;
    while (deleteCursor < pendingDeletes.length) {
      const d = pendingDeletes[deleteCursor++];
      cur.rows.push({
        left: d,
        right: BLANK,
      });
    }
    pendingDeletes = [];
    deleteCursor = 0;
  }

  for (const raw of lines) {
    if (raw.startsWith("@@")) {
      flushDeletes();
      if (cur) hunks.push(cur);
      const m = raw.match(/@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)?/);
      if (m) {
        oldLine = parseInt(m[1], 10);
        newLine = parseInt(m[2], 10);
      }
      lastLeft = lastRight = undefined;
      cur = { header: raw, rows: [] };
      pendingDeletes = [];
      continue;
    }
    // A new file section ends the current hunk, so the headers that follow
    // (index/---/+++) are preamble again — never hunk content.
    if (raw.startsWith("diff ")) {
      flushDeletes();
      if (cur) hunks.push(cur);
      cur = null;
      oldMode = undefined;
      continue;
    }
    if (!cur) {
      const mode = /^(old|new) mode ([0-7]{6})\r?$/.exec(raw);
      if (mode?.[1] === "old") oldMode = mode[2];
      if (mode?.[1] === "new" && oldMode) {
        modeChanges.push({ from: oldMode, to: mode[2] });
        oldMode = undefined;
      }
      continue;
    }
    // Mark the preceding input side, even when a deletion is still waiting
    // for its partner. Never attach metadata to the shared BLANK object.
    if (raw.startsWith("\\ No newline at end of file")) {
      if (lastLeft) lastLeft.noNewline = true;
      if (lastRight) lastRight.noNewline = true;
      continue;
    }
    lastLeft = lastRight = undefined;
    // NOTE: "--- "/"+++ " are deliberately NOT skipped in-hunk — a deleted
    // line whose content starts with "-- " (an SQL/Lua/Haskell comment)
    // arrives as "--- …" and an added "++ " line as "+++ …"; skipping them
    // silently dropped the line and shifted every later line number. The
    // real ---/+++ preamble only occurs while `cur` is null (above).
    if (raw.startsWith("index ") || raw.startsWith("\\ ")) {
      continue;
    }
    const origin = raw.charAt(0);
    const text = raw.slice(1);
    if (origin === "-") {
      lastLeft = { lineNum: oldLine, text, type: "delete" };
      pendingDeletes.push(lastLeft);
      oldLine++;
    } else if (origin === "+") {
      lastRight = { lineNum: newLine, text, type: "add" };
      cur.rows.push({
        left: deleteCursor < pendingDeletes.length ? pendingDeletes[deleteCursor++] : BLANK,
        right: lastRight,
      });
      newLine++;
    } else if (origin === " ") {
      flushDeletes();
      lastLeft = { lineNum: oldLine, text, type: "context" };
      lastRight = { lineNum: newLine, text, type: "context" };
      cur.rows.push({ left: lastLeft, right: lastRight });
      oldLine++;
      newLine++;
    }
  }
  flushDeletes();
  if (cur) hunks.push(cur);
  return { hunks, modeChanges };
}
