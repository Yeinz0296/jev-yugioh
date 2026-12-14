//! Single-owner, end-once JSONL chronicle of one Duel.

use super::{DuelOutcome, DuelResult};
use crate::engine::decision::Decision;
use serde_json::{json, Value};
use std::io::{self, LineWriter, Write};
use std::path::PathBuf;

/// CLI metadata written as the optional first `"run"` line.
#[derive(Debug, Clone)]
pub struct RunMeta {
    pub first: PathBuf,
    pub second: PathBuf,
    pub seed: u64,
    pub pilots: [String; 2],
    pub profile: Option<String>,
    pub model: Option<String>,
    pub cap_usd: Option<f64>,
}

/// Header written as the `"duel_start"` line.
#[derive(Debug, Clone)]
pub struct DuelStart {
    pub seed: u64,
    pub deck_sizes: [(usize, usize); 2],
    pub pilots: [String; 2],
}

/// One logged decision entry.
pub struct DecisionLog<'a> {
    pub turn: u32,
    pub player: u8,
    pub pilot: &'a str,
    pub decision: &'a Decision,
    pub picks: &'a [usize],
    pub confidence: Option<f32>,
    pub forced: bool,
    pub prompt: Option<&'a str>,
    pub note: Option<&'a Value>,
}

fn write_json_line<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value).map_err(io::Error::other)?;
    writer.write_all(b"\n")
}

/// Owns the JSONL log writer for one Duel and guarantees a single `"duel_end"`
/// line via [`DuelRecord::finish`] (or a best-effort fallback on drop).
pub struct DuelRecord<W: Write> {
    writer: Option<LineWriter<W>>,
    turns: u32,
    decisions: u32,
    ended: bool,
}

impl<W: Write> DuelRecord<W> {
    /// Writes the optional `"run"` line and required `"duel_start"` line.
    pub fn start(writer: W, run: Option<&RunMeta>, start: &DuelStart) -> io::Result<Self> {
        let mut lw = LineWriter::new(writer);
        if let Some(meta) = run {
            let mut run_obj = json!({
                "first": meta.first,
                "second": meta.second,
                "seed": meta.seed,
                "pilots": &meta.pilots,
            });
            if let Some(profile) = &meta.profile {
                run_obj["profile"] = json!(profile);
            }
            if let Some(model) = &meta.model {
                run_obj["model"] = json!(model);
            }
            if let Some(cap_usd) = meta.cap_usd {
                run_obj["cap_usd"] = json!(cap_usd);
            }
            write_json_line(&mut lw, &json!({"run": run_obj}))?;
        }
        write_json_line(
            &mut lw,
            &json!({"duel_start": {
                "seed": start.seed,
                "decks": start.deck_sizes.map(|(main, extra)| json!({"main": main, "extra": extra})),
                "pilots": &start.pilots,
            }}),
        )?;
        Ok(DuelRecord {
            writer: Some(lw),
            turns: 0,
            decisions: 0,
            ended: false,
        })
    }

    pub fn note_turn(&mut self, turn: u32) {
        self.turns = self.turns.max(turn);
    }

    pub fn decisions(&self) -> u32 {
        self.decisions
    }

    /// Writes one decision line, increments the decision count, and updates turns.
    pub fn log_decision(&mut self, entry: &DecisionLog<'_>) -> io::Result<()> {
        let lw = self.writer.as_mut().expect("active writer");
        let mut line = json!({
            "turn": entry.turn,
            "player": entry.player,
            "pilot": entry.pilot,
            "kind": format!("{:?}", entry.decision.kind),
            "prompt": entry.prompt,
            "options": entry.decision.options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
            "picks": entry.picks,
            "confidence": entry.confidence,
        });
        if entry.forced {
            line["forced"] = json!(true);
        }
        if let Some(note) = entry.note {
            line["note"] = note.clone();
        }
        write_json_line(lw, &line)?;
        self.decisions += 1;
        self.turns = self.turns.max(entry.turn);
        Ok(())
    }

    /// Writes the single `"duel_end"` line, flushes, and returns `(DuelResult, W)`.
    pub fn finish(mut self, outcome: DuelOutcome, turns: u32) -> io::Result<(DuelResult, W)> {
        self.turns = self.turns.max(turns);
        let result = DuelResult {
            outcome,
            turns: self.turns,
            decisions: self.decisions,
        };
        self.ended = true;
        let mut lw = self.writer.take().expect("active writer");
        write_json_line(&mut lw, &json!({"duel_end": result}))?;
        lw.flush()?;
        let inner = lw.into_inner().map_err(|e| e.into_error())?;
        Ok((result, inner))
    }
}

impl<W: Write> Drop for DuelRecord<W> {
    fn drop(&mut self) {
        if !self.ended {
            self.ended = true;
            if let Some(mut lw) = self.writer.take() {
                let result = DuelResult {
                    outcome: DuelOutcome::Aborted {
                        reason: "record dropped unfinished".into(),
                    },
                    turns: self.turns,
                    decisions: self.decisions,
                };
                let _ = write_json_line(&mut lw, &json!({"duel_end": result}));
                let _ = lw.flush();
            }
        }
    }
}
