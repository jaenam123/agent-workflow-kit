//! Per-session worker configuration from a prompt suffix such as `C1_GPT2_1`.
//! The bridge reads `<bridge_state_dir>/sessions/<session>.json` to size that
//! session's Codex pools; the Claude-side counts are passed to the model as context.

use crate::{read_default, write_json};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// Codex slots per GPT level: (high, xhigh). Must match the bridge's `pools.levels`.
pub const GPT_LEVELS: [(u32, u32); 4] = [(2, 1), (3, 2), (3, 3), (4, 4)];
pub const MAX_C: u32 = 2;
pub const MAX_GPT: u32 = 3;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct WorkerSet {
    pub c: u32,
    pub gpt: u32,
    /// 1 normal speed, 2 fast, 3 normal speed with half of the XHigh slots on max.
    pub mode: u32,
}

impl Default for WorkerSet {
    fn default() -> Self {
        Self {
            c: 0,
            gpt: 0,
            mode: 1,
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Suffix {
    pub c: Option<u32>,
    pub gpt: Option<u32>,
    pub mode: Option<u32>,
}

/// Parses the last word of a prompt: `C1_GPT2_1`, `GPT2_3`, `C1_GPT0`, `GPT1` or `C2`.
pub fn parse_suffix(prompt: &str) -> Option<Suffix> {
    let last = prompt.split_whitespace().next_back()?;
    let mut s = Suffix::default();
    let mut after_gpt = false;
    for part in last.split('_') {
        let digits = |p: &str| {
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse().ok())
                .flatten()
        };
        if let Some(n) = part.strip_prefix("GPT").and_then(digits) {
            if s.gpt.is_some() {
                return None;
            }
            s.gpt = Some(n);
            after_gpt = true;
        } else if let Some(n) = part.strip_prefix('C').and_then(digits) {
            if s.c.is_some() || s.gpt.is_some() {
                return None;
            }
            s.c = Some(n);
        } else if let (true, None, Some(n)) = (after_gpt, s.mode, digits(part)) {
            s.mode = Some(n);
        } else {
            return None;
        }
    }
    (s.c.is_some() || s.gpt.is_some()).then_some(s)
}

impl WorkerSet {
    pub fn apply(mut self, s: &Suffix) -> Self {
        if let Some(c) = s.c {
            self.c = c.min(MAX_C);
        }
        if let Some(g) = s.gpt {
            self.gpt = g.min(MAX_GPT);
        }
        if let Some(m) = s.mode {
            self.mode = m.clamp(1, 3);
        }
        self
    }

    pub fn label(&self) -> String {
        format!("C{}_GPT{}_{}", self.c, self.gpt, self.mode)
    }

    /// Model-facing description of this session's worker limits.
    pub fn describe(&self, session: &str) -> String {
        let claude = self.c.min(MAX_C) + 1;
        let (high, xhigh) = GPT_LEVELS[self.gpt.min(MAX_GPT) as usize];
        let speed = if self.mode == 2 {
            "fast service tier"
        } else {
            "normal speed"
        };
        let max = if self.mode == 3 {
            format!(
                ", {} of the XHigh slots run at effort max",
                xhigh.div_ceil(2)
            )
        } else {
            String::new()
        };
        format!(
            "Session {session} worker set {label}. Up to {claude} workers per Claude pool, {high} high and {xhigh} xhigh bridge slots, {speed}{max}. Pass session {session} to worker_submit.",
            label = self.label()
        )
    }
}

/// The bridge maps this session to the worker panel's default template
/// (`sessions/default.json`), so the harness never writes a file for it.
pub(crate) const PANEL_DEFAULT: &str = "panel-default";

/// Case-insensitive because Windows file names are.
pub(crate) fn reserved(session: &str) -> bool {
    session.eq_ignore_ascii_case(PANEL_DEFAULT)
}

pub(crate) fn reserved_error() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "session panel-default is reserved for the worker panel default template",
    )
}

pub(crate) fn file(state_dir: &Path, session: &str) -> io::Result<PathBuf> {
    if !(8..=64).contains(&session.len())
        || !session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !crate::valid_component(session)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bad session id",
        ));
    }
    Ok(state_dir.join("sessions").join(format!("{session}.json")))
}

#[cfg(test)]
#[test]
fn t3_thread_vectors_are_valid_session_files() {
    let vectors: Vec<(String, Option<String>)> = serde_json::from_str(include_str!(
        "../../../bridge/tests/fixtures/t3-sessions.json"
    ))
    .unwrap();
    for (raw, expected) in vectors {
        let id = crate::t3_session::from_thread_id(&raw);
        assert_eq!(id, expected, "{raw:?}");
        if let Some(id) = id {
            assert!(file(Path::new("."), &id).is_ok());
        }
    }
}

/// The panel owns additional fields (including gpt_slots). Patch only legacy limits.
pub fn update(state: &Path, session: &str, suffix: &Suffix) -> io::Result<WorkerSet> {
    if reserved(session) {
        return Err(reserved_error());
    }
    let path = file(state, session)?;
    let _guard = crate::lock(&path.with_extension("lock"))?;
    let mut doc: serde_json::Map<String, serde_json::Value> = read_default(&path)?;
    let mut set: WorkerSet = serde_json::from_value(doc.clone().into())?;
    set = set.apply(suffix);
    doc.extend(
        serde_json::json!({"c":set.c,"gpt":set.gpt,"mode":set.mode,"set_at":Utc::now()})
            .as_object()
            .unwrap()
            .clone(),
    );
    write_json(&path, &doc)?;
    Ok(set)
}

pub fn describe(state: &Path, session: &str) -> io::Result<String> {
    let doc: serde_json::Value = read_default(&file(state, session)?)?;
    if let Some(slots) = doc["gpt_slots"].as_array() {
        return Ok(format!("Session {session} has {} configured bridge slots. Pass this session ID to worker_submit.", slots.len()));
    }
    let set: WorkerSet = if doc.is_null() {
        WorkerSet::default()
    } else {
        serde_json::from_value(doc)?
    };
    Ok(set.describe(session))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_panel_default_is_never_written() {
        let temp = tempfile::tempdir().unwrap();
        let suffix = parse_suffix("x C1_GPT2_1").unwrap();
        for id in ["panel-default", "Panel-Default"] {
            let error = update(temp.path(), id, &suffix).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains("reserved"));
        }
        assert!(!temp.path().join("sessions").exists());
        update(temp.path(), "panel-default-2", &suffix).unwrap();
    }

    #[test]
    fn parses_full_and_partial_suffixes() {
        let p = |s: &str| parse_suffix(s);
        assert_eq!(
            p("작업해줘 C1_GPT2_1"),
            Some(Suffix {
                c: Some(1),
                gpt: Some(2),
                mode: Some(1)
            })
        );
        assert_eq!(
            p("x C0_GPT1_2\n"),
            Some(Suffix {
                c: Some(0),
                gpt: Some(1),
                mode: Some(2)
            })
        );
        assert_eq!(
            p("x GPT3_3"),
            Some(Suffix {
                c: None,
                gpt: Some(3),
                mode: Some(3)
            })
        );
        assert_eq!(
            p("x GPT1"),
            Some(Suffix {
                c: None,
                gpt: Some(1),
                mode: None
            })
        );
        assert_eq!(
            p("x C2"),
            Some(Suffix {
                c: Some(2),
                gpt: None,
                mode: None
            })
        );
        assert_eq!(
            p("x C1_GPT0"),
            Some(Suffix {
                c: Some(1),
                gpt: Some(0),
                mode: None
            })
        );
        for bad in [
            "ChatGPT3",
            "x GPT2_1 다음",
            "x gpt2",
            "x C1_2",
            "x GPT_1",
            "x GPT1_2_3",
            "x GPT1_C1",
            "",
            "x C",
        ] {
            assert_eq!(p(bad), None, "{bad}");
        }
    }

    #[test]
    fn apply_merges_and_clamps() {
        let base = WorkerSet::default();
        let s = base.apply(&parse_suffix("C9_GPT7_5").unwrap());
        assert_eq!(
            s,
            WorkerSet {
                c: 2,
                gpt: 3,
                mode: 3
            }
        );
        let kept = s.apply(&parse_suffix("GPT1").unwrap());
        assert_eq!(
            kept,
            WorkerSet {
                c: 2,
                gpt: 1,
                mode: 3
            }
        );
        assert_eq!(base.apply(&parse_suffix("GPT0_0").unwrap()).mode, 1);
    }

    #[test]
    fn describe_reports_slots_speed_and_max() {
        let d = WorkerSet {
            c: 1,
            gpt: 2,
            mode: 3,
        }
        .describe("abcdef12-0000");
        assert!(
            d.contains("C1_GPT2_3")
                && d.contains("2 workers per Claude pool")
                && d.contains("3 high")
        );
        assert!(d.contains("3 xhigh") && d.contains("2 of the XHigh slots run at effort max"));
        assert!(WorkerSet {
            c: 0,
            gpt: 0,
            mode: 2
        }
        .describe("abcdef12")
        .contains("fast service tier"));
    }

    #[test]
    fn save_and_load_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = crate::Layout::new(tmp.path().into()).bridge;
        let session = "abcdef12-3456";
        update(&dir, session, &parse_suffix("C1_GPT3_2").unwrap()).unwrap();
        assert!(describe(&dir, session).unwrap().contains("C1_GPT3_2"));
        assert!(describe(&dir, "missing-session")
            .unwrap()
            .contains("C0_GPT0_1"));
        let path = file(&dir, session).unwrap();
        write_json(&path, &serde_json::json!({"panel":true,"gpt_slots":[]})).unwrap();
        update(&dir, session, &parse_suffix("C2").unwrap()).unwrap();
        let doc: serde_json::Value = read_default(&path).unwrap();
        assert_eq!(doc["gpt_slots"], serde_json::json!([]));
        assert_eq!(doc["panel"], true);
        assert!(describe(&dir, session)
            .unwrap()
            .contains("0 configured bridge slots"));
    }
}
