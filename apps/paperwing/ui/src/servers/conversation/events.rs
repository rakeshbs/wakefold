//! Present the public parts of journal events in the conversation inspector.
use crate::connection::{Event, tool_name};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::io::Cursor;

pub(super) struct Entry<'a> {
    pub title: String,
    pub detail: Option<(&'static str, &'a Value)>,
}

pub(super) fn rows(events: &VecDeque<Event>) -> impl Iterator<Item = (&Event, Entry<'_>)> {
    let calls: HashMap<_, _> = events
        .iter()
        .filter(|e| e.event.kind == "tool_call_started")
        .filter_map(|e| {
            let call = &e.event.data["call"];
            Some(((e.run_id, call["id"].as_str()?), call))
        })
        .collect();
    events.iter().rev().map(move |event| {
        let data = &event.event.data;
        let mut detail = None;
        let title = match event.event.kind.as_str() {
            "tool_call_started" => {
                let call = &data["call"];
                let args = arguments(call);
                detail = args.map(|value| ("Arguments", value));
                let mut title = format!("Called {}", call_label(call));
                if let Some(argv) = args.and_then(|v| v["argv"].as_array()) {
                    let command: String = argv
                        .iter()
                        .filter_map(Value::as_str)
                        .flat_map(|arg| arg.chars().chain(std::iter::once(' ')))
                        .take(101)
                        .collect();
                    append(&mut title, " · ", command.trim_end());
                } else if let Some(hint) = args.and_then(|v| {
                    ["query", "path", "filename"]
                        .iter()
                        .find_map(|key| v.get(key)?.as_str())
                }) {
                    append(&mut title, " · ", hint);
                }
                title
            }
            "tool_call_completed" => {
                let id = data["call_id"].as_str();
                let call = id.and_then(|id| calls.get(&(event.run_id, id)));
                let name =
                    call.map_or_else(|| id.unwrap_or("Tool").to_owned(), |call| call_label(call));
                let result = &data["value"];
                detail = data.get("value").map(|value| ("Result", value));
                if let Some(error) = result.get("error").filter(|e| !e.is_null() && **e != false) {
                    let mut title = format!("{name} returned an error");
                    if let Some(message) = error.as_str().or_else(|| error["message"].as_str()) {
                        append(&mut title, " · ", message);
                    }
                    title
                } else if let Some(code) = result["exit_code"].as_i64() {
                    format!("{name} exited with code {code}")
                } else {
                    format!("{name} returned")
                }
            }
            "tool_call_rejected" => {
                let mut title = with_value("Rejected tool call", data["name"].as_str());
                if let Some(message) = data["message"].as_str() {
                    append(&mut title, " · ", message);
                }
                title
            }
            "skill_loaded" => with_value("Loaded skill", data.as_str()),
            "artifact_published" => {
                let mut title = with_value(
                    "Published",
                    data["filename"].as_str().or(data["title"].as_str()),
                );
                if let Some(revision) = data["revision"].as_u64() {
                    title.push_str(&format!(" · revision {revision}"));
                }
                title
            }
            "model_call_completed" => model_turn(data),
            "wait_started" => {
                let on = &data["on"];
                if let Some(name) = on
                    .pointer("/ToolApproval/tool_name")
                    .and_then(Value::as_str)
                {
                    detail = on
                        .pointer("/ToolApproval/arguments")
                        .map(|value| ("Arguments for approval", value));
                    with_value("Waiting for approval to call", Some(name))
                } else {
                    let reason = on
                        .as_str()
                        .or_else(|| on.as_object()?.keys().next().map(String::as_str));
                    reason.map_or_else(
                        || "Waiting".into(),
                        |reason| with_value("Waiting for", Some(reason)),
                    )
                }
            }
            "woken" => match data["payload"]["approved"].as_bool() {
                Some(true) => "Approval granted".into(),
                Some(false) => "Approval declined".into(),
                None => with_value("Resumed wait", data["wait_id"].as_str()),
            },
            "mailbox_message_sent" => data["to_agent_id"].as_i64().map_or_else(
                || "Message sent".into(),
                |id| format!("Sent message to agent {id}"),
            ),
            "compacted" => {
                detail = data
                    .get("loaded_skills")
                    .map(|skills| ("Retained skills", skills));
                "Compacted conversation history".into()
            }
            "run_started" => format!("Started run {}", event.run_id),
            "run_finished" => format!("Finished run {}", event.run_id),
            "model_call_requested" => "Requested model response".into(),
            "startup_context" => format!("Initialized run {}", event.run_id),
            "run_stopped" => "Stopped by user".into(),
            "run_failed" => with_value("Run failed", data.as_str()),
            kind => kind.replace('_', " "),
        };
        (event, Entry { title, detail })
    })
}

pub(super) fn arguments(call: &Value) -> Option<&Value> {
    if call["name"] == "call_tool"
        && let Some(args) = call.pointer("/arguments/arguments")
    {
        return Some(args);
    }
    call.get("arguments")
}

pub(super) fn call_label(call: &Value) -> String {
    let name = tool_name(call)
        .or_else(|| call["id"].as_str())
        .unwrap_or("tool");
    let mut label = name.to_owned();
    let target = match name {
        "load_skill" => "name",
        "openconnector.execute_action" => "action",
        "openconnector.list_actions" => "service",
        _ => return label,
    };
    if let Some(target) = arguments(call).and_then(|args| args[target].as_str()) {
        append(&mut label, " · ", target);
    }
    label
}

fn model_turn(data: &Value) -> String {
    let response = &data["response"];
    let mut title = "Model responded".to_owned();
    if let Some(calls) = response
        .pointer("/ToolCalls/calls")
        .and_then(Value::as_array)
        .filter(|v| !v.is_empty())
    {
        title = format!(
            "Model requested {}",
            calls
                .iter()
                .take(3)
                .map(call_label)
                .collect::<Vec<_>>()
                .join(", ")
        );
        if calls.len() > 3 {
            title.push_str(&format!(" +{}", calls.len() - 3));
        }
    } else if let Some(call) = response.get("ToolCall") {
        title = format!("Model requested {}", call_label(call));
    } else if let Some(progress) = data["progress"].as_str().or(response["Progress"].as_str()) {
        title = with_value("Progress", Some(progress));
    } else if response.get("Final").is_some() {
        title = "Model produced its final response".into();
    }
    let usage = &data["usage"];
    if let (Some(input), Some(output)) = (
        usage["input_tokens"].as_u64(),
        usage["output_tokens"].as_u64(),
    ) {
        title.push_str(&format!(" · {input} input / {output} output tokens"));
    }
    title
}

fn with_value(label: &str, value: Option<&str>) -> String {
    let mut title = label.to_owned();
    if let Some(value) = value {
        append(&mut title, " ", value);
    }
    title
}

fn append(title: &mut String, separator: &str, value: &str) {
    let mut chars = value.trim_start().chars();
    let excerpt: String = chars
        .by_ref()
        .take(100)
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .collect();
    if !excerpt.is_empty() {
        title.push_str(separator);
        title.push_str(&excerpt);
        if chars.next().is_some() {
            title.push('…');
        }
    }
}

/// A tool can return an entire file. Serialize only the visible preview.
pub(super) fn detail_text(value: &Value) -> String {
    const LIMIT: usize = 8192;
    let (mut text, complete) = if let Some(s) = value.as_str() {
        (
            s[..s.floor_char_boundary(LIMIT)].to_owned(),
            s.len() <= LIMIT,
        )
    } else {
        let mut buffer = [0; LIMIT];
        let mut out = Cursor::new(buffer.as_mut_slice());
        let complete = serde_json::to_writer_pretty(&mut out, value).is_ok();
        let used = out.position() as usize;
        (
            String::from_utf8_lossy(&buffer[..used]).into_owned(),
            complete,
        )
    };
    if !complete {
        text.push_str("\n… (preview truncated)");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn journal(entries: &[(&str, Value)]) -> VecDeque<Event> {
        entries
            .iter()
            .enumerate()
            .map(|(i, (kind, data))| {
                serde_json::from_value(json!({
                    "sequence":i+1, "run_id":42, "event":{"kind":kind,"data":data}
                }))
                .unwrap()
            })
            .collect()
    }

    #[test]
    fn parallel_calls_keep_their_own_names_arguments_and_results() {
        let input = json!({"query":"library hours"});
        let search = json!({"id":"a","name":"call_tool","arguments":{"name":"web.search","arguments":input}});
        let loader = json!({"id":"b","name":"load_skill","arguments":{"name":"mailbox"}});
        let result = json!({"error":{"message":"Search timed out"}});
        let events = journal(&[
            (
                "model_call_completed",
                json!({"response":{"ToolCalls":{"calls":[search,loader]}},"usage":{"input_tokens":20,"output_tokens":8}}),
            ),
            ("tool_call_started", json!({"call":search})),
            ("tool_call_started", json!({"call":loader})),
            ("skill_loaded", json!("mailbox")),
            (
                "tool_call_completed",
                json!({"call_id":"b","value":{"loaded":"mailbox"}}),
            ),
            ("tool_call_completed", json!({"call_id":"a","value":result})),
            (
                "tool_call_completed",
                json!({"call_id":"older-call","value":null}),
            ),
        ]);
        let rows: Vec<_> = rows(&events).map(|(_, entry)| entry).collect();
        assert_eq!(rows[0].title, "older-call returned");
        assert_eq!(
            rows[1].title,
            "web.search returned an error · Search timed out"
        );
        assert_eq!(rows[1].detail, Some(("Result", &result)));
        assert_eq!(rows[2].title, "load_skill · mailbox returned");
        assert_eq!(rows[3].title, "Loaded skill mailbox");
        assert_eq!(rows[4].title, "Called load_skill · mailbox");
        assert_eq!(rows[5].title, "Called web.search · library hours");
        assert_eq!(rows[5].detail, Some(("Arguments", &input)));
        assert_eq!(
            rows[6].title,
            "Model requested web.search, load_skill · mailbox · 20 input / 8 output tokens"
        );
    }

    #[test]
    fn surfaces_connector_action_command_and_published_revision() {
        let call = json!({"id":"c","name":"call_tool","arguments":{
            "tool_name":"openconnector.execute_action","arguments":{"action":"gmail.list_labels","account":"work"}}});
        let events = journal(&[
            (
                "model_call_completed",
                json!({"response":{"ToolCall":call}}),
            ),
            ("tool_call_started", json!({"call":call})),
            (
                "tool_call_started",
                json!({"call":{"name":"call_tool","arguments":{
                "tool_name":"workspace.run_command","arguments":{"argv":["wc","-l","visits.csv"]}}}}),
            ),
            (
                "artifact_published",
                json!({"filename":"visits.csv","revision":3}),
            ),
            ("future_event", json!({"opaque":true})),
        ]);
        let titles: Vec<_> = rows(&events).map(|(_, row)| row.title).collect();
        assert_eq!(
            titles,
            [
                "future event",
                "Published visits.csv · revision 3",
                "Called workspace.run_command · wc -l visits.csv",
                "Called openconnector.execute_action · gmail.list_labels",
                "Model requested openconnector.execute_action · gmail.list_labels"
            ]
        );
        let preview = detail_text(&json!({"stdout":"x".repeat(20000)}));
        assert!(preview.len() < 8300 && preview.ends_with("(preview truncated)"));
        assert_eq!(
            detail_text(&json!("first line\nsecond line")),
            "first line\nsecond line"
        );
    }
}
