//! Single-owner, end-once per-side JSONL Teacher Log for Laya distillation.
//!
//! Separate from [`crate::duel::DuelRecord`]: the CLI (or batch runner) owns
//! [`TeacherLog<W>`], hands a cloneable `Send + Sync` [`TeacherSink`] to
//! [`super::JevPilot`], and closes the file with a single `{"duel_end": ...}`
//! line via [`TeacherLog::finish`].

use crate::duel::{DuelOutcome, DuelResult};
use crate::engine::decision::DecisionKind;
use crate::jev::questions::{JevCallRecord, Recall};
use crate::jev::wire_body;
use serde_json::{json, Value};
use std::io::{self, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// One completed Jev decision exchange written as a single JSONL line.
pub struct TeacherExchange<'a> {
    pub player: u8,
    pub turn: u32,
    pub phase: &'a str,
    pub kind: DecisionKind,
    pub prompt: Option<&'a str>,
    pub options: &'a [String],
    pub order: &'a [usize],
    pub recall: Recall,
    pub forgot: &'a [&'static str],
    pub plan: &'static str,
    pub calls: &'a [JevCallRecord],
    pub picks: &'a [usize],
    pub effect: Option<&'static str>,
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value).map_err(io::Error::other)?;
    writer.write_all(b"\n")
}

struct TeacherState<W: Write> {
    writer: Option<LineWriter<W>>,
    seed: u64,
    ended: bool,
}

trait ExchangeWriter: Send + Sync {
    fn write_exchange(&self, exchange: &TeacherExchange<'_>) -> io::Result<()>;
}

impl<W: Write + Send + 'static> ExchangeWriter for Mutex<TeacherState<W>> {
    fn write_exchange(&self, exchange: &TeacherExchange<'_>) -> io::Result<()> {
        let mut state = self.lock().unwrap_or_else(|e| e.into_inner());
        if state.ended {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "teacher log already finished",
            ));
        }
        let seed = state.seed;
        let lw = state.writer.as_mut().ok_or_else(|| {
            io::Error::new(io::ErrorKind::BrokenPipe, "teacher log writer closed")
        })?;

        let calls: Vec<Value> = exchange
            .calls
            .iter()
            .map(|c| {
                json!({
                    "request": wire_body(&c.request),
                    "answers": Value::Object(c.response.answers.clone()),
                    "input_tokens": c.response.input_tokens,
                })
            })
            .collect();

        let line = json!({
            "exchange": {
                "seed": seed,
                "player": exchange.player,
                "turn": exchange.turn,
                "phase": exchange.phase,
                "kind": format!("{:?}", exchange.kind),
                "prompt": exchange.prompt,
                "options": exchange.options,
                "order": exchange.order,
                "recall": exchange.recall,
                "forgot": exchange.forgot,
                "plan": exchange.plan,
                "calls": calls,
                "picks": exchange.picks,
                "effect": exchange.effect,
            }
        });
        write_json_line(lw, &line)
    }
}

/// Lightweight, cloneable `Send + Sync` handle that appends exchange lines to its [`TeacherLog`].
#[derive(Clone)]
pub struct TeacherSink {
    writer: Arc<dyn ExchangeWriter>,
}

impl TeacherSink {
    pub fn record(&self, exchange: &TeacherExchange<'_>) -> io::Result<()> {
        self.writer.write_exchange(exchange)
    }
}

/// Single-owner, end-once JSONL chronicle of Jev exchanges for one side of a Duel.
pub struct TeacherLog<W: Write + Send + 'static> {
    shared: Arc<Mutex<TeacherState<W>>>,
}

impl<W: Write + Send + 'static> TeacherLog<W> {
    pub fn start(writer: W, seed: u64) -> Self {
        TeacherLog {
            shared: Arc::new(Mutex::new(TeacherState {
                writer: Some(LineWriter::new(writer)),
                seed,
                ended: false,
            })),
        }
    }

    pub fn sink(&self) -> TeacherSink {
        TeacherSink {
            writer: Arc::clone(&self.shared) as Arc<dyn ExchangeWriter>,
        }
    }

    /// Writes the single `{"duel_end": result}` line, flushes, and returns `W`.
    /// Works even while [`TeacherSink`] clones remain alive; subsequent sink writes fail cleanly.
    pub fn finish(self, result: &DuelResult) -> io::Result<W> {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        state.ended = true;
        let mut lw = state
            .writer
            .take()
            .ok_or_else(|| io::Error::other("teacher log writer already taken"))?;
        write_json_line(&mut lw, &json!({"duel_end": result}))?;
        lw.flush()?;
        lw.into_inner().map_err(|e| e.into_error())
    }
}

impl<W: Write + Send + 'static> Drop for TeacherLog<W> {
    fn drop(&mut self) {
        let mut state = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !state.ended {
            state.ended = true;
            if let Some(mut lw) = state.writer.take() {
                let result = DuelResult {
                    outcome: DuelOutcome::Aborted {
                        reason: "teacher log dropped unfinished".into(),
                    },
                    turns: 0,
                    decisions: 0,
                };
                let _ = write_json_line(&mut lw, &json!({"duel_end": result}));
                let _ = lw.flush();
            }
        }
    }
}

/// Strips a trailing `.jsonl` from `log_path` (if present) and appends `.teacher-p<player>.jsonl`.
pub fn teacher_log_path(log_path: &Path, player: u8) -> PathBuf {
    if let Some(s) = log_path.to_str() {
        let base = s.strip_suffix(".jsonl").unwrap_or(s);
        return PathBuf::from(format!("{base}.teacher-p{player}.jsonl"));
    }
    let mut os = log_path.as_os_str().to_os_string();
    os.push(format!(".teacher-p{player}.jsonl"));
    PathBuf::from(os)
}
