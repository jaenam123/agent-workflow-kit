use crate::process::Sample;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

pub(super) const INTERVAL: i64 = 600;
const QUIET: i64 = 1200;
const COMMAND_WINDOW: i64 = 1800;
const VOLUME_AGE: i64 = 3600;
const COMMAND_VOLUME: u64 = 100;
const MESSAGE_VOLUME: u64 = 60;
const REPETITIONS: usize = 3;
const REQUIRED_CHECKS: u8 = 2;
const ACTIVE_TICKS: u64 = 5 * 10_000_000;
const ACTIVE_BYTES: u64 = 5_000_000;

pub(super) fn reset_gap(gap: i64) -> bool {
    !(0..=INTERVAL * 5 / 2).contains(&gap)
}

pub(super) fn delta(previous: &Sample, current: &Sample) -> (u64, u64) {
    let mut cpu = 0u64;
    let mut io = 0u64;
    for (pid, c) in current {
        let old = previous
            .get(pid)
            .filter(|p| p.start == c.start)
            .copied()
            .unwrap_or_default();
        cpu = cpu.saturating_add(c.cpu.saturating_sub(old.cpu));
        io = io.saturating_add(c.io.saturating_sub(old.io));
    }
    (cpu, io)
}

#[derive(Serialize, Deserialize)]
struct Completed {
    at: i64,
    command: String,
    code: Option<i64>,
    first: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct History {
    commands: VecDeque<Completed>,
    pub(super) command_count: u64,
    pub(super) messages: u64,
    pub(super) since: i64,
    pub(super) progress: u64,
    pub(super) error: Option<String>,
    reconnect: bool,
    stall_checks: u8,
    loop_checks: u8,
    loop_reason: Option<Value>,
}

// Strip only a leading shell invocation. Preserve argument case and quoted whitespace.
fn normalize(input: &str) -> String {
    let mut text = input.trim();
    let lower = text.to_ascii_lowercase();
    for (shells, flag) in [
        (&["powershell", "pwsh"][..], " -command "),
        (&["bash", "sh"][..], " -lc "),
        (&["cmd"][..], " /c "),
    ] {
        if let Some((prefix, _)) = lower.split_once(flag) {
            let exe = prefix.trim_start_matches('&').trim_start();
            let exe = if let Some(quoted) = exe.strip_prefix('"') {
                quoted.split('"').next().unwrap_or("")
            } else {
                exe.split_whitespace().next().unwrap_or("")
            };
            if shells.contains(
                &exe.rsplit(['/', '\\'])
                    .next()
                    .unwrap_or("")
                    .trim_end_matches(".exe"),
            ) {
                let arg = text[prefix.len() + flag.len()..].trim();
                if let Some(inner) = ['"', '\''].into_iter().find_map(|quote| {
                    arg.strip_prefix(quote)
                        .and_then(|s| s.strip_suffix(quote))
                        .filter(|s| !s.contains(quote))
                }) {
                    text = inner;
                } else if !arg.starts_with(['"', '\'']) {
                    text = arg;
                }
                break;
            }
        }
    }
    let mut out = String::new();
    let mut quote = None;
    let mut space = false;
    for ch in text.chars() {
        if quote.is_none() && ch.is_whitespace() {
            space = true;
            continue;
        }
        if space && !out.is_empty() {
            out.push(' ');
        }
        space = false;
        if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        }
        out.push(ch);
    }
    out
}

fn probe(command: &str) -> bool {
    let mut quote = None;
    let bytes = command.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if Some(ch) == quote {
            quote = None;
        } else if quote.is_none() {
            match ch {
                b'\'' | b'"' => quote = Some(ch),
                b';' | b'|' | b'&' => {
                    let paired = matches!(ch, b'|' | b'&') && bytes.get(i + 1) == Some(&ch);
                    if (ch == b'&' && !paired) || !probe_segment(&command[start..i]) {
                        return false;
                    }
                    i += usize::from(paired);
                    start = i + 1;
                }
                b'>' | b'<' | b'\n' => return false,
                _ => {}
            }
        }
        i += 1;
    }
    quote.is_none() && probe_segment(&command[start..])
}

fn probe_segment(command: &str) -> bool {
    let command = command.trim();
    let inner = normalize(command);
    if inner != command {
        return probe(&inner);
    }
    let lower = command.to_ascii_lowercase();
    let mut words = lower.split_whitespace();
    match words
        .next()
        .unwrap_or("")
        .trim_matches('"')
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .trim_end_matches(".exe")
    {
        "rg" | "grep" | "findstr" | "get-content" | "cat" | "type" | "ls" | "dir"
        | "get-childitem" | "get-item" | "test-path" | "select-object" | "select-string"
        | "measure-object" | "sort-object" | "out-string" | "head" | "tail" | "wc" => true,
        name if name.starts_with("format-") => true,
        "git" => matches!(words.next(), Some("status" | "diff" | "log" | "show")),
        _ => false,
    }
}

impl History {
    pub(super) fn reset_checks(&mut self) {
        self.stall_checks = 0;
        self.loop_checks = 0;
    }
    pub(super) fn evidence(&self, now: i64) -> Value {
        let recent: Vec<_> = self
            .commands
            .iter()
            .rev()
            .take(4)
            .map(|c| {
                serde_json::json!({"command":c.command.chars().take(160).collect::<String>(),
                "exit_code":c.code,"first_line":c.first.chars().take(120).collect::<String>()})
            })
            .collect();
        serde_json::json!({"stalled_checks":self.stall_checks,"looping_checks":self.loop_checks,
            "volume_seconds":now-self.since,"recent_commands":recent,"loop_reason":self.loop_reason})
    }
    pub(super) fn changed(&mut self, at: i64) {
        self.commands.clear();
        self.reset_volume(at);
        self.loop_checks = 0;
        self.loop_reason = None;
    }
    fn reset_volume(&mut self, at: i64) {
        self.command_count = 0;
        self.messages = 0;
        self.since = at;
    }
    pub(super) fn event(&mut self, event: &Value, at: i64) -> bool {
        self.reconnect = false;
        if event["type"] == "file_change"
            || (event["item"]["type"] == "file_change"
                && matches!(
                    event["type"].as_str(),
                    Some("item.started" | "item.updated" | "item.completed")
                ))
        {
            self.changed(at);
            return true;
        }
        match event["type"].as_str() {
            Some("error" | "turn.failed") => {
                let msg = event["error"]["message"]
                    .as_str()
                    .or(event["message"].as_str())
                    .unwrap_or("");
                self.reconnect = msg
                    .trim_start()
                    .to_ascii_lowercase()
                    .starts_with("reconnecting");
                self.error = Some(msg.chars().take(1000).collect());
            }
            Some("turn.completed") => self.error = None,
            Some("item.completed") => {
                let item = &event["item"];
                match item["type"].as_str() {
                    Some("command_execution") => {
                        self.command_count = self.command_count.saturating_add(1);
                        let cmd = normalize(item["command"].as_str().unwrap_or(""));
                        if !cmd.is_empty() {
                            self.commands.push_back(Completed {
                                at,
                                command: cmd,
                                code: item["exit_code"].as_i64(),
                                first: item["aggregated_output"]
                                    .as_str()
                                    .unwrap_or("")
                                    .lines()
                                    .next()
                                    .unwrap_or("")
                                    .to_string(),
                            });
                        }
                    }
                    Some("reasoning" | "agent_message") => {
                        self.messages = self.messages.saturating_add(1);
                        if item["type"] == "agent_message" {
                            for rest in item["text"]
                                .as_str()
                                .unwrap_or("")
                                .split("PROGRESS")
                                .skip(1)
                            {
                                if let Some((n, total)) = rest.trim_start().split_once('/') {
                                    let total = total
                                        .trim_start()
                                        .chars()
                                        .take_while(char::is_ascii_digit)
                                        .collect::<String>();
                                    if let (Ok(n), Ok(total)) =
                                        (n.trim().parse::<u64>(), total.parse::<u64>())
                                    {
                                        if n > self.progress && n <= total {
                                            self.progress = n;
                                            self.reset_volume(at);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        false
    }

    fn repeated(&self, write: bool) -> Option<Value> {
        let mut counts = HashMap::new();
        let mut previous = None;
        let mut run = 0;
        for cmd in &self.commands {
            let exempt = probe(&cmd.command);
            if !exempt {
                let count = counts.entry(&cmd.command).or_insert(0);
                *count += 1;
                if *count >= if write { REPETITIONS } else { 5 } {
                    return Some(
                        serde_json::json!({"rule":"repeated-command","count":count,"command":cmd.command.chars().take(200).collect::<String>()}),
                    );
                }
            }
            if let Some(code) = cmd.code {
                if code != 0 && !(exempt && code == 1) {
                    let key = (&cmd.command, code, &cmd.first);
                    run = if previous == Some(key) { run + 1 } else { 1 };
                    previous = Some(key);
                    if run >= REPETITIONS {
                        return Some(
                            serde_json::json!({"rule":"consecutive-failures","count":run,
                            "command":cmd.command.chars().take(200).collect::<String>(),"exit_code":code,
                            "first_line":cmd.first.chars().take(200).collect::<String>()}),
                        );
                    }
                }
            }
        }
        None
    }

    pub(super) fn judge(
        &mut self,
        now: i64,
        quiet: i64,
        cpu: u64,
        io: u64,
        tcp: bool,
        write: bool,
    ) -> &'static str {
        self.commands.retain(|c| now - c.at <= COMMAND_WINDOW);
        let volume = write
            && now - self.since >= VOLUME_AGE
            && (self.command_count >= COMMAND_VOLUME || self.messages >= MESSAGE_VOLUME);
        self.loop_reason = self
            .repeated(write)
            .or_else(|| volume.then(|| serde_json::json!({"rule":"write-job-volume"})));
        let looping = self.loop_reason.is_some();
        let stalled =
            quiet >= QUIET && cpu < ACTIVE_TICKS && io < ACTIVE_BYTES && !tcp && !self.reconnect;
        self.loop_checks = if looping {
            self.loop_checks.saturating_add(1)
        } else {
            0
        };
        self.stall_checks = if stalled {
            self.stall_checks.saturating_add(1)
        } else {
            0
        };
        if self.loop_checks >= REQUIRED_CHECKS {
            "looping"
        } else if self.stall_checks >= REQUIRED_CHECKS {
            "stalled"
        } else {
            "ok"
        }
    }
}
