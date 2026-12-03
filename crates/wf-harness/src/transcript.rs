//! Read the host's JSONL transcript in order so that a matching result closes a call.
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Default)]
pub(crate) struct Transcript {
    pub tokens: Option<u64>,
    pub user: String,
    pub assistant: String,
    calls: BTreeSet<String>,
    tasks: BTreeSet<String>,
    plan_pending: bool,
    // A terminal poll for an exec session closes the background task it refers to.
    polls: HashMap<String, String>,
    uncertain: bool,
}

fn text(content: &Value) -> String {
    if let Some(s) = content.as_str() {
        return s.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

impl Transcript {
    pub fn read(path: Option<&Path>) -> Self {
        let mut transcript = Self::default();
        let Some(file) = path.and_then(|p| File::open(p).ok()) else {
            transcript.uncertain = true;
            return transcript;
        };
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else {
                transcript.uncertain = true;
                break;
            };
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str(line.trim_start_matches('\u{feff}')) {
                Ok(v) => transcript.record(&v),
                Err(_) => transcript.uncertain = true,
            }
        }
        transcript
    }

    fn track(&mut self, id: &Value, task: bool, done: bool) {
        let Some(id) = id.as_str().filter(|s| !s.is_empty()) else {
            self.uncertain = true;
            return;
        };
        let set = if task {
            &mut self.tasks
        } else {
            &mut self.calls
        };
        if done {
            set.remove(id);
        } else {
            set.insert(id.to_owned());
        }
    }

    fn message(&mut self, role: &str, content: &Value) {
        let body = text(content);
        if body.trim().is_empty() {
            return;
        }
        match role {
            "assistant" => self.assistant = body,
            "user" => {
                if let Some(id) = body
                    .split_once("<task-id>")
                    .and_then(|(_, s)| s.split_once("</task-id>"))
                    .map(|(id, _)| id)
                {
                    if body.contains("<task-notification>") {
                        if ["completed", "failed", "killed", "cancelled"]
                            .iter()
                            .any(|s| body.contains(&format!("<status>{s}</status>")))
                        {
                            self.tasks.remove(id.trim());
                        }
                        return;
                    }
                }
                self.user = body;
                self.assistant.clear();
            }
            _ => {}
        }
    }

    fn codex_item(&mut self, p: &Value) {
        match p["type"].as_str() {
            Some("message") => self.message(p["role"].as_str().unwrap_or(""), &p["content"]),
            Some("function_call" | "custom_tool_call" | "local_shell_call") => {
                self.track(&p["call_id"], false, false);
                if matches!(
                    p["name"].as_str(),
                    Some("update_plan" | "functions.update_plan")
                ) {
                    if let Some(args) = p["arguments"]
                        .as_str()
                        .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    {
                        self.plan(&args["plan"]);
                    } else {
                        self.plan(&p["arguments"]["plan"]);
                    }
                }
                if p["name"]
                    .as_str()
                    .is_some_and(|s| s.ends_with("write_stdin"))
                {
                    if let (Some(call), Some(session)) = (
                        p["call_id"].as_str(),
                        p["arguments"]
                            .as_str()
                            .and_then(|s| serde_json::from_str::<Value>(s).ok())
                            .and_then(|v| v["session_id"].as_u64()),
                    ) {
                        self.polls.insert(call.into(), session.to_string());
                    }
                }
            }
            Some("function_call_output" | "custom_tool_call_output") => {
                self.track(&p["call_id"], false, true);
                let out = text(&p["output"]);
                if let Some(id) = out
                    .split_once("Process running with session ID ")
                    .and_then(|(_, s)| s.split_whitespace().next())
                {
                    self.tasks.insert(id.into());
                } else if out.contains("Process exited with code") {
                    if let Some(id) = p["call_id"].as_str().and_then(|c| self.polls.get(c)) {
                        self.tasks.remove(id);
                    }
                }
                if let Some(id) = p["call_id"].as_str() {
                    self.polls.remove(id);
                }
            }
            _ => {}
        }
    }

    // Antigravity brain logs: one step per line with step_index, source and type.
    // Tool calls carry no IDs, so they cannot be tracked as pending; thinking and
    // tool arguments are ignored.
    fn antigravity_step(&mut self, v: &Value) {
        if let Some(n) = v["input_tokens"].as_u64() {
            // Same convention as Claude: prompt plus cache reads, output excluded.
            self.tokens = Some(n.saturating_add(v["cache_read_tokens"].as_u64().unwrap_or(0)));
        }
        match (v["source"].as_str(), v["type"].as_str()) {
            (Some("USER_EXPLICIT"), Some("USER_INPUT")) => self.message("user", &v["content"]),
            (Some("MODEL"), _) => self.message("assistant", &v["content"]),
            _ => {}
        }
    }

    fn record(&mut self, v: &Value) {
        if v["isSidechain"] == true {
            return;
        }
        if v.get("step_index").is_some() && v.get("source").is_some() {
            return self.antigravity_step(v);
        }
        let p = &v["payload"];
        match v["type"].as_str() {
            Some(role @ ("assistant" | "user")) => {
                let message = &v["message"];
                self.message(role, &message["content"]);
                if let Some(n) = message["usage"]["input_tokens"].as_u64() {
                    let usage = &message["usage"];
                    self.tokens = Some(
                        n.saturating_add(
                            usage["cache_creation_input_tokens"].as_u64().unwrap_or(0),
                        )
                        .saturating_add(usage["cache_read_input_tokens"].as_u64().unwrap_or(0)),
                    );
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("tool_use" | "server_tool_use") => {
                            if role == "assistant" && block["name"] == "TodoWrite" {
                                self.plan(&block["input"]["todos"]);
                            }
                            self.track(&block["id"], false, false)
                        }
                        Some("tool_result") => self.track(&block["tool_use_id"], false, true),
                        _ => {}
                    }
                }
                let result = &v["toolUseResult"];
                if let Some(id) = result
                    .get("backgroundTaskId")
                    .or(result.get("backgroundBashId"))
                {
                    self.track(id, true, false);
                } else if result["status"] == "async_launched" {
                    self.track(&result["agentId"], true, false);
                }
            }
            Some("response_item") => self.codex_item(p),
            Some("event_msg") => match p["type"].as_str() {
                Some("token_count") => {
                    let usage = &p["info"]["last_token_usage"];
                    if let Some(n) = usage["input_tokens"]
                        .as_u64()
                        .or(usage["total_tokens"].as_u64())
                    {
                        self.tokens = Some(n);
                    }
                }
                Some("agent_message") => self.message("assistant", &p["message"]),
                Some("user_message") => self.message("user", &p["message"]),
                Some("exec_command_begin") => self.track(&p["call_id"], false, false),
                Some("exec_command_end") => self.track(&p["call_id"], false, true),
                _ => self.task_event(p),
            },
            _ => self.task_event(v),
        }
    }

    fn plan(&mut self, items: &Value) {
        if let Some(items) = items.as_array() {
            self.plan_pending = items
                .iter()
                .any(|item| matches!(item["status"].as_str(), Some("in_progress" | "pending")));
        }
    }

    fn task_event(&mut self, event: &Value) {
        match event["type"].as_str() {
            Some("task_started" | "task_completed")
                if event.get("turn_id").is_some() && event.get("task_id").is_none() => {}
            Some("task_started" | "background_task_started") => {
                self.track(&event["task_id"], true, false)
            }
            Some(
                "task_completed" | "background_task_completed" | "task_failed" | "task_cancelled",
            ) => self.track(&event["task_id"], true, true),
            Some("background_task") => {
                let done = matches!(
                    event["status"].as_str(),
                    Some("completed" | "failed" | "cancelled" | "killed")
                );
                self.track(&event["task_id"], true, done);
            }
            _ => {}
        }
    }

    pub fn reason(&self) -> Option<&'static str> {
        if self.plan_pending {
            return Some("The latest plan has unfinished items.");
        }
        if !self.calls.is_empty() || !self.tasks.is_empty() {
            return Some("A tool call or background task is pending.");
        }
        let reply = self
            .assistant
            .trim_end()
            .trim_end_matches(['"', '\'', '”', '’', '*', '_', ')', ']'])
            .trim_end();
        if reply.ends_with(['?', '？', '؟']) {
            return Some("The last assistant message ends with a question.");
        }
        if self.uncertain
            || reply.is_empty()
            || reply.ends_with("...")
            || reply.ends_with(['…', ':'])
        {
            return Some("The transcript does not establish whether the work finished.");
        }
        None
    }

    pub fn handoff(&self, session: &str, reason: &str) -> String {
        let excerpt = |s: &str| {
            s.chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect::<String>()
        };
        let pending = self
            .calls
            .iter()
            .chain(&self.tasks)
            .take(32)
            .map(|id| id.chars().take(64).collect::<String>())
            .collect::<Vec<_>>()
            .join(", ");
        let session: String = session.chars().take(128).collect();
        let reason: String = reason.chars().take(160).collect();
        let pending: String = pending.chars().take(600).collect();
        format!("Idle handoff from session {session}\n{reason}\nPending IDs: {pending}\n\nLast user message:\n{}\n\nLast assistant message:\n{}", excerpt(&self.user), excerpt(&self.assistant))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn long_handoff_keeps_both_message_tails() {
        let t = Transcript {
            user: "例".repeat(5000) + "User ending.",
            assistant: "例".repeat(5000) + "Should we continue?",
            calls: (0..32).map(|i| format!("{i}{}", "a".repeat(200))).collect(),
            ..Transcript::default()
        };
        let note = t.handoff(&"s".repeat(200), &"r".repeat(200));
        assert!(note.chars().count() < 4000);
        let (user, assistant) = note.split_once("\n\nLast assistant message:\n").unwrap();
        let (_, user) = user.split_once("Last user message:\n").unwrap();
        assert_eq!(user.chars().count(), 1500);
        assert!(user.ends_with("User ending."));
        assert_eq!(assistant.chars().count(), 1500);
        assert!(assistant.ends_with("Should we continue?"));
    }

    #[test]
    fn latest_structured_plan_replaces_old_items() {
        for codex in [false, true] {
            let mut t = Transcript {
                assistant: "Work recorded.".into(),
                ..Transcript::default()
            };
            for status in ["pending", "in_progress", "completed"] {
                if codex {
                    t.codex_item(
                        &json!({"type":"function_call","call_id":"c","name":"functions.update_plan",
                        "arguments":json!({"plan":[{"status":status}]}).to_string()}),
                    );
                    t.codex_item(
                        &json!({"type":"function_call_output","call_id":"c","output":"ok"}),
                    );
                } else {
                    t.record(&json!({"type":"assistant","message":{"content":[{"type":"tool_use","id":"c",
                        "name":"TodoWrite","input":{"todos":[{"status":status}]}}]}}));
                    t.record(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c"}]}}));
                }
                assert_eq!(t.reason().is_some(), status != "completed");
            }
        }
    }

    #[test]
    fn question_completed_reply_and_missing_evidence() {
        let mut t = Transcript::default();
        assert!(t.reason().is_some());
        for (reply, unfinished) in [
            ("Ready.", false),
            ("Which one？", true),
            ("**Continue?**", true),
            ("Next…", true),
        ] {
            t.record(&json!({"type":"assistant","message":{"content":reply}}));
            assert_eq!(t.reason().is_some(), unfinished, "{reply}");
        }
        t.record(&json!({"type":"user","message":{"content":"Please continue"}}));
        assert!(t.reason().is_some());
    }

    #[test]
    fn claude_tool_calls_and_background_tasks_close_independently() {
        let mut t = Transcript::default();
        t.record(&json!({"type":"assistant","message":{"content":[{"type":"text","text":"Started."},{"type":"tool_use","id":"call"}]}}));
        assert!(t.reason().is_some());
        t.record(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"call"}]},"toolUseResult":{"backgroundTaskId":"task"}}));
        assert!(t.reason().is_some());
        t.record(&json!({"type":"user","message":{"content":"<task-notification><task-id>task</task-id><status>completed</status></task-notification>"}}));
        assert_eq!(t.reason(), None);
    }

    #[test]
    fn antigravity_steps_give_tokens_and_last_model_text() {
        let step = |i: u64, source: &str, kind: &str, extra: Value| {
            let mut v = json!({"step_index":i,"source":source,"type":kind,"status":"DONE",
                "created_at":"2026-01-01T00:00:00Z","content":"","truncated_fields":[]});
            v.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            v
        };
        let mut t = Transcript::default();
        t.record(&step(
            0,
            "SYSTEM",
            "SYSTEM_MESSAGE",
            json!({"content":"system text?"}),
        ));
        t.record(&step(
            1,
            "USER_EXPLICIT",
            "USER_INPUT",
            json!({"content":"First task"}),
        ));
        assert_eq!(t.tokens, None);
        t.record(&step(
            2,
            "MODEL",
            "PLANNER_RESPONSE",
            json!({
                "content":"Should I continue?","model":"m","input_tokens":100,
                "cache_read_tokens":50,"output_tokens":7,"thinking":"hidden thought.",
                "tool_calls":[{"name":"read_file","args":{"path":"secret.txt"}}]
            }),
        ));
        assert_eq!(t.tokens, Some(150));
        assert_eq!(t.assistant, "Should I continue?");
        // Steps without token fields, empty model content and error steps keep the last values.
        t.record(&step(
            3,
            "MODEL",
            "PLANNER_RESPONSE",
            json!({"content":"","input_tokens":300}),
        ));
        t.record(&step(
            4,
            "MODEL",
            "GENERIC",
            json!({"status":"ERROR","error":"boom"}),
        ));
        t.record(&step(
            5,
            "SYSTEM",
            "GENERIC",
            json!({"content":"tool output."}),
        ));
        assert_eq!(t.tokens, Some(300));
        assert_eq!(t.assistant, "Should I continue?");
        assert!(t.reason().is_some());
        let note = t.handoff("s", "r");
        assert!(note.contains("First task") && note.contains("Should I continue?"));
        assert!(!note.contains("hidden thought") && !note.contains("secret.txt"));
        t.record(&step(
            6,
            "USER_EXPLICIT",
            "USER_INPUT",
            json!({"content":"Next"}),
        ));
        assert!(t.assistant.is_empty() && t.user == "Next");
        t.record(&step(
            7,
            "MODEL",
            "PLANNER_RESPONSE",
            json!({"content":"Done."}),
        ));
        assert_eq!(t.reason(), None);
        assert_eq!(t.tokens, Some(300));
    }

    #[test]
    fn codex_pending_call_and_background_shell_session() {
        let mut t = Transcript::default();
        t.record(&json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"turn"}}));
        t.record(
            &json!({"type":"event_msg","payload":{"type":"agent_message","message":"Started."}}),
        );
        let mut item = |p: Value| {
            t.record(&json!({"type":"response_item","payload":p}));
            t.reason().is_some()
        };
        assert!(item(
            json!({"type":"function_call","call_id":"cmd","name":"exec_command"})
        ));
        assert!(item(
            json!({"type":"function_call_output","call_id":"cmd","output":"Process running with session ID 27\n"})
        ));
        assert!(item(
            json!({"type":"function_call","call_id":"poll","name":"write_stdin","arguments":"{\"session_id\":27}"})
        ));
        assert!(!item(
            json!({"type":"function_call_output","call_id":"poll","output":"Process exited with code 0"})
        ));
        t.record(&json!({"type":"event_msg","payload":{"type":"background_task_started","task_id":"other"}}));
        assert!(t.reason().is_some());
        t.record(&json!({"type":"event_msg","payload":{"type":"background_task_completed","task_id":"other"}}));
        assert_eq!(t.reason(), None);
    }
}
