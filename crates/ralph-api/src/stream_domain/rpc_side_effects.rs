use serde_json::{Value, json};

use super::StreamDomain;

pub(super) fn publish_rpc_side_effect(
    streams: &StreamDomain,
    method: &str,
    params: &Value,
    result: &Value,
) {
    let merge_progress = |stage: &str| {
        if let Some(id) = params["id"].as_str() {
            streams.publish(
                "loop.merge.progress",
                "loop",
                id,
                json!({ "loopId": id, "stage": stage }),
            );
        }
    };
    let collection_updated = |record: &Value, action: &str| {
        if let Some(id) = record["id"].as_str() {
            streams.publish(
                "collection.updated",
                "collection",
                id,
                json!({ "collectionId": id, "action": action }),
            );
        }
    };

    match method {
        "task.create" | "task.update" | "task.close" | "task.cancel" | "task.retry"
        | "task.run" => {
            let task = &result["task"];
            if let (Some(id), Some(status)) = (task["id"].as_str(), task["status"].as_str()) {
                let from = if method == "task.create" {
                    "none"
                } else {
                    "unknown"
                };
                streams.publish(
                    "task.status.changed",
                    "task",
                    id,
                    json!({ "from": from, "to": status }),
                );
            }
        }
        "loop.merge" => merge_progress("merged"),
        "loop.retry" => merge_progress("queued"),
        "loop.discard" => merge_progress("discarded"),
        "collection.create" => collection_updated(&result["collection"], "created"),
        "collection.update" => collection_updated(&result["collection"], "updated"),
        "collection.import" => collection_updated(&result["collection"], "imported"),
        "collection.delete" => collection_updated(params, "deleted"),
        "planning.start" => {
            let session = &result["session"];
            if let (Some(id), Some(prompt)) = (session["id"].as_str(), session["prompt"].as_str()) {
                streams.publish(
                    "planning.prompt.issued",
                    "planning",
                    id,
                    json!({ "sessionId": id, "promptId": "initial", "prompt": prompt }),
                );
            }
        }
        "planning.respond" => {
            if let (Some(id), Some(prompt_id)) =
                (params["sessionId"].as_str(), params["promptId"].as_str())
            {
                streams.publish(
                    "planning.response.recorded",
                    "planning",
                    id,
                    json!({ "sessionId": id, "promptId": prompt_id }),
                );
            }
        }
        "config.update" => streams.publish(
            "config.updated",
            "config",
            "ralph.yml",
            json!({ "path": "ralph.yml", "updatedBy": "rpc-v1" }),
        ),
        "robot.respond" => {
            if let Some(id) = result["questionId"].as_i64() {
                streams.publish(
                    "robot.response.received",
                    "robot",
                    &id.to_string(),
                    json!({ "question_id": id, "response": result["response"] }),
                );
            }
        }
        "robot.guidance" => {
            if let Some(text) = result["text"].as_str() {
                streams.publish(
                    "robot.guidance.sent",
                    "robot",
                    "guidance",
                    json!({ "text": text }),
                );
            }
        }
        _ => {}
    }
}
