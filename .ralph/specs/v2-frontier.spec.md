# Faster v2 code assistance with frontier models

Approved by user with Neon High for QA. Update the Code Assist Astra preset and its embedded mirror, documentation, metadata and tests. Leave the engine and parked v3 experiments alone.

Use explicit model and effort arguments. GPT-6.3 Astra high owns planning, implementation and repairs in one turn per coherent milestone. Use a fresh AGY Gemini 4 Neon High for independent QA. GPT-6.3 Astra medium finalizes. Remove unnecessary planning and repair handoffs, reuse evidence for unchanged bytes, and keep one full final rendered packet with desktop, mobile, disclosure and print checks. Keep independent behavior checks, scope checks, negative evidence, project gates and mandatory signed review. Require new signoff for changed work.

Verify model access, actual preset routing, early completion rejection, stale evidence rejection, and workspace and replay tests. Compare against the pre-change preset on the same bounded task in disposable workspaces with the same acceptance checks and time limit. Distinguish measured time from dispatch counts. No publication or v3 runs.

## Live pilot results

Each run used its own clone of the same failing usage export at f92051b, 13 iterations and a 900 second limit. Times are from Ralph's loop clock. The original and frontier full runs used identical prompts. The routine prompt replaced the explicit HTML and print request with independent signoff. Model service times varied and the runs overlapped. One sample per configuration cannot establish general model speed.

| Configuration | Plan and build | QA | Finalization | Total | Turns |
|---|---:|---:|---:|---:|---:|
| Previous preset | 98.6s | 143.3s | 450.3s | 692.5s | 4 |
| Frontier full | 62.9s | 253.4s | 61.8s | 378.2s | 3 |
| Frontier routine | 46.6s | 114.4s | Included in QA | 161.2s | 2 |

The old unpinned Astra settings resolved to max for planning and persistent for finalization on this machine. The full time saving came primarily from finalization. Neon took longer than Helium for full QA. Do not attribute the improvement to a single model change.

All three implementations passed the supplied tests and a hidden 1,000-row immutable input test. On isolated copies, an injected numeric-key ordering error passed the supplied tests but failed each run's regression. Both full packets passed hash verification, five widths, disclosure and two print formats. Both rejected changed deliverables. The two-turn runtime integration also rejected unsigned completion.

The no-commit instruction held at review time. The v2 landing handler then created a local commit in each disposable clone despite the test configuration. Those clones had no remote. Only report.mjs changed outside runtime state. No landing behavior was changed.
