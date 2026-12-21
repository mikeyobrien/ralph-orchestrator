# Code Assist Astra

Approved built-in preset `code-assist-astra`. Use existing hat backends and event routing.

- Codex `gpt-6.3-astra` plans acceptance criteria and ordered runtime tasks. Dispatch one ready task at a time.
- Pi `reef/qwen4-35b-a3b` builds bounded, low-risk changes. AGY `gemini-helium-high` builds complex, uncertain or cross-cutting changes and handles escalations.
- A fresh AGY `gemini-helium-high` QA session independently verifies each task and the integrated result. Save per-criterion evidence, commands, logs, change identity, remaining risks and an explicit verdict under the request's spec directory. Return failures for repair and repeat QA after changes.
- Only QA publishes signoff after all criteria pass. Codex Astra checks evidence against the current work and original scope, returns gaps for rework or emits LOOP_COMPLETE. Require the signoff event for completion.
- Register and document the preset, keep the embedded copy synchronized and verify routing and model selection with tests. No live model runs required.

## Acceptance criteria

- Given a bounded task, when Astra dispatches it, then Pi runs Qwen4 and can escalate to Helium.
- Given a complex task or a QA rejection, when the builder runs, then AGY runs Helium and returns its work to a fresh QA session.
- Given a project with existing completion requirements, when the built-in loads, then QA signoff is also required.
- Given signed evidence, when Astra finds a change since review, then it returns the gap for rework and fresh QA before completion.
- Given QA evidence, when a reviewer opens `evidence/index.html` offline, then the verdict and scope appear first, followed by expandable criteria and supporting records. QA and Astra check the rendered packet before completion.
- Given a fresh workspace, the built-in preset can render the verified Delivery verifier design from new evidence without the original run files. The print appendix includes each distinct log once. Playwright checks disclosure, keyboard, touch, overflow, print pagination and state restoration before signoff and completion.
