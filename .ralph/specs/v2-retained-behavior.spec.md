# Preserve accepted behavior across requests

Approved v2 experiment (user selected all directions, ranked and prioritized) inspired by From Tasks to Projects (https://arxiv.org/abs/2612.21569, Dec 14). Test the gap between satisfying the latest request and preserving the team's earlier decisions. This is an adaptation, not a reproduction of the benchmark.

Add an opt-in local Ralph CLI check and integrate it into Code Assist Astra's existing QA turn. Keep a small project-owned record of stable requirement IDs, observable behaviors, the files they concern and how to verify them. Select only affected active requirements from the baseline for a change, including new and removed files, with an explicit path to replace obsolete requirements and record why. Do not silently drop or weaken a prior requirement. Reuse existing project checks. Never execute arbitrary commands from the record. Show retained, failed and unverified results separately and withhold signoff on gaps. No project record means no new setup, turns or checks. No cloud or v3 changes.

Validate with CLI integration tests and two successive requests on a disposable project. The second request must pass on its own while breaking an earlier requirement. Detect the loss, repair and recheck, and exercise intentional revision and unrelated changes. Distinguish deterministic validation of submitted results from proof of test execution. Run cargo test and replay smoke.

## Priorities within the approved experiment

1. Retain accepted behavior. Compare project obligations to the Git baseline so checking only the newest request cannot hide an older regression.
2. Adapt the review plan. Borrow diagnosis, explicit control flow and reuse of verified facts from [Code as Orchestration](https://arxiv.org/abs/2612.03504). Compute the next action from the scoped results. Recheck stale inputs, repair failures and retain unaffected checks. Keep the action set bounded to v2 handoffs. The paper evaluated research and reasoning tasks. This is a coding pilot, not a reproduction of its results or an interpreter for model-generated scripts.
3. Keep context small. [HarnessTax](https://arxiv.org/abs/2612.05657) motivates sending only affected requirements and actionable gaps to the next hat. Measure selected versus total checks separately from actual model time.
4. Stop repeated failures with no new evidence. [Self-Induced Livelock](https://arxiv.org/abs/2612.29384) studied repeated tool actions inside harnesses. Use the narrower signal available at Ralph's review boundary, a failed check on unchanged inputs after repair. Route to diagnosis instead of another blind repair.

No automatic promotion of generated code, edits to the underlying model harness or extra model rounds for clean reviews.

## Reproduction and outcome

The usage export accepted model rows in first-seen order. A second request added total tokens. An injected change enumerated object keys, making the output look correct for ordinary names but silently reordering numeric strings. Both the new total test and the original general test passed.

The CLI selected one of two recorded requirements. The ordering check failed on the draft. Submitting the failure produced `repair`. Repeating it against identical inputs produced `diagnose`. Submitting the initial failure against repaired code produced `verify`. After a fresh successful check it produced `ready`. The print requirement was unrelated throughout.

This measures a deliberate regression on one small project. It does not estimate the rate of regressions on real projects. Check coverage depends on declared paths. The CLI validates reviewed results, not the provenance of their contents. Signed review remains an agent responsibility.
