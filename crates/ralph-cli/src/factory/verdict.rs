//! Deterministic zero-token aggregator for `ralph factory verdict` and
//! `--fanout-aspects` wave payload construction for `ralph factory verify`.

use super::checks::FactoryReport;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

const MAX_VERDICT_PAYLOAD_BYTES: usize = 16 * 1024;

/// Trigger event read from `RALPH_TRIGGER_EVENTS_FILE` or fallback env vars.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct TriggerEvent {
    pub(crate) topic: String,
    #[serde(default)]
    pub(crate) payload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wave_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wave_index: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) wave_total: Option<u32>,
}

/// Deterministic events emitted by `ralph factory verdict` in exact order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerdictDecision {
    pub(crate) status: &'static str,
    pub(crate) events: Vec<(&'static str, String)>,
}

/// Builds the two specialized verifier wave payloads emitted by
/// `ralph factory verify --fanout-aspects` when checks are green.
pub(crate) fn build_aspect_wave_payloads(
    report: &FactoryReport,
    with_invariants: bool,
) -> Vec<(String, String)> {
    let contract_focus = "Aspect 1/2 (contract-edge): Audit PROMPT.md contracts, git diff and \
untracked files for correctness/edge/persistence bugs, and run 1-2 fast (<30s) live probes \
against real CLI/server/DB behavior; clean up temp files and processes. Do NOT duplicate \
COMPASS.md/LOC/security/invariant SHA-256 audits assigned to sibling aspect security-compass. \
Emit `aspect.rejected` with `<command, file:line, repro>` on reproducible defects, \
`aspect.slice_passed` if milestones remain, else `aspect.passed`.";

    let security_focus = if with_invariants {
        "Aspect 2/2 (security-compass): Audit COMPASS.md (if present) numeric/LOC caps (`wc -l`) \
and forbidden flags/exports/subsystems, security holes (injection/escaping/secrets/traversal), \
and `.ralph/invariant-red-proof.json` (`RED_VERIFIED` or valid post-dispute status), \
`.ralph/invariants.sha256`, and `.ralph/invariant-promotion.json`. Do NOT duplicate general \
contract/edge probes assigned to sibling aspect contract-edge. Include \
`Compass: <pass|reject summary>` (else `Compass: n/a`) and `Invariants: <sha256/red-proof summary>`. \
Emit `aspect.rejected` with `<command, file:line, repro>` on reproducible defects, \
`aspect.slice_passed` if milestones remain, else `aspect.passed`."
    } else {
        "Aspect 2/2 (security-compass): Audit COMPASS.md (if present) numeric/LOC caps (`wc -l`) \
and forbidden flags/exports/subsystems, plus security holes \
(injection/escaping/secrets/traversal). Do NOT duplicate general contract/edge probes assigned \
to sibling aspect contract-edge. Include `Compass: <pass|reject summary>` (else `Compass: n/a`). \
Emit `aspect.rejected` with `<command, file:line, repro>` on reproducible defects, \
`aspect.slice_passed` if milestones remain, else `aspect.passed`."
    };

    let p0 = serde_json::json!({
        "aspect": "contract-edge",
        "focus": contract_focus,
        "verify_report": report,
    });
    let p1 = serde_json::json!({
        "aspect": "security-compass",
        "focus": security_focus,
        "verify_report": report,
    });

    vec![
        ("contract-edge".to_string(), p0.to_string()),
        ("security-compass".to_string(), p1.to_string()),
    ]
}

/// Loads consumed trigger events from `RALPH_TRIGGER_EVENTS_FILE` (untruncated JSONL),
/// falling back to `RALPH_TRIGGER_TOPIC` / `RALPH_TRIGGER_PAYLOAD` for direct invocation.
pub(crate) fn load_triggers_from_env() -> Vec<TriggerEvent> {
    if let Ok(path_str) = std::env::var("RALPH_TRIGGER_EVENTS_FILE")
        && !path_str.trim().is_empty()
        && let Ok(events) = read_triggers_jsonl(Path::new(path_str.trim()))
        && !events.is_empty()
    {
        return events;
    }

    let topic = std::env::var("RALPH_TRIGGER_TOPIC").unwrap_or_default();
    if topic.trim().is_empty() {
        return Vec::new();
    }
    let payload = std::env::var("RALPH_TRIGGER_PAYLOAD").unwrap_or_default();
    let wave_id = std::env::var("RALPH_TRIGGER_WAVE_ID")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let wave_index = std::env::var("RALPH_TRIGGER_WAVE_INDEX")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    let wave_total = std::env::var("RALPH_TRIGGER_WAVE_TOTAL")
        .ok()
        .and_then(|s| s.trim().parse::<u32>().ok());
    vec![TriggerEvent {
        topic: topic.trim().to_string(),
        payload,
        wave_id,
        wave_index,
        wave_total,
    }]
}

fn read_triggers_jsonl(path: &Path) -> std::io::Result<Vec<TriggerEvent>> {
    let text = fs::read_to_string(path)?;
    let mut events = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(topic) = value.get("topic").and_then(|v| v.as_str()) else {
            continue;
        };
        let payload = match value.get("payload") {
            Some(serde_json::Value::String(s)) => s.clone(),
            Some(serde_json::Value::Null) | None => String::new(),
            Some(other) => other.to_string(),
        };
        let wave_id = value
            .get("wave_id")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string);
        let wave_index = value
            .get("wave_index")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok());
        let wave_total = value
            .get("wave_total")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok());
        events.push(TriggerEvent {
            topic: topic.to_string(),
            payload,
            wave_id,
            wave_index,
            wave_total,
        });
    }
    Ok(events)
}

#[allow(clippy::case_sensitive_file_extension_comparisons)]
fn is_rejection_trigger(event: &TriggerEvent) -> bool {
    let topic = event.topic.as_str();
    let payload = event.payload.as_str();
    topic == "aspect.rejected"
        || topic == "wave.worker.failed"
        || topic.ends_with(".rejected")
        || topic.ends_with(".veto")
        || topic.ends_with(".failed")
        || topic.ends_with(".timeout")
        || topic.ends_with(".scope_violation")
        || (payload.starts_with("## Worker ") && payload.contains("(FAILED)"))
        || (payload.contains("read_only wave worker") && payload.contains("mutated files"))
}

fn dedupe_payloads(items: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let key: String = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
        if seen.insert(key) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...(truncated)", &s[..end])
}

/// Evaluates aggregated verifier trigger events into deterministic output event(s).
///
/// Order of precedence (strict fail-closed wave-member join):
/// 1. No trigger events -> `verify.rejected`
/// 2. Any rejection / worker failure / scope violation -> `verify.rejected`
/// 3. Strict wave-member join: every trigger must carry `(wave_id, wave_index, wave_total)`,
///    share the exact same `wave_id` and `wave_total > 0`, contain only valid
///    `aspect.passed` / `aspect.slice_passed` topics, and provide **exactly 1**
///    result per expected `wave_index` in `0..wave_total` (failing closed on
///    missing, duplicate, stale/mixed, out-of-range, or interrupted results).
/// 4. Any `aspect.slice_passed` -> `slice.passed`
/// 5. Otherwise -> `review.passed`, then `LOOP_COMPLETE` in exact order.
pub(crate) fn evaluate_verdict(triggers: &[TriggerEvent]) -> VerdictDecision {
    if triggers.is_empty() {
        return VerdictDecision {
            status: "REJECTED",
            events: vec![(
                "verify.rejected",
                "verdict received no trigger events (fail-closed)".to_string(),
            )],
        };
    }

    let rejections = dedupe_payloads(triggers.iter().filter(|ev| is_rejection_trigger(ev)).map(
        |ev| {
            if ev.payload.trim().is_empty() {
                format!("{} (no payload)", ev.topic)
            } else {
                ev.payload.clone()
            }
        },
    ));

    if !rejections.is_empty() {
        let body = truncate_utf8(&rejections.join(" | "), MAX_VERDICT_PAYLOAD_BYTES);
        return VerdictDecision {
            status: "REJECTED",
            events: vec![("verify.rejected", body)],
        };
    }

    let mut expected_wave_id: Option<&str> = None;
    let mut expected_wave_total: Option<u32> = None;
    let mut seen_indices: HashSet<u32> = HashSet::new();
    let mut unexpected_topics: Vec<&str> = Vec::new();
    let mut duplicate_indices: Vec<u32> = Vec::new();

    for ev in triggers {
        if !matches!(ev.topic.as_str(), "aspect.passed" | "aspect.slice_passed") {
            unexpected_topics.push(ev.topic.as_str());
            continue;
        }
        let (Some(wid), Some(idx), Some(total)) =
            (ev.wave_id.as_deref(), ev.wave_index, ev.wave_total)
        else {
            return VerdictDecision {
                status: "REJECTED",
                events: vec![(
                    "verify.rejected",
                    format!(
                        "verdict received '{}' without complete wave metadata (wave_id/wave_index/wave_total required; fail-closed)",
                        ev.topic
                    ),
                )],
            };
        };
        if total == 0 {
            return VerdictDecision {
                status: "REJECTED",
                events: vec![(
                    "verify.rejected",
                    format!("verdict received invalid wave_total=0 for wave '{wid}' (fail-closed)"),
                )],
            };
        }
        match expected_wave_id {
            None => expected_wave_id = Some(wid),
            Some(prev) if prev != wid => {
                return VerdictDecision {
                    status: "REJECTED",
                    events: vec![(
                        "verify.rejected",
                        format!(
                            "verdict detected stale/mixed wave_id ('{prev}' vs '{wid}'; fail-closed)"
                        ),
                    )],
                };
            }
            Some(_) => {}
        }
        match expected_wave_total {
            None => expected_wave_total = Some(total),
            Some(prev) if prev != total => {
                return VerdictDecision {
                    status: "REJECTED",
                    events: vec![(
                        "verify.rejected",
                        format!(
                            "verdict detected inconsistent wave_total ({prev} vs {total}) for wave '{wid}' (fail-closed)"
                        ),
                    )],
                };
            }
            Some(_) => {}
        }
        if idx >= total {
            return VerdictDecision {
                status: "REJECTED",
                events: vec![(
                    "verify.rejected",
                    format!(
                        "verdict received out-of-range wave_index={idx} for wave '{wid}' (wave_total={total}; fail-closed)"
                    ),
                )],
            };
        }
        if !seen_indices.insert(idx) {
            duplicate_indices.push(idx);
        }
    }

    if !unexpected_topics.is_empty() {
        return VerdictDecision {
            status: "REJECTED",
            events: vec![(
                "verify.rejected",
                format!(
                    "verdict received unexpected trigger topics without aspect.passed: {}",
                    unexpected_topics.join(", ")
                ),
            )],
        };
    }

    if !duplicate_indices.is_empty() {
        duplicate_indices.sort_unstable();
        let wid = expected_wave_id.unwrap_or("unknown");
        return VerdictDecision {
            status: "REJECTED",
            events: vec![(
                "verify.rejected",
                format!(
                    "verdict detected duplicate worker result(s) for wave '{wid}': indices {duplicate_indices:?} (fail-closed)"
                ),
            )],
        };
    }

    let Some(wave_total) = expected_wave_total else {
        return VerdictDecision {
            status: "REJECTED",
            events: vec![(
                "verify.rejected",
                "verdict could not determine expected wave_total (fail-closed)".to_string(),
            )],
        };
    };

    let missing_indices: Vec<u32> = (0..wave_total)
        .filter(|idx| !seen_indices.contains(idx))
        .collect();
    if !missing_indices.is_empty() {
        let wid = expected_wave_id.unwrap_or("unknown");
        return VerdictDecision {
            status: "REJECTED",
            events: vec![(
                "verify.rejected",
                format!(
                    "verdict missing worker result(s) for wave '{wid}': indices {missing_indices:?} of 0..{wave_total} (fail-closed)"
                ),
            )],
        };
    }

    let slices = dedupe_payloads(
        triggers
            .iter()
            .filter(|ev| ev.topic == "aspect.slice_passed")
            .map(|ev| ev.payload.clone()),
    );
    if !slices.is_empty() {
        let body = truncate_utf8(&slices.join(" | "), MAX_VERDICT_PAYLOAD_BYTES);
        return VerdictDecision {
            status: "SLICE_PASSED",
            events: vec![("slice.passed", body)],
        };
    }

    let passed = dedupe_payloads(
        triggers
            .iter()
            .filter(|ev| ev.topic == "aspect.passed")
            .map(|ev| ev.payload.clone()),
    );
    let summary = truncate_utf8(
        &format!("Verified ({wave_total} aspect(s)): {}", passed.join(" | ")),
        MAX_VERDICT_PAYLOAD_BYTES,
    );
    VerdictDecision {
        status: "PASSED",
        events: vec![
            ("review.passed", summary.clone()),
            ("LOOP_COMPLETE", summary),
        ],
    }
}
