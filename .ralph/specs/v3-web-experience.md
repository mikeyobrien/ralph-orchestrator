# Ralph web experience

**Locked intent v1 · Approved UX direction.** Companion to the [run contract](v3-run-contract.spec.md). Examples use the wave comparison as sample data. The cloud and phone scenarios are proposed interactions.

## What should someone see when they return?

A link to a specific run or decision always wins. At the app root, first-time users get New run with an example objective. Returning users see Inbox if there is anything to decide, otherwise Runs. If a request arrives while the user is reading, update the badge and leave the page and focus alone.

| Destination | Primary question | Default view |
| --- | --- | --- |
| Inbox | What needs me? | Decisions, access requests and blocked work. Show whether other work can continue. |
| Runs | What changed while I was away? | Group by waiting, active and finished. Show current work, runner, latest meaningful change and last contact. |
| Run | Can I trust the work or should I intervene? | Last unread milestone, current scope, evidence and steering. |
| Presets | Can I reuse this process? | Workflow, required backends, approval rules and example output. Open the builder from here. |
| Settings | What can run where? | Runner connections, capabilities, permissions and notification preferences. |

Preserve the selected repository, filters, scroll position and decision on back navigation. A run can have several requests. The badge counts unresolved requests the viewer can act on. Only send an immediate notification for a block, requested decision or configured budget threshold. Group retries into the existing request.

## Delegate

The planning conversation is the workbench. Show the evolving intent alongside it, with links back to the messages behind each decision. A precise request can proceed in one turn under existing authority. For an open-ended request, show the ambition, current experiment, findings and next checkpoint. Omit percentage complete and any invented finish line. Make continuation limits visible separately from the goal.

Start with a large objective field and a repository selector. Remember the last preset for that repository. Never carry a permission grant into a new run silently. Ask for the expected outcome in ordinary language. Offer a planning-only start for uncertain scope.

Before submission, show a compact review sentence such as “Run on Reef from main at 66ec4be. Stop after 45 minutes. Leave changes uncommitted.” Let each phrase open the relevant setting. Show the source snapshot, missing tools, model reachability and any data about to leave this device. Distinguish a remote runner from a remote model provider. If a check fails, keep the draft and offer a targeted fix. Disable duplicate submission while resolving the run ID.

For ongoing pursuits, preview the recurring allowance, renewal schedule, next strategy review and permissions before activation. Distinguish “Waiting for renewal” from “Paused by you” and “Needs a decision.” Show what was learned during the last period and why the next experiment is worth doing. Let the user stop recurrence independently of accepting a result.

## Catch up without watching a terminal

For an active run, show the objective, runner, connection freshness, current hat and next checkpoint. Include remaining budget when known. Show unknown cost as unavailable. Count completed criteria separately from tests. Never derive percentage complete from the position of a hat in a loop.

On return, anchor a short summary above the first unread event. For example, “Helium finished the prototype. QA found two cases where a later wave would run. One decision is waiting.” Each sentence opens its source event. Collapse repeated attempts into one expandable entry retaining each attempt and error. Show parallel workers under their parent step. A second QA pass appears as QA · attempt 2 with a link to the triggering change.

Keep Activity, Changes, Evidence and Logs on the same run URL with deep links for a file, check or event. Selecting a file opens its diff at the recorded revision. A range selection can attach lines to a steering draft. If those lines change before sending, show the newer diff and ask the author to refresh the attachment. Preserve drafts per run and never auto-submit on reconnect.

## Steering that can be verified

| Intent | Before sending | After sending |
| --- | --- | --- |
| Guide | “Deliver at the next handoff.” | Show who received it and link to the response. Do not claim it was followed without evidence. |
| Change scope | Compare current and proposed requirements, show affected work, approvals and permissions. | Show new scope revision, stop dispatch against the old plan, then link the revised plan and new QA pass. |
| Pause | Show active workers and the next safe checkpoint. | Show Pausing until workers are accounted for. Offer interrupt separately. |
| Interrupt | Explain which actions can still finish and any partial files to inspect. | Report actual worker outcomes and allow recovery from a known checkpoint. |
| Cancel | Identify the run and explain that completed external actions remain. | Preserve the diff, evidence and final status. |

A receipt is attached to the original message. Show Sending locally, Queued when recorded by the runner, Received when delivered, then Applied or Rejected with a reason. For ordinary advice, Acknowledged can be the final state. The interface must never substitute a transport acknowledgement for successful execution.

If connectivity fails after sending, show “Confirmation pending. Last contact 2 minutes ago.” Reconcile the command ID before offering a retry. When offline, allow drafts and cached evidence marked with their revision and timestamp. Do not queue an approval for automatic submission. If the runner cannot be reached, state explicitly that work may still be running.

## Review and accept

Each request should answer four questions in order. What decision is needed? What changed? What evidence supports it? What will the button do? Point to the strongest contrary evidence alongside the recommendation. The wave comparison should show the six malformed fixtures caught by the alternative as well as the additional 101 lines. Identify the fixtures as synthetic and link the measurement method.

1. **Verdict.** Show a one-sentence recommendation, the main trade-off, limits and the effect of each action.
2. **Criteria.** Expand a claim to see the expected result, observed result, revision and reviewer.
3. **Proof.** Open the relevant diff, test output or measurement in context. Separate targeted tests from workspace results and missing checks.
4. **Record.** Open the standalone HTML packet, print or download the archive. Include superseded findings with their original revision.

A recommendation can be accepted with no Git operation. Applying a patch, creating a commit, pushing and publishing a review each require a named action with an explicit target. When a decision is superseded, show who acted and when. Keep any unsent comments and offer a link to the current revision. Never silently apply them to the next decision.

## Responsive interface

- **Wide desktop, 1280 px and up.** Use a 224–256 px navigation rail, flexible reading column and 320–400 px inspector. A scope preview replaces the inspector. Keep the source context visible. The Inbox uses a request list and reading pane.
- **Tablet and compact desktop, 768–1279 px.** Collapse navigation first. Move the inspector into a dismissible panel when the reading column would fall below 560 px. Preserve the active tab and focus on close.
- **Phone, below 768 px.** One column. A notification opens the exact request. Place the consequence text immediately above the action. Use a full-screen scope review with a visible return to draft. Keep the keyboard clear of the composer and use stacked diffs by default.
- **Visual system.** White reading surface, pale neutral navigation, dark ink text. Reserve serif type for the run title and decision question. Use 16 px sans body text, 14 px controls and 13 px monospace for paths and evidence. Use 4 px spacing increments, 8 px control radii, 44 px minimum touch targets and visible keyboard focus. Pair every status color with a word or icon.
- **Attention.** Keep the reader's scroll position stable. Show a “3 new updates” affordance while scrolled away. Announce milestones and command receipts through a polite live region. Avoid announcing streaming logs. Support reduced motion. Escape closes a panel without sending. Keyboard navigation must never approve an action merely by opening a request.

## Prototype tests

Use two clients and a disposable repository. These are targets for the first usability study.

| Exercise | Observable pass condition |
| --- | --- |
| Return to eight runs, two waiting | Identify which run is blocked and why within 10 seconds. |
| Start a cloud run with uncommitted files | Explain what is uploaded and whether Ralph can commit before starting. |
| Redirect during QA | Predict the next checkpoint and identify the invalidated approval before confirming. |
| Disconnect after sending a redirect | Find the original receipt after reconnect. Exactly one scope revision is created. |
| Review from a phone | Locate the evidence behind a claim within two disclosures and explain the effect of acceptance. |
| A second reviewer acts first | Stale submission cannot land. The first reviewer sees the resolved outcome and retains their draft. |
| Compare targeted and workspace failures | Correctly distinguish the 102 passing targeted tests from the separate workspace failures. |
| Use keyboard only at 200% zoom | Inspect proof, return to the decision, request changes and verify the receipt without losing focus. |
