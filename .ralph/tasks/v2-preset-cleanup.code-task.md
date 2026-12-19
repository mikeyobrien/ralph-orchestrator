---
status: completed
---
# Simplify Code Assist Astra milestone reviews

Follow the [approved cleanup](../specs/v2-preset-cleanup.spec.md). Exercise routing, milestone repair and integrated signoff through the embedded preset. Check canonical and embedded copies, renderer failure cases, workspace tests and replay smoke. Preserve parked builds and record remaining failures.

## Verification

- The embedded preset loader and registry tests passed. The renderer rejected changed delivery bytes. Embedded asset sync and formatting passed.
- Local CLI doubles exercised both routes, rejection, direct repair, milestone advance, stale signoff review and completion in 11 iterations. A separate early completion without QA was rejected twice and stopped at its limit. These tests exercise routing, not live model compliance.
- A copied signed wave comparison passed the embedded browser checker at five widths and on A4 and Letter. All 60 recording replay tests passed.
- The workspace run passed 3,248 tests, ignored 38 and failed three pre-existing checks. The two collection_domain tests cover cancellation with live pipe writers. The gates test expects Git to reject an oversized reflog selector. Neither affected crate changed in this cleanup.
