# Review queue and first run

**0.14.0 behavior and acceptance plan, 2026-12-27.** First review, the
optional queue and the introduction are implemented. The moderated pilot
and timeline folding below remain proposals. See the [architecture](architecture.md)
and the [original work review scope](work-review-plan.md).

## Two outcomes to test

1. After several agents work in parallel, find the checkout that advanced,
   inspect all net changes since its saved point, and leave the other
   checkouts untouched.
2. On a new installation, open a real diff without instructions, then know
   how to summon gitwink again. Viewing a diff must never imply that the
   person wants to start tracking a branch.

Keep **Timeline** as the initial destination. Offer **Review queue**
(`검토할 작업`, `レビュー待ち`) beside it, with a count of confirmed advances.
No background badge, notification, account, analytics or remote service is
needed. Try the queue as a secondary view before considering any default change.

## 1. Review queue

### What the number means

One work item is the **current checkout of one registered worktree**.
Resolve its canonical path through the catalog and use the existing review
key of worktree path and full branch ref. The common Git directory identity
guards that key against replacement. Two linked worktrees with the same
commit still have independent decisions. Resolve path aliases before
counting. Never infer an agent from an author's name.

The selected repository set carries across. Hide the timeline's date,
author and branch filters in this view, with “Current checkouts · all dates”
beside the scope. Restore the exact filters, anchor and keyboard focus on
return. An existing text search remains a timeline search. No queue result
should disappear because it is older than seven days.

| State | Inclusion rule | Primary action |
| --- | --- | --- |
| Changed · 검토할 작업 | Matching identity, saved point is a strict ancestor of live HEAD | Open the existing **Since last review** comparison |
| Checking · 확인 중 | Ref, identity or ancestry is still unresolved | Keep the previous position with a progress indicator |
| Needs attention · 기준 확인 | Lost commit, non-descendant, replaced repository or detached checkout | Explain the cause and offer an explicit comparison or reconnection |
| Unavailable · 연결 확인 | Missing or unreadable path, or a network checkout awaiting a direct probe | Retry just this path, keep the saved point |
| Not started · 시작 전 | Attached branch without a baseline | Open the first review choices below |
| No commits · 첫 커밋 전 | Unborn branch | Open **Current changes**, without a baseline action |
| Up to date · 확인 완료 | Matching identity and identical saved and live commits | Keep collapsed with an optional history link |

Only **Changed** contributes to the badge. When one path has advanced and
two are unresolved, display “1 ready · 2 to check”. Zero verified advances
while checks remain is never an all-clear. Hide excluded repositories and
their aliases completely. A branch switch changes the active key and leaves
the old branch's decision intact. Detached HEAD gets an explicit commit
view with no implicit attribution to the previous branch.

### Row, interaction and recovery

- Put changed paths first, ordered by tip time then canonical path and full
  ref. Show folder name, unambiguous parent suffix for duplicate names,
  branch, previous and current short IDs, and latest subject. Do not load
  patches or invent a commit/file count for an unopened row. A link expands
  the full path and IDs. Attention and unavailable paths follow with visible
  counts. Collapse Not started and Up to date by default.
- **Enter** or a row click asks for a fresh review snapshot. Recheck the
  target against the row. If a branch or HEAD moved, show the new target
  and ask to refresh. Opening, scrolling, copying, following an agent link,
  or closing never writes the baseline. No action switches branches, fetches,
  stages files or writes refs.
- The detail title identifies both revisions. Show exact net files only
  after the comparison succeeds. If commits cancel out, explain “New commits,
  no net file changes” and offer the intervening history. If the comparison
  is unavailable or over budget, keep the item pending. Do not equate an
  empty *explicit* range with a new review.
- **Reviewed through this HEAD** uses the existing native snapshot and
  compare-and-swap transaction. A file filter that hides paths must be
  cleared. A partial commit range offers **Review from saved baseline**
  before a separate two-step move. For a replaced repository at the same
  commit, the only write is confirmed reconnection. An error keeps the
  previous point and the row, with refresh and retry.
- After success, re-read just that path. Move it to Up to date only if the
  live branch still matches the saved point. If D arrived just after saving
  C, show C to D. Return focus to the next item or the section heading.
  Open queue windows refresh on a local baseline-change event. A later
  summon rechecks state even after a missed event.
- **Current changes** is an explicit separate action. Uncommitted files
  do not add to the badge. A checkout at its saved HEAD can still have
  uncommitted work. Say “No newer commits” instead of “Folder clean”.

### Work limits

Render cached labels and placeholders first. Resolve visible **local** paths
before the rest, using two blocking workers as the initial test budget.
Batch-read baseline rows in one SQLite read transaction, release it, then
check Git outside the transaction. Start with registered checkouts that
have saved points. No repository-wide filesystem search, full history
indexing, copy generation or worktree status walk on queue entry.

Compare saved and live IDs before the ancestry check. Reuse a verdict only
for the same catalog lifecycle, physical identity, path, full branch, saved
point and tip. Watcher events invalidate the affected path. Validate the
visible set on summon and defer the remainder to bounded batches. Cancel
queued work on hide, scope change or tab exit, and discard late responses
by request generation. A stalled network share must not occupy local worker
slots. A retry on it needs the existing isolated network path or a separate
bounded worker. Keep the queue in memory. No second table of review status.

### Acceptance fixture

Register `orbit/main` and linked `orbit-agent/agent`, each reviewed at A.
An independent clone `orbit-copy/main` is also at A with no baseline.
Create B adding `billing.ts` and C adding `badge.ts` on the agent checkout.

| Action | Required observation |
| --- | --- |
| Open queue | One changed checkout, one up to date, one not started |
| Open the changed checkout | A → C contains both files, queue still shows one |
| Inspect B → C only, close | A stays saved and both files remain in the next review |
| Advance to D while viewing A → C | Stale save fails, refresh offers A → D |
| Complete A → D | Only the agent checkout changes. The independent clone remains untracked by review |
| Rewrite D away or lose the drive | Affected row moves to the right recovery group, old decision is preserved |
| Exclude and restore one path | No ghost row or alias while excluded. Check identity before reusing a decision |

**Separate experiment.** Folding repeated timeline entries is optional and
outside the first queue version. Apply path permissions and filters before
grouping by verified common Git directory identity plus full commit ID.
Keep unknown identities separate. Preserve access to every original path,
including across page boundaries. In the fixture, seven cached rows fold
to four. Grouping by hash alone would yield three and collapse the clone.
Test totals, page cursors, expanded state and arrow navigation together.

## 2. First launch and first review

### Activation contract

The cold process currently starts with a hidden panel. A second ordinary
launch already summons it. `control::accept_app_argv` owns both valid
requests and visible parse errors. `initial_scan_completed` records a disk
scan and `gitwink.firstRunTipSeen` describes a search tip. Neither tells us
that somebody saw the panel.

Capture a new-profile decision **before** startup creates settings or a
cache. Store one local, versioned introduction state with the settings.
Treat a pre-existing profile without that key as an upgrade and leave its
startup behavior alone. A read error must not reset an established profile.
Keep the new-profile state pending across control-only or background starts
so the next real user activation can present it. Distinguish that state
from the per-worktree review baseline.

| Invocation | First panel behavior | Introduction state |
| --- | --- | --- |
| Fresh profile, confirmed user activation | Restore geometry and pin, wait for UI readiness, show and focus once | Consume only after the visible panel acknowledges painting the introduction |
| Cold background start, login item, updater relaunch or service launch | Keep the current background behavior | Leave pending |
| Cold or forwarded control request, including a malformed one | Deliver the requested target or its own error, never cover it with a tour | Leave pending |
| Tray, registered shortcut or second ordinary launch while pending | Summon the existing panel once, with the same inline introduction | Consume on visible acknowledgement |
| Existing profile or subsequent cold start | Preserve normal tray start | No automatic introduction |
| Conflicting signals or failed show | Prefer the target already in progress. On ambiguous origin stay in the tray | Retry on the next explicit summon, without an idle retry loop |

**Launch classification.** A bare executable path is ambiguous. Windows
checks [shortcut startup information](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/ns-processthreadsapi-startupinfoa)
for a visible Start Menu, Desktop or taskbar shortcut outside Startup.
Packaged Windows launches require an ordinary, non-prelaunch
[Launch activation](https://learn.microsoft.com/en-us/uwp/api/windows.applicationmodel.appinstance.getactivatedeventargs).
macOS samples activity before the runtime can activate the app, then checks
the [default launch key](https://developer.apple.com/documentation/appkit/nsapplication/launchisdefaultuserinfokey)
and an open-application event without a login or service reason.
An unknown cold start stays quiet. The next explicit summon can show the
pending introduction. A standalone `--show-panel` requests a summon and
updater restarts use `--background`. No login item is installed.

Use a single pending launch token. A newer control delivery wins until
presentation. Make visibility and frontend readiness a handshake so a
fast startup cannot lose the show event. Do not consume on a hidden
webview mount, discovery completion or failed settings write. Collapse
duplicate UI hints into one dismissible line. Keep the existing fetch notice
and preferences independent. The initial view has all repositories in
scope. Never preselect a checkout or issue an extra fetch to populate it.

### The first useful screen

1. Show the ordinary panel with one short instruction. On Windows, “다시 열려면
   트레이 아이콘 또는 Ctrl + Shift + G”. On macOS, describe the menu bar and
   Command key. Use the shortcut that **actually registered**, including
   a successful fallback. On failure, show the tray route and **Change
   shortcut**. A configured string alone is insufficient.
2. If discovery is running, show “저장소를 찾고 있어요” and keep **Choose
   folder** and **Paste path** available immediately through the existing
   empty panel. No timed tour or forced scan. Cancellation keeps the chooser
   available. A bad folder gives a specific inline correction. An excluded
   folder uses the explicit restore flow. No silent reactivation.
3. When an active checkout appears, show its latest commit subject and
   folder. With several, ask the user to choose the target, showing distinct
   path suffixes for duplicate names. Never change focus because a later
   scan returned another candidate. A saved baseline routes to the usual
   review. A new branch opens the choices below.
4. For an attached branch with no saved point, replace the synthetic
   HEAD-to-HEAD empty comparison with one decision surface. Omit the
   file list, empty-file prompt and disabled copy controls until there is
   an actual comparison.

| Choice | What opens | Persistence |
| --- | --- | --- |
| **최근 커밋 보기** · View latest commit | Pinned commit against its first parent. A root compares against the empty tree. Label the parent for a merge | None |
| **현재 변경 보기** · View current changes | Existing staged, unstaged and untracked groups, on demand | None |
| **커밋 범위 선택** · Choose revisions | Existing explicit comparison with full validation | None until a separate valid acknowledgement |
| **이 HEAD부터 검토 시작** · Start here | Explain that only later commits will appear, show folder, branch and short ID, offer Confirm and Cancel | One existing baseline save after native revalidation |

An unborn branch offers Current changes and a hint to return after the first
commit. A missing or unreadable HEAD gets Retry. A legitimate empty worktree
shows one empty state with a way back. A changed HEAD during confirmation
requires a fresh choice. If a baseline appears in another window, reload
that state instead of overwriting it. The user can return to the initial
choices without a saved point. Starting at C is not an assertion that A
through C were read.

### Fit and access

Use the existing 520 × 600 panel as the design center and exercise the
420 × 420 minimum. Wrap actions before clipping at 160% scale. Give the
body a scroll region. No second modal over the tray, forced tutorial,
countdown or color-only state. Keep standard Tab order, arrow navigation
within the list, Enter to open, and Escape to cancel an inner decision
before closing a view. After a folder picker or detail view returns, restore
focus by worktree key. Announce status changes once through a polite live
region. Exercise English, Korean and Japanese, long paths, high contrast,
pinned mode, and a failed global shortcut.

## 3. Delivery and decision criteria

The first three rows describe implementation checks. The fourth is a
proposed study. Automated scenarios do not establish user success rates.

| Slice | Implementation boundary | Exit check |
| --- | --- | --- |
| A · First review | Review launcher, missing-baseline UI and existing commit/worktree routes | Root, merge, unborn, empty and concurrent HEAD cases. No baseline until explicit confirmation |
| B · Queue | Read model over catalog and review store, bounded native reads, optional panel tab | Acceptance fixture, offline isolation, cancellation, watcher invalidation and keyboard return pass. Zero file-body reads just to list rows |
| C · First manual launch | Native launch classification, actual shortcut result, settings, panel-ready acknowledgement | Windows and macOS activation matrix passes. Background, upgrades and control calls never trigger an unsolicited introduction |
| D · Evaluation | Local moderated comparison using synthetic repositories | Advance only with correct decisions and an observable improvement |

For the queue, counterbalance old and new order with two matched repositories.
Ask participants to locate the changed checkout, name both changed files,
then leave without saving. Repeat on the other fixture and explicitly mark
one branch. Record path-choice errors, missed files, unintended writes,
assistance and elapsed time. For a **first** launch use separate fresh users
per variant to avoid teaching the tray shortcut in the other condition.
Ask each to open one real change, close the panel, and summon it again.

Proposed pilot thresholds for iteration, not population estimates:

- No silent skip, wrong-checkout save, injected fetch or unsolicited show
  in any scripted safety case. A single such failure blocks that slice.
- In a five-person queue pilot, at least four find both files unassisted,
  with a lower median time among correct paired trials. Otherwise keep the
  timeline default and revise the cue that caused the wrong choice.
- In a separate five-person first-run candidate group, at least four open
  a diff within 30 seconds and reopen the panel unaided. Compare against a
  fresh control group and record where each attempt stopped.
- Test 0, 1 and 100 catalog entries with a disconnected path. Measure
  time to usable panel, first confirmed row and completion separately.
  Keep the first render independent of Git I/O. Verify zero new background
  queue requests after hide and retain the existing startup and idle budgets.

Keep only local scenario IDs, durations, success and error categories.
Never record real paths, names, messages, commit IDs or clipboard content.
Treat default-tab changes, timeline folding, notification badges and store
screenshots as later decisions after the pilot.
