# M3: Matchups and Gauntlet Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Localize all multi-call Jev query execution behind `jev::questions::query_decision`, replace large (>20 option) multi-select Noul fans with a two-call shortlist-then-score plan, and add an opt-in, end-once per-side Teacher Log for Laya distillation.

**Architecture:** Move multi-call planning, chunking, shortlist-then-score, size-guard enforcement, and probability parsing into `src/jev/questions.rs` behind `query_decision(...) -> Result<QueryResult>`, reducing `JevPilot` to Recall/order RNG + Pilot Profile (`temperature`, `error_rate`, fallback) + optional `TeacherSink`. Own per-side Teacher Log files in the CLI via an end-once `TeacherLog<W>` typestate writer (mirroring `DuelRecord`) while passing a cloneable `Send + Sync` `TeacherSink` into `JevPilot`.

**Tech Stack:** Rust (`serde_json`, `anyhow`, `clap`, `rand_chacha`), offline tests via `FakeJev` and `ScriptedEngine`.

**References:**
- Architecture review (Candidate 2 and §2.3): `docs/reviews/2026-12-17-m3-architecture-review.md`
- Token investigation (§5): `docs/reviews/2026-12-17-jev-token-investigation.md`

**Progress:**
- M2 merged into `main`.
- Step 1 done (`dc4dc3a`): calibrated worst case, 64-question cap, options once in state.
- Step 2 done (2026-12-17, merged to `main`): Task 1 `96fa60b` (`query_decision` refactor), Task 2 `dbfbd63` (shortlist-then-score for >20-option multi-selects), Task 3 `b201197` (Teacher Log).
- Next: Step 3 = architecture-review Candidates 1 and 3 (see "Notes for later M3 tasks"), then the Matchup and Gauntlet features.
- Known Teacher Log gaps (small, for later): the exchange's `recall` is the rolled Recall, not the one left after the size guard (the exact `state` sent is in each call's `request`); a Chunked or shortlist decision whose second call is skipped after the first call ran writes no exchange line, so that paid call is not recorded.

**Why distillation / Teacher Log comes early in M3:** the user decided (2026-12-15) to fine-tune Laya, an open Jev-compatible model, by **distillation from Jev**, then play Jev vs Laya with the same deck. Every Jev Duel played from M3 on must therefore be able to produce training data holding exact wire requests and full answers (not just the Duel Record's top 5 probabilities). Laya docs: ai-lab brain `central/reference/laya/laya-docs.md`.

## Global Constraints

- `JevApi` keeps `fn ask(&mut self, req: &JevRequest) -> Result<JevResponse>` in Step 2 (making it `&self` + `Send + Sync` is Candidate 1 later).
- `JevPilot` stays `Send` (whenever `A: Send`).
- The Duel log (`DuelRecord`) schema and bytes must not change, except where Task 2's 2-call shortlist plan changes `note.calls` (from `1` to `2`) for >20-option multi-selects.
- Never write API keys or HTTP headers into any log.
- All automated tests run offline with `FakeJev` and `ScriptedEngine` (no live Jev API calls).
- Every task ends clean on:
  `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --release --workspace -- --ignored --skip live_`

## Review Focus

- **Chunked Choice index alignment & `note.probs` parity:** `ScoredOptions::Choice` must carry the scored `indices` alongside `probs`; expanding `Chunked` winners back to all `N` options with zeros would alter `note.probs` and break byte-for-byte Duel log preservation (pinned in Task 1).
- **Shortlist cannot reach `min`:** both `min > 20` (must skip cleanly with 0 calls rather than guessing unscored `0.0` options) and `min <= 20` with a short tail chunk (e.g. 41 options in chunks 20/20/1 with `min = 18` gives 7+7+1=15 before round-robin top-up to 18) must be handled deterministically (pinned in Task 2).
- **Per-request 64-question cap and size guard on multi-call plans:** >1,280 multi-select options (>64 chunks) must skip with 0 calls, and an oversized Call 2 must retry with `EMPTY_RECALL` or skip without sending an over-limit request (pinned in Task 2).
- **Lingering `TeacherSink` & unfinished `TeacherLog` drop:** `TeacherLog::finish` must succeed and return `W` even while a `TeacherSink` clone still lives inside a boxed `Pilot`, write exactly one `{"duel_end": ...}` line, and `Drop` without `finish` must write an aborted `duel_end` fallback (pinned in Task 3).
- **CLI `--teacher-log` error gating & path derivation:** `--teacher-log` with no Jev side must exit 1 before starting the Duel or creating any log files, and `<log>.jsonl` vs non-`.jsonl` paths must map cleanly to `<base>.teacher-p<player>.jsonl` for Jev sides only (pinned in Task 3).

---

### Task 1: `query_decision` refactor (localize multi-call Jev execution)

Move all multi-call planning, execution, effective-recall tracking, size-guard enforcement, and probability parsing out of `src/pilot/jev.rs` into `src/jev/questions.rs` behind `query_decision`. `JevPilot` becomes purely: roll `Recall` & `order` -> `query_decision` -> apply `PilotProfile` (`temperature`, `error_rate`, fallback) -> build `Choice`. Strictly behaviour-preserving for all existing plans (`One`, `Chunked`, `Many`, `Skip`).

**Files:**
- Modify: `src/jev/questions.rs` (add `JevCallRecord`, `ScoredOptions`, `QueryResult`, `query_decision`, `pub fn phase_name`, `#[derive(Serialize)]` on `Recall`; make `Plan`, `plan`, `final_request` private)
- Modify: `src/pilot/jev.rs` (replace `Plan` matching, `Chunked` driver, recall sniffing, and direct `choice_probs`/`noul_probs` calls with `questions::query_decision`)
- Modify: `tests/jev_questions.rs` (migrate `plan`/`final_request` tests to `query_decision` using `FakeJev`, keeping hidden-info `state()` and `choice_probs`/`noul_probs` tests)
- Modify: `tests/jev_pilot.rs` (add behaviour-preservation test proving identical picks and Duel log bytes for the same seed with `FakeJev`)

**Interfaces:**
- Consumes: `crate::jev::{JevApi, JevRequest, JevResponse, worst_case_tokens}`, `crate::pilot::DecisionView`
- Produces (in `src/jev/questions.rs`):
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
  pub struct Recall {
      pub graves: bool,
      pub banished: bool,
      pub my_deck: bool,
  }

  #[derive(Debug, Clone, PartialEq)]
  pub struct JevCallRecord {
      pub request: JevRequest,
      pub response: JevResponse,
  }

  #[derive(Debug, Clone, PartialEq)]
  pub enum ScoredOptions {
      /// Probabilities aligned to `indices`, plus an optional trailing `DO_NOTHING_KEY`
      /// entry when `optional` is true.
      Choice {
          indices: Vec<usize>,
          probs: Vec<f64>,
          optional: bool,
      },
      /// Independent selection probabilities aligned to engine option indices `0..n`.
      Multi { probs: Vec<f64> },
      Skipped,
  }

  #[derive(Debug, Clone, PartialEq)]
  pub struct QueryResult {
      pub scored: ScoredOptions,
      /// `"one" | "chunked" | "many" | "skip"` (extended with `"many_shortlist"` in Task 2).
      pub plan: &'static str,
      pub calls: Vec<JevCallRecord>,
      pub total_tokens: u64,
  }

  /// Plans, enforces the 64-question cap and token size guard per request,
  /// executes 0..N calls via `api`, parses probabilities, and records every exchange.
  pub fn query_decision<A: JevApi + ?Sized>(
      api: &mut A,
      view: &DecisionView<'_>,
      db: &CardDb,
      recall: Recall,
      order: &[usize],
  ) -> Result<QueryResult>;

  pub fn phase_name(phase: u32) -> &'static str;
  ```

- [x] **Step 1: Pin current Duel log bytes with a characterization test in `tests/jev_pilot.rs`**
  Add `refactor_preserves_picks_and_duel_log_bytes` in `tests/jev_pilot.rs` driving `play_duel_with_engine` over `ScriptedEngine` + `FakeJev` + `DuelRecord<Vec<u8>>` with `PilotProfile::casual()` and fixed seed across all four current decision paths (`One`, optional `One`, `Chunked` >255 options, `Many` <=20 options, and `Skip` via `RockPaperScissors`). Run it on the unmodified code once to confirm the exact golden picks and Duel log bytes match pre-refactor output verbatim.

- [x] **Step 2: Write the failing `query_decision` tests in `tests/jev_questions.rs`**
  Replace the `Plan`/`plan`/`final_request` assertions in `tests/jev_questions.rs` with `query_decision(&mut fake, ...)` tests:
  - `one_plan_uses_labels_in_given_order`: asserts `res.plan == "one"`, `res.calls.len() == 1`, criteria key order equals `order`, `ScoredOptions::Choice { indices, probs, optional: false }`.
  - `optional_pick_adds_do_nothing`: asserts `DO_NOTHING_KEY` is the trailing criteria key and `ScoredOptions::Choice { optional: true, probs.len() == 3, .. }`.
  - `three_hundred_options_are_chunked`: runs 2-call `FakeJev` through `query_decision`, asserts `res.plan == "chunked"`, `res.calls.len() == 2`, `res.total_tokens == t1 + t2`, Call 1 has `pick0` (255) and `pick1` (45), Call 2 has `pick` (2 winners), and `ScoredOptions::Choice { indices, probs, optional: false }` matches the 2 winners.
  - `multi_pick_is_one_noul_per_option`: asserts `res.plan == "many"`, `res.calls.len() == 1`, `selection_options` once in `state`, no `"options"` in Noul instructions, `ScoredOptions::Multi { probs }` aligned to engine indices `0..3`.
  - `size_guard_drops_memory_then_skips_when_oversized`: asserts memory sections are omitted on the sent `calls[0].request.state` when graveyard is huge (and propagated to Call 2 on `Chunked`), and oversized hand returns `ScoredOptions::Skipped`, `plan == "skip"`, `calls.is_empty()`, `total_tokens == 0`.
  - `sort_is_skipped`: asserts `SortCard`, `SortChain`, and `RockPaperScissors` return `ScoredOptions::Skipped` with 0 `calls`.
  - `every_request_fits_limits`: uses an offline `EchoJev` double returning uniform Choice/Noul answers so `query_decision` runs every call on every fixture in `tests/fixtures/decisions/*.bin` and asserts limits on every `call.request`.

- [x] **Step 3: Run `cargo test --test jev_questions` to verify it fails**
  Run: `cargo test --test jev_questions`
  Expected: FAIL to compile (`query_decision`, `QueryResult`, `ScoredOptions`, `JevCallRecord` not found).

- [x] **Step 4: Implement `query_decision` in `src/jev/questions.rs` and refactor `src/pilot/jev.rs`**
  - In `src/jev/questions.rs`:
    - Add `#[derive(Serialize)]` to `Recall`, make `phase_name` `pub`, define `JevCallRecord`, `ScoredOptions`, `QueryResult`, and `query_decision`.
    - Track `effective_recall` directly when `fits_limits` drops `Recall` to `EMPTY_RECALL` (no state-key sniffing).
    - Enforce `fits_limits` on Call 2 of `Chunked` as well (retry with `EMPTY_RECALL` if needed; return `Skipped` with the already-executed Call 1 recorded if Call 2 still cannot fit).
    - Make `Plan`, `plan`, `final_request` private (internal helpers).
  - In `src/pilot/jev.rs`:
    - `JevPilot::decide` rolls `(recall, forgot)` and `order`, calls `questions::query_decision(&mut self.api, view, self.db, recall, &order)?`, then dispatches on `query.scored`:
      - `ScoredOptions::Skipped` -> `GreedyPilot` fallback with `tokens = query.total_tokens`, `calls = query.calls.len() as u32`, `skipped = true`.
      - `ScoredOptions::Choice { indices, probs, optional }` -> `resolve_choice(view, &indices, &probs, optional)`.
      - `ScoredOptions::Multi { probs }` -> `resolve_many(view, &probs)`.
    - Apply `error_rate`, compute `effect`, build `note` and `Choice` unchanged.
    - Remove unused `Plan`, `MAX_CHOICE_OPTIONS`, `argmax` (or move `argmax` to `questions.rs` if shared) and `JevResponse` imports from `src/pilot/jev.rs`.

- [x] **Step 5: Verify full suite**
  Run:
  ```bash
  cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --release --workspace -- --ignored --skip live_
  ```
  Expected: clean format, zero clippy warnings, all tests PASS including `refactor_preserves_picks_and_duel_log_bytes` with byte-for-byte identical Duel log output.

- [x] **Step 6: Commit (when approved / ready to commit)**
  Commit message: `refactor: centralize multi-call Jev execution in questions::query_decision`

---

### Task 2: Shortlist-then-score for large multi-selects (>20 options)

Prevent O(N) Noul fan-out and Laya >20-option accuracy degradation on large multi-select decisions (`max > 1` and `options.len() > 20`) by shortlisting down to at most 20 candidates in one chunked Choice call, then scoring only the shortlisted candidates with Nouls in a second call. Small multi-selects (`<= 20` options) stay unchanged.

**Files:**
- Modify: `src/jev/questions.rs` (add `MAX_NOULS_PER_REQUEST = 20`, shortlist-then-score path inside `query_decision`, `noul_probs_for` helper, documented `min` fallback)
- Modify: `tests/jev_questions.rs` (add shortlist-then-score tests and update the old 40/64/65/80-option multi-select tests)
- Modify: `tests/jev_pilot.rs` (add end-to-end >20-option multi-select test verifying `note.calls == 2`, `min`/`max` handling, and `SelectSum` fallback)

**Interfaces:**
- Consumes: `query_decision`, `QueryResult`, `ScoredOptions`, `JevCallRecord` from Task 1
- Produces (in `src/jev/questions.rs`):
  ```rust
  /// Maximum Noul questions sent in a single Jev request. Multi-selects with more
  /// than this many options use the two-call shortlist-then-score plan.
  pub const MAX_NOULS_PER_REQUEST: usize = 20;
  ```
- **Shortlist-then-score rules (inside `query_decision`, for `view.decision.max > 1`):**
  1. **`order.len() <= MAX_NOULS_PER_REQUEST` (<= 20):** unchanged single Noul call (`plan: "many"`, `calls.len() == 1`, labels once in `state.selection_options`, `"o{idx}"` per option).
  2. **`order.len() > MAX_NOULS_PER_REQUEST` (> 20):**
     - **Call 1 (shortlist):** split `order` into chunks of at most `MAX_NOULS_PER_REQUEST` (20) options; emit Choice questions `"pick0"`, `"pick1"`, ... (`include_do_nothing = false`) all in **one** request. Enforce `MAX_QUESTIONS_PER_REQUEST` (64) and token size guard (`fits_limits`, retrying with `EMPTY_RECALL`, else `Skipped` with 0 calls).
     - **Shortlist selection:** let `per_chunk = MAX_NOULS_PER_REQUEST.div_ceil(chunks.len())`. Sort each chunk's options by descending chunk probability (tie-break by position in chunk). Take the top `per_chunk` options from each chunk in chunk order, stopping at `MAX_NOULS_PER_REQUEST` (20) total.
     - **Call 2 (score):** build one Noul request over the shortlisted option indices, **exact same format as the small case** (`state.selection_options` holds the shortlisted labels once in shortlist order; questions `"o{idx}"` for each `&idx` in shortlist; using `effective_recall`). Enforce `MAX_QUESTIONS_PER_REQUEST` and token size guard (`fits_limits`, retrying with `EMPTY_RECALL` if needed; if still over limits, return `Skipped` with Call 1 recorded and do not send Call 2).
     - **Output:** `ScoredOptions::Multi { probs }` of length `view.decision.options.len()` where each shortlisted `idx` gets its Noul probability from `"o{idx}"` and every option left out of the shortlist gets `0.0`. `plan: "many_shortlist"`, `calls.len() == 2`, `total_tokens = resp1.input_tokens + resp2.input_tokens`.
  3. **Documented fallback when the shortlist cannot reach `min`:**
     - **Case A (`view.decision.min > MAX_NOULS_PER_REQUEST`):** a 20-option shortlist can never satisfy `min`. Before making any call, return `QueryResult { scored: ScoredOptions::Skipped, plan: "skip", calls: Vec::new(), total_tokens: 0 }` so `JevPilot` falls back to `GreedyPilot` with 0 tokens spent.
     - **Case B (`view.decision.min <= MAX_NOULS_PER_REQUEST`, short tail chunk leaves pass-1 count `< min`, e.g. 41 options in chunks 20/20/1 with `min = 18` -> 7+7+1 = 15):** top up the shortlist round-robin from chunks that still have unselected options (next highest chunk probability in each chunk) until `shortlist.len() == view.decision.min` (always `<= 20`), then proceed to Call 2.
     - **Case C (encoding constraint such as `SelectSum` / `SelectTribute` where shortlisted options cannot encode a legal pick):** `JevPilot::resolve_many` already checks `first_encodable_prefix` and falls back to `GreedyPilot` (`fallback: true`).

- [x] **Step 1: Write the failing tests in `tests/jev_questions.rs` and `tests/jev_pilot.rs`**
  In `tests/jev_questions.rs`:
  - `multi_select_at_or_below_20_stays_single_noul_call`: 20 options, `min=1, max=2` -> `plan == "many"`, `calls.len() == 1`, 20 Noul questions, `selection_options` length 20.
  - `multi_select_over_20_shortlists_then_scores`: 48 options (mirroring Turn 19), `min=1, max=2` -> `plan == "many_shortlist"`, `calls.len() == 2`:
    - Call 1 has 3 Choice questions (`pick0` = 20, `pick1` = 20, `pick2` = 8), `total_tokens == t1 + t2`.
    - Shortlist takes top `ceil(20/3) = 7` from chunk 0, top `7` from chunk 1, top `6` from chunk 2 (20 total).
    - Call 2 has 20 Noul questions (`"o{idx}"` for shortlisted indices only), `state.selection_options.len() == 20`, no `"options"` inside Noul instructions.
    - `ScoredOptions::Multi { probs }` has length 48; shortlisted indices carry Call 2's Noul probs and the 28 unshortlisted indices are exactly `0.0`.
  - `multi_select_shortlist_tops_up_when_tail_chunk_leaves_shortlist_below_min`: 41 options (chunks 20, 20, 1), `min = 18, max = 20` -> pass 1 yields 7+7+1 = 15, round-robin top-up brings shortlist to 18 (Call 2 has 18 Nouls, `<= 20`).
  - `multi_select_with_min_over_20_skips_with_zero_calls`: 40 options, `min = 25, max = 30` -> `ScoredOptions::Skipped`, `plan == "skip"`, `calls.is_empty()`, `total_tokens == 0`.
  - `multi_select_over_64_chunks_skips_with_zero_calls`: 1,281 options (65 chunks > `MAX_QUESTIONS_PER_REQUEST = 64`), `min = 1, max = 2` -> `ScoredOptions::Skipped`, `calls.is_empty()`. (Replaces the old `multi_select_over_64_options_is_skipped` test; also verify 80 options now succeeds in 2 calls with 4 Choice chunks + 20 Nouls.)
  - `multi_select_shortlist_enforces_size_guard_on_call_2`: huge board state where Call 1 fits (or drops memory) and Call 2 checks `fits_limits`, never sending an oversized request.
  - Update `many_plan_request_bytes_grow_linearly` to compare 10 vs 20 options (the small `Many` range).
  In `tests/jev_pilot.rs`:
  - `large_multi_select_uses_two_calls_and_respects_min_max`: 48 options, `min = 1, max = 2` via `JevPilot::decide` + `FakeJev` -> picks 1..=2 legal shortlisted options, `note["calls"] == 2`, `note["tokens"] == t1 + t2`, `note["fallback"] == false`, `note["skipped"] == false`.

- [x] **Step 2: Run targeted tests to verify they fail**
  Run: `cargo test --test jev_questions --test jev_pilot`
  Expected: FAIL (`MAX_NOULS_PER_REQUEST` undefined and >20-option multi-select still uses 1 Noul call / skips >64).

- [x] **Step 3: Implement shortlist-then-score in `src/jev/questions.rs`**
  - Add `pub const MAX_NOULS_PER_REQUEST: usize = 20;`.
  - Extract `build_noul_request(view, db, recall, indices)` shared by small `Many` and Call 2 of `many_shortlist`.
  - Extract `select_shortlist(chunks, ranked_per_chunk, min)` implementing the `ceil(20 / chunks)` quota (capped at 20) plus round-robin top-up to `min`.
  - Extract `noul_probs_for(resp, indices, total_options) -> Result<Vec<f64>>` filling shortlisted indices and leaving others `0.0`.
  - Wire the >20 branch inside `query_decision` with `min > MAX_NOULS_PER_REQUEST` skip fallback and `fits_limits` checks on both Call 1 and Call 2.

- [x] **Step 4: Verify full suite**
  Run:
  ```bash
  cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --release --workspace -- --ignored --skip live_
  ```
  Expected: clean format, zero clippy warnings, all tests PASS.

- [x] **Step 5: Commit (when approved / ready to commit)**
  Commit message: `feat: shortlist-then-score multi-selects over 20 options`

---

### Task 3: Teacher Log (Candidate 2: `TeacherLog<W>` / `TeacherSink`)

An opt-in, per-side JSONL file recording exact wire requests (`jev::wire_body`) and full Jev answers for every Jev decision in a Duel, owned by the CLI via `TeacherLog<W>` and fed by a cloneable `Send + Sync` `TeacherSink` on `JevPilot`. Separate from `DuelRecord`, whose schema and bytes stay unchanged.

**Changes from the 2026-12-15 draft (required by Candidate 2 and Step 1/Task 2):**
1. **Ownership & `Send`:** Replace `JevPilot::with_teacher_log(Box<dyn Write>)` with CLI-owned `TeacherLog<W: Write + Send + 'static>` + `JevPilot::with_teacher_sink(self, sink: TeacherSink) -> Self`. `TeacherLog::finish(self, result: &DuelResult) -> io::Result<W>` writes the single `{"duel_end": ...}` line without reopening files, `Drop` writes an aborted `duel_end` fallback if unfinished, and `JevPilot` stays `Send`.
2. **Single wire-body source of truth:** Each call's `"request"` is built with `crate::jev::wire_body(&call.request)` (added in Step 1 `dc4dc3a`), so `TeacherLog::start(writer, seed)` takes no separate `model` parameter and cannot drift from `HttpJev`.
3. **`"plan"` values:** Extended from `"one | chunked | many"` to `"one | chunked | many | many_shortlist"`, where `"many"` (<= 20 options) has 1 Noul call and `"many_shortlist"` (> 20 options) has 2 calls (Call 1 chunked Choice shortlist + Call 2 Noul scoring).

**Files:**
- Create: `src/pilot/teacher.rs` (`TeacherExchange`, `TeacherLog<W>`, `TeacherSink`, `teacher_log_path`)
- Modify: `src/pilot/mod.rs` (declare `mod teacher` and re-export `TeacherExchange`, `TeacherLog`, `TeacherSink`, `teacher_log_path`)
- Modify: `src/pilot/jev.rs` (add `teacher: Option<TeacherSink>`, `with_teacher_sink`, emit `TeacherExchange` on non-skipped decisions)
- Modify: `src/main.rs` (add `--teacher-log` flag to `DuelArgs`, error exit 1 when no side is `jev`, create per-side `TeacherLog<File>` at `<log without .jsonl>.teacher-p<player>.jsonl`, call `finish(&result)` after `play_duel_with_engine`)
- Modify: `GLOSSARY.md` (add **Teacher Log** entry)
- Create: `tests/teacher_log.rs`

**Interfaces:**
- Consumes: `crate::jev::{wire_body, questions::{JevCallRecord, QueryResult, Recall, phase_name}}`, `crate::duel::{DuelOutcome, DuelResult}`, `crate::engine::decision::DecisionKind`
- Produces (in `src/pilot/teacher.rs` and `src/pilot/jev.rs`):
  ```rust
  // src/pilot/teacher.rs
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

  /// Single-owner, end-once JSONL chronicle for one Jev side (separate from DuelRecord).
  pub struct TeacherLog<W: Write + Send + 'static> { /* Arc<Mutex<TeacherState<W>>> */ }

  /// Lightweight, cloneable `Send + Sync` handle that writes exchange lines into its `TeacherLog`.
  #[derive(Clone)]
  pub struct TeacherSink { /* Arc<dyn ExchangeWriter + Send + Sync> */ }

  impl<W: Write + Send + 'static> TeacherLog<W> {
      pub fn start(writer: W, seed: u64) -> Self;
      pub fn sink(&self) -> TeacherSink;
      /// Writes the single `{"duel_end": result}` line, flushes, and returns `W`.
      /// Works even while `TeacherSink` clones remain alive; subsequent sink writes fail cleanly.
      /// `Drop` writes an aborted fallback `duel_end` if `finish` was never called.
      pub fn finish(self, result: &DuelResult) -> io::Result<W>;
  }

  impl TeacherSink {
      pub fn record(&self, exchange: &TeacherExchange<'_>) -> io::Result<()>;
  }

  /// Strips a trailing `.jsonl` from `log_path` (if present) and appends `.teacher-p<player>.jsonl`.
  pub fn teacher_log_path(log_path: &Path, player: u8) -> PathBuf;

  // src/pilot/jev.rs
  impl<'a, A: JevApi> JevPilot<'a, A> {
      pub fn with_teacher_sink(self, sink: TeacherSink) -> Self;
  }
  ```
- **Line format:**
  - One **exchange line** per non-skipped, non-forced Jev decision (after picks & `effect` are final):
    ```json
    {"exchange": {
      "seed": 1, "player": 0, "turn": 3, "phase": "Main Phase 1",
      "kind": "IdleCommand", "prompt": null,
      "options": ["<label of option 0>", "..."],
      "order": [2, 0, 1],
      "recall": {"graves": true, "banished": true, "my_deck": false},
      "forgot": ["my_deck"],
      "plan": "one | chunked | many | many_shortlist",
      "calls": [
        {"request": {"model": "jev-1.14.0", "state": {...}, "questions": {...}},
         "answers": {...},
         "input_tokens": 2431}
      ],
      "picks": [0],
      "effect": null
    }}
    ```
  - Final line: `{"duel_end": <same DuelResult as the Duel log>}`, written by `TeacherLog::finish` (including on Aborted Duels), or an aborted `duel_end` fallback on `Drop`.
  - `ScoredOptions::Skipped`, forced decisions, and decisions whose Jev call errored write no exchange line.
  - CLI: `ygo duel ... --teacher-log` (bool, default false). Writes `<log without .jsonl>.teacher-p<player>.jsonl` for each Jev side; Greedy sides write nothing; `--teacher-log` with no Jev side exits 1 before starting the Duel or creating any log files.

- [x] **Step 1: Write the failing tests in `tests/teacher_log.rs`**
  Offline with `FakeJev`, `ScriptedEngine`, `TeacherLog::start(Vec::new(), seed)`, and `assert_cmd` for CLI checks:
  - `no_flag_writes_nothing_and_log_is_unchanged`: same seed with and without `with_teacher_sink` produces byte-for-byte identical Duel log bytes.
  - `exchange_request_is_exactly_what_was_sent`: a recording `JevApi` double captures every `JevRequest`; each logged `calls[i].request` equals `jev::wire_body(&captured[i])`.
  - `answers_are_complete`: a Choice with >5 options (e.g. 7 options) records every option in `calls[0].answers.pick.probabilities` (not truncated to top 5).
  - `chunked_decision_has_two_calls`: >255 single-pick options logs `plan == "chunked"` and `calls.len() == 2`.
  - `many_plan_has_one_noul_per_option`: <=20 multi-select options logs `plan == "many"`, `calls.len() == 1`, one Noul per option, `selection_options` in `state`.
  - `many_shortlist_decision_has_two_calls`: >20 multi-select options (e.g. 48) logs `plan == "many_shortlist"`, `calls.len() == 2` (Call 1 Choice chunks, Call 2 20 Nouls).
  - `skip_and_forced_write_no_line`: `RockPaperScissors` (`Skipped`) and forced 1-option decisions write no exchange line; only `duel_end` is present.
  - `effect_and_picks_match_duel_record_line`: across `temperature`, `error`, and `memory` effects, each exchange's `picks`, `effect`, `forgot`, `turn`, `player`, `kind`, and `options` match the corresponding `DuelRecord` decision line.
  - `aborted_duel_still_ends_with_duel_end`: a `FakeJev` error mid-Duel leaves exchange lines for the prior decisions, no line for the failed decision, and exactly one `duel_end` (even when `finish` is called while `JevPilot` still holds its `TeacherSink`).
  - `teacher_log_drop_writes_aborted_duel_end`: dropping `TeacherLog` without calling `finish` writes an aborted `{"duel_end": ...}` line to a shared buffer/file.
  - `jev_pilot_with_teacher_sink_is_send`: compile-time assertion `fn assert_send<T: Send>() {}; assert_send::<JevPilot<'_, FakeJev>>();`.
  - `teacher_log_path_strips_jsonl_suffix`: verifies `runs/a.jsonl` -> `runs/a.teacher-p0.jsonl`, `runs/a.b.jsonl` -> `runs/a.b.teacher-p1.jsonl`, `runs/a` -> `runs/a.teacher-p0.jsonl`.
  - `flag_without_jev_side_is_error_exit_1`: `ygo duel --pilots greedy,greedy --teacher-log ...` exits 1, mentions `--teacher-log`, and creates neither Duel log nor teacher log files.
  - `cli_teacher_log_writes_per_side_file_with_duel_end` (`#[ignore]` offline with `YGO_FAKE_JEV` + `tests/fixtures/vanilla.ydk`, exercised by `--ignored --skip live_`): runs `ygo duel --pilots jev,greedy --teacher-log --log <dir>/run.jsonl`, verifies `<dir>/run.teacher-p0.jsonl` exists with exchange lines + one `duel_end` matching the Duel log, and `<dir>/run.teacher-p1.jsonl` does not exist.

- [x] **Step 2: Run `cargo test --test teacher_log` to verify it fails**
  Run: `cargo test --test teacher_log`
  Expected: FAIL to compile (`TeacherLog`, `TeacherSink`, `with_teacher_sink`, `teacher_log_path` do not exist).

- [x] **Step 3: Implement `TeacherLog` / `TeacherSink`, wire `JevPilot` and `src/main.rs`, and update `GLOSSARY.md`**
  - Create `src/pilot/teacher.rs` with `TeacherExchange`, `TeacherLog<W>`, `TeacherSink`, `teacher_log_path`, using `LineWriter<W>`, internal `Arc<Mutex<TeacherState<W>>>`, and `crate::jev::wire_body`.
  - Re-export from `src/pilot/mod.rs`.
  - Add `teacher: Option<TeacherSink>` and `with_teacher_sink` to `JevPilot` in `src/pilot/jev.rs`; emit `TeacherExchange` on non-skipped decisions (propagating writer I/O errors via `?`).
  - Wire `--teacher-log` in `src/main.rs`: reject `jev_sides == 0` with exit 1 before starting the Duel or creating files; create `TeacherLog<File>` per Jev side; attach `.sink()` via `with_teacher_sink`; call `.finish(&result)?` after `play_duel_with_engine`.
  - Add **Teacher Log** to `GLOSSARY.md` under `### Play`.

- [x] **Step 4: Verify full suite**
  Run:
  ```bash
  cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo test --release --workspace -- --ignored --skip live_
  ```
  Expected: clean format, zero clippy warnings, all tests PASS.

- [x] **Step 5: Commit (when approved / ready to commit)**
  Commit message: `feat: opt-in Teacher Log of Jev exchanges for Laya distillation`

---

## Notes for later M3 tasks (not part of Step 2)

- **Architecture-review Candidate 1:** Concurrent `JevApi` (`&self` + `Send + Sync`) and reserve-and-settle `SharedBudget` (removes `SharedJev` mutex serialization and fixes parallel spend-cap TOCTOU races).
- **Architecture-review Candidate 3:** Card telemetry (`PlayerCardEvents`: `drawn` / `played_from_hand`) in `DuelSession` and readable `DuelRecord` (`Deserialize` + `read_record`).
- **Architecture-review Candidate 4:** Extract `DuelEnv` (with `ScriptDir` in-memory Lua script cache) and `run_configured_duel` out of `src/main.rs` for reuse by `ygo matchup` and `ygo gauntlet`.
- **Architecture-review Candidate 5:** `MetaDeck` loader (`load_meta_decks`) and `Gauntlet` builder (`build_gauntlet`) in `src/data/` with Format legality/playability filtering and include/exclude overrides.
- **M3 Matchups & Gauntlet features:** adaptive Duel counts, first/second seat balance, parallel Duels, Build Score, Forgiveness, card stats (`win rate when drawn`, `dead-card rate`).
- Batch runs that use Jev should pass `--teacher-log` by default once the user confirms.
- Laya constraints to keep in mind when distillation work is planned: ~1,000-token default window on `laya-multilingual` (512 on `english`) against our ~2,500-token state, accuracy drop above ~20 options per choice, max 64 questions per request. A compact state encoding may be worth a task of its own. Fine-tuning itself (Colab) is a separate milestone.
