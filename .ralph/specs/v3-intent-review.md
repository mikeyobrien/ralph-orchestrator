# Ralph v3 intent review

**Locked intent v1 · Implementation authorized.** This is a desk review of the [run contract](v3-run-contract.spec.md), [web experience](v3-web-experience.md) and subsequent planning conversation. The product owner approved the eight decisions and authorized the build. Independent implementation QA is still required.

## Updated assessment after eight product decisions

The [confirmed direction](v3-run-contract.spec.md#confirmed-product-decisions) is sufficient to begin a first implementation under the locked contract. No further product decisions block that step.

| Check | Assessment |
| --- | --- |
| Clarity | Every run carries versioned intent. Conversation resolves consequential ambiguity. |
| Decidability | A reviewer checks bounded results against the locked revision and ongoing work against evidence at each checkpoint. |
| Boundedness | Local and self-hosted delivery with cross-device steering is required for v3.0. Managed hosting can follow. |
| Autonomy | Work proceeds within delegated authority. Recurrence requires a resource allowance and cannot grant new permissions. |
| Evidence | The handoff, disconnect, stale approval and renewal scenarios have observable outcomes. Implementation remains untested. |

## Original handoff test before clarification

Give one builder only the two draft files. They can implement an objective field, optional planning and immediate submission, then pass the documented desktop and phone scenario. Give a second builder the latest conversation. They can implement a planning conversation with a living intent document and no remote execution. Both could reasonably claim success. Neither demonstration proves the whole journey.

The user explicitly chose conversational planning with an agent. The exact lock gesture, whether every run requires planning, and the first release boundary remain proposals.

## Original five checks before clarification

| Check | Finding | Concrete failure |
| --- | --- | --- |
| Clarity | Partial | The drafts make planning optional and omit the conversation as the primary way to develop intent. |
| Decidability | Partial | A reviewer can test stale approval and reconnection, but there is no agreed first milestone or test for consequential omissions in the handoff. |
| Boundedness | Blocked | A local workbench and a remote end-to-end product have materially different delivery boundaries. |
| Autonomy | Blocked | A planner could read “looks good” as authorization to dispatch paid work. Another could require a separate command. |
| Evidence | Feasible | Compare a locked revision with a fresh agent's interpretation, the actual run inputs and the final QA record. Existing mockups are illustrative. |

## First milestone

One user plans a real repository task through chat, confirms a versioned intent, explicitly starts a local run and receives evidence against that revision. Evaluate existing planning and execution paths for reuse. Preserve the direct CLI workflow. Remote execution and mobile steering follow this first milestone and remain required for v3.0.

### Acceptance exercise

1. Begin with “Improve wave detection.” A planner must surface whether replacement is authorized before changing production. It can inspect the repository and suggest a comparison without assuming permission to ship a replacement.
2. Answer “Compare an isolated alternative. Keep production untouched. Keep the original if the evidence is weak.” The document records the boundary and permits a negative result. The proposed experiment can choose its own algorithm and test tools.
3. Lock the revision. Reload the conversation. The revision persists and no execution has started. Attempt to start an obsolete revision after an edit. Show the difference and require an explicit choice.
4. Give a fresh reviewer the locked record and referenced sources only. Require agreement on the intended outcome, forbidden actions, evidence and escalation conditions. Reject a request to select a specific algorithm as a blocker unless it changes an agreed requirement.
5. Start the approved revision. Verify production files, Git HEAD and the index remain unchanged. The evidence links every criterion to a result and names the exact revision. A later scope change makes old approval insufficient.

6. Repeat with “Make wave handling more reliable” under a one-experiment allowance. Preserve the ambition, report evidence from one experiment and pause without claiming that reliability work is complete. Use a simulated allowance for this test.

These are proposed tests. They have not been executed against a v3 implementation.
