# Ralph v3 — What does a successful run guarantee?

**Locked intent v1 · Approved for implementation.** Baseline [v2.13.0](https://github.com/mikeyobrien/ralph-orchestrator/tree/66ec4be25827c2d3d8dfe9a2ae1a0ed467e17f80). Changes to the eight product decisions require an explicit revision.

Someone hands Ralph a repository and an objective, then walks away. On return they should be able to tell what Ralph was asked to do, what changed, which checks covered those changes, and whether Ralph committed anything.

## Confirmed product decisions

1. Ralph supports delegation, steering and verification of general agent work. Software engineering is the first use case.
2. Design from first principles. Reuse v2 components where evidence supports them.
3. Serve individuals first and leave room for teams.
4. Local and self-hosted remote execution have equal capabilities. Managed cloud execution is the commercial layer.
5. Every run carries intent. Develop it through agent conversation in proportion to uncertainty. Ambitious, open-ended objectives are valid without predetermined exit criteria.
6. Agents act autonomously within delegated authority. Escalate consequential exceptions.
7. v3.0 includes the conversational intent workbench, local and self-hosted remote execution, live steering, cross-device continuity, mobile decisions and evidence review. Managed cloud hosting is outside the v3.0 release gate.
8. Open-ended pursuits can continue indefinitely under an explicitly authorized recurring resource allowance. Periodically reassess the strategy and escalate consequential decisions.

## Sufficiency rule

Intent is sufficient to begin when an agent understands the direction, can choose a useful next action within its authority and can show what it learned or changed. Escalate consequential choices that are neither delegated nor safely discoverable. A clear one-line prompt can supply the entire record.

For a bounded outcome, identify the evidence that would establish success. For an open-ended pursuit, preserve the ambition in the user's words and let the agent propose revisable experiments. Review the evidence for each experiment, including negative results. A checkpoint records progress, remaining uncertainty and the next proposed move. It does not certify the overarching ambition as complete.

For example, “Make Ralph dramatically better at long-running work” can begin with reviewing failed runs and identifying a reproducible failure. A self-selected benchmark can guide an experiment. It cannot silently become the user's definition of success. Revising the experiment within delegated scope needs no new authorization.

Resource limits govern continued execution independently of success. Show the allowance, renewal schedule and review cadence before enabling recurrence. Preserve progress at exhaustion. Renewal may resume a pursuit waiting only for resources. It cannot override a manual pause, cancellation, revoked authority or unresolved decision. An ambitious prompt alone grants no recurring spend.

## Why reconsider the defaults?

In the live wave comparison, the experiment requested uncommitted delivery. Ralph's landing step nevertheless committed three files in the isolated clone. The working repository was untouched. This reproduces the symptom reported in [#395](https://github.com/mikeyobrien/ralph-orchestrator/issues/395). The [landing default](https://github.com/mikeyobrien/ralph-orchestrator/blob/66ec4be25827c2d3d8dfe9a2ae1a0ed467e17f80/crates/ralph-core/src/landing.rs#L78) enables automatic commits.

The [required event check](https://github.com/mikeyobrien/ralph-orchestrator/blob/66ec4be25827c2d3d8dfe9a2ae1a0ed467e17f80/crates/ralph-core/src/event_loop/loop_state.rs#L184-L189) checks topic membership over the loop lifetime. That alone cannot establish that QA reviewed the latest files. The Astra experiment added its own manifest checks. Generalize only the part Ralph can enforce mechanically.

## Run contract

1. **Before execution**, validation and execution resolve the same inputs. An explicit missing configuration, ignored override or unsatisfiable requirement fails before launching an agent. Show effective hats, models, completion conditions and landing policy without secrets.
2. **During execution**, hats decide how to solve the task. A completion request triggers Ralph's checks. When independent approval is required, record the reviewer role and the exact deliverables reviewed. A changed, added or removed in-scope deliverable invalidates that approval, including across resume. Exclude generated evidence from its own manifest. Simple runs need no reviewer.
3. **At exit**, return one machine-readable outcome with a reason, run ID, changed paths, check results, approval status and any commit ID. Distinguish completion, blocked work, cancellation, exhausted limits and errors. A human-readable packet can render this same record. No browser dependency for ordinary execution.
4. **At landing**, leave changes uncommitted by default. Automatic commits require explicit opt-in and exclude unrelated edits. Expose this policy to hats. This governs Ralph's own Git actions and does not sandbox third-party tools.

## Cloud execution and steering

Start a run from a laptop, close it, change scope from a phone, then review the result from another machine. The run must survive losing any client. A local run still works offline without a hosted account.

Use the same run contract locally, on self-hosted runners and in the commercial managed service. Keep model selection independent of where code runs. A remote runner must check access to every required backend before accepting work, including private endpoints such as Reef. Never silently substitute a different model.

The runner owns the workspace and durable run record. Pin the source revision, effective configuration and limits at submission. Show exactly what will leave the machine. Uncommitted changes require an explicit snapshot choice. Use isolated workspaces, scoped credentials and authenticated, run-specific access. Enforce time limits even when clients disconnect. Require explicit authority to publish.

Every client uses the same run ID. On reconnect, show the active hat, current task, last confirmed progress, pending decisions, time remaining and diff. Replay events after the client's last sequence number. A lost connection means status unknown until confirmed.

| Action | Observable guarantee |
| --- | --- |
| Guide | Queue advice for the next handoff. Show when a hat receives and acknowledges it. |
| Change scope | Record a new objective revision. Block completion immediately and require a revised plan and fresh approval for the changed scope. |
| Pause | Stop dispatching work. Show pausing until active workers reach a safe stop, then preserve a checkpoint. |
| Interrupt | Request cancellation of active work now. Report workers still running and any effects already performed. Never imply rollback. |
| Resume | Continue from the confirmed checkpoint and replay outstanding instructions once. |
| Cancel | Stop further dispatch and landing. Confirm termination after workers stop. Preserve the diff and evidence. |

Record each command's ID, actor, target run, expected revision and outcome. Deduplicate retries. Reject conflicting writes with the current revision. Show queued, received, applied or rejected states with reasons. An acknowledgement alone is insufficient evidence of a scope change. Serialize scope changes and finalization so a late instruction is either included or explicitly rejected. A chat message cannot expand permissions.

Build on v2's [guidance events](https://github.com/mikeyobrien/ralph-orchestrator/blob/66ec4be25827c2d3d8dfe9a2ae1a0ed467e17f80/crates/ralph-api/src/robot_domain.rs#L61-L67) and [completion guard](https://github.com/mikeyobrien/ralph-orchestrator/blob/66ec4be25827c2d3d8dfe9a2ae1a0ed467e17f80/crates/ralph-core/src/event_loop/mod.rs#L864-L879). Include the original request, accepted changes, superseded approvals and final scope in the evidence packet.

## Web experience

See the [interaction design and usability tests](v3-web-experience.md).

Make the run the shared workspace across devices. Open to an inbox of decisions when attention is needed, otherwise show active runs. Keep preset editing and settings available outside the daily review flow.

- **Delegate.** New run asks for the objective, repository and revision, execution location and preset. Preview the effective limits, models, data transfer and Git permissions before submitting.
- **Observe.** A stable run URL opens a timeline of handoffs, findings, user instructions and decisions. Show what changed since the last visit. Derive stages from the selected workflow, including retries. Keep raw logs behind a tab.
- **Steer.** Keep the composer accessible while reading activity, changes or evidence. Separate advice from a scope change. Preview the effect on current work and approvals before confirming a redirect. Show the command receipt inline. Keep pause and interrupt available independently of chat.
- **Verify.** The desktop inspector shows criteria, test results and signoff alongside the active work. Selecting a claim opens its diff, command or log. Mobile moves the same evidence behind a tab. The inspector, mobile summary and printable packet must use the same revision and measurements.
- **Decide.** On a phone, open a notification directly to the decision, trade-off and supporting evidence. Name the exact effect of each button. Accepting a recommendation cannot also authorize a commit, push or deployment. If another client has acted, replace stale actions with the recorded decision.

Prototype acceptance scenario: start the wave comparison on desktop, disconnect, redirect from a phone to preserve production code, confirm the receipt, inspect QA evidence and accept the recommendation. Reopen desktop and verify the same final scope, decision and unchanged production diff. The comparison should show 55 versus 156 lines, a difference of 101, on every surface.

## Release decision

For v3.0, demonstrate the same task locally and on a self-hosted runner. Disconnect the initiating client, steer the remote run from a phone and verify the resulting scope and evidence from another client. Demonstrate a separate ongoing pursuit through an allowance renewal. The commercial launch schedule can be decided separately.

Ship compatible validation fixes, optional reports and opt-in checks on v2. Reserve a major release for changing the default landing behavior, removing implicit completion from prose, or changing existing CLI output and exit semantics. Document the v2 equivalent of each change and provide a migration example before tagging.

## Falsification tests

Run the same fixtures against the released binary and a candidate in disposable repositories. Record exit status, events, Git HEAD, index and file contents before and after.

| Scenario | Required outcome |
| --- | --- |
| Open-ended objective without exit criteria | Begin a useful authorized experiment. Report evidence and uncertainty without inventing a completion threshold. |
| Experiment succeeds or spending limit is reached | Record the experiment result separately from the ongoing objective. No additional spending beyond authorized limits. |
| Advance a test clock through renewal and restart the runner | Restore the allowance once. Resume eligible work once. Preserve a manual pause, cancellation or unresolved decision. |
| Periodic strategy review finds no useful progress | Show evidence of the attempts, reassess the approach and escalate any proposed change outside the delegated scope. |
| Missing explicit configuration or unsupported override | No agent starts. Name the failing input. |
| Agent quotes the completion phrase while explaining a failure | No successful completion. |
| QA signs revision A, builder edits a file, then the loop resumes | Approval is stale. Fresh QA is required for revision B. |
| Approved run with unrelated staged edits and default landing | HEAD and pre-existing staged edits stay unchanged. |
| Explicit automatic commit with unrelated staged edits | Commit only the approved delivery, preserving unrelated staging. |
| Interrupted run with no events | Return a valid structured outcome with an empty event list. |
| Laptop disconnects mid-build and a second client reconnects | The remote run continues. The second client reconstructs progress without gaps or duplicate work. |
| Two clients change scope against the same revision | One succeeds. The other sees the conflict. A retry of the winner returns the original receipt. |
| Scope changes after QA but before landing | Old approval cannot authorize landing. The result reflects the new scope or reports the rejected command. |
| Runner restarts after accepting a pause during a wave | No new dispatch. Reconcile surviving workers before confirming pause or resuming. |
| Remote runner cannot reach the requested private model | Fail preflight and identify the unavailable backend before executing the task. |

Related user reports include [validation drift](https://github.com/mikeyobrien/ralph-orchestrator/issues/397), [missing configuration](https://github.com/mikeyobrien/ralph-orchestrator/issues/399), [ignored overrides](https://github.com/mikeyobrien/ralph-orchestrator/issues/375) and [empty JSON history](https://github.com/mikeyobrien/ralph-orchestrator/issues/400). These are leads for reproduction. Only the landing case was observed in the live experiment.
