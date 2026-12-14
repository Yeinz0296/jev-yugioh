# Design Exploration: Duel Session and Duel Record Modules

**Scope:** Design exploration (no production code) for deepening `src/duel.rs`, `src/watchdog.rs`, and `src/main.rs` into **Duel Session** and **Duel Record** modules ahead of M2 Tasks 2–9.

---

## 1. Current State (Verified)

Code audit of `main` confirms the review and adds several corrections:

- **No session interface.** `play_duel` (`src/duel.rs:86-216`, 131 lines; loop `117-207`) mixes message decoding, `MSG_WIN`/`MSG_RETRY`, `RetryGuard`, `DECISION_CAP` (`5000`), Pilot calls, encoding, and JSONL writes. `Track` (`src/duel.rs:34-75`) hand-parses phase/LP bytes because `mod reader;` is private in `src/engine/mod.rs:5` even though `Reader` (`src/engine/reader.rs:5-57`) is `pub(crate)`. `known` (`src/duel.rs:93-97`) flattens `main` and `extra` without deduplicating.
- **Unlogged `?` exits start before the loop.** `play_duel` writes `duel_start` (`src/duel.rs:98-105`) *before* `EngineDuel::new(setup)?` (`106`), leaving an unclosed log on startup error. In the loop, `duel.process()?` (`118`), `Decision::parse()?` (`136`), `pilot.decide()?` (`185`), and `write_line()?` (`197`, `214`) all skip `duel_end`. (Logical/engine/Pilot errors can write `duel_end`; underlying writer I/O errors cannot.)
- **Decision-count bug waiting in Task 2.** `src/duel.rs:175` increments `decisions += 1` *before* `pilot.decide` (`179-185`) and `write_line` (`186-197`). Turning `pilot.decide` errors into `Aborted` without moving that increment makes `DuelResult.decisions` exceed logged lines by 1, breaking `tests/duel_loop.rs:69` (`lines.len() == result.decisions + 2`). Invalid `encode` (`198-204`) logs the rejected choice before aborting.
- **`tests/decision.rs` drifted from `play_duel`.** `driver::play` (`tests/decision.rs:1047-1104`) checks `MSG_RETRY` *before* `MSG_WIN` (`1070-1077`), whereas `play_duel` breaks immediately on `MSG_WIN` (`src/duel.rs:124-133`); scans `.rev().find_map(Decision::parse)` (`1081-1084`) instead of parsing forward (`src/duel.rs:136-138`); panics on the first `MSG_RETRY` rather than using `RetryGuard` (`src/pilot/mod.rs:38-59`); caps at `20_000`; and already isolates hangs via a worker thread plus `rx.recv_timeout` (`1132-1136`).
- **JSONL schema and end-once span three files:**
  1. `src/main.rs:199-204` writes `"run"`; `216-221, 254-274` (`timeout_result`) re-read the log file on timeout, count `v.get("pilot").is_some()`, take `max(v["turn"])` (under-counting a turn that hangs before a decision), append `duel_end`, and call `exit(2)`; `236-241` parks the main thread if `claim.watchdog_won()`.
  2. `src/duel.rs:98-105, 186-197, 214` writes `duel_start`, decision lines, and normal `duel_end`.
  3. `src/watchdog.rs:63-103` (`ClaimingLog`) sniffs bytes for `b"{\"duel_end\""`. M2 Task 1's `SharedLog` keeps that sniffing and drops `Claim` without specifying how `main.rs:236-241` distinguishes watchdog refusal from I/O error. Task 1's `EngineClock::enter`/`leave` in `EngineDuel::process` (`src/engine/ffi_duel.rs:207-229`) also needs a `Drop` guard so early `?` returns (`215`, `225`) do not leave the clock stuck busy.
- **Why `tests/cli.rs` tests are `#[ignore]`.** Four planned Task 9 tests exit before `EngineDuel::new` and are ignored only because they default to repo `data/` instead of a temp mini-cdb.

---

## 2. Three Interface Designs

All three share one engine seam in `src/engine/mod.rs` with two adapters: `EngineDuel` (production) and `ScriptedEngine` (offline tests fed from `tests/fixtures/decisions/*.bin` and hand-built `RawMessage` batches):

```rust
pub trait DuelEngine {
    fn process(&mut self) -> Result<Vec<RawMessage>, EngineError>;
    fn respond(&mut self, bytes: &[u8]);
    fn is_ended(&self) -> bool;
    fn board(&mut self) -> Result<Board, EngineError>;
}
```

Exposing `board(&mut self)` (rather than raw `query_location` bytes) lets `ScriptedEngine` return typed `Board`s without synthesizing query buffers, while `EngineDuel` delegates to `board::read_from_query` (`tests/board.rs` still tests `parse_location`). `&mut self` matches ocgcore's internal buffer mutation.

---

### Design 1: Linear Step Machine + Shared-Handle Record (`EngineClock` Watchdog)

Pull state machine with a one-shot borrowing `Pending` token; mutex-backed `DuelRecord` + `AbortHandle`; `EngineClock` moved out of `ffi_duel` into a decorating adapter.

```rust
pub enum Step<'a, E: DuelEngine> { Pending(Pending<'a, E>), Ended(DuelOutcome) }

impl<'a, E: DuelEngine> DuelSession<'a, E> {
    pub fn new(engine: E, db: &'a CardDb, known: Vec<CardId>) -> Self;
    pub fn with_max_retries(self, max_retries: u32) -> Self;
    pub fn next(&mut self) -> Result<Step<'_, E>, SessionError>;
    pub fn turn(&self) -> u32;
}
impl<E: DuelEngine> Pending<'_, E> {
    pub fn decision(&self) -> &Decision;
    pub fn turn(&self) -> u32;
    pub fn phase(&self) -> u32;
    pub fn life_points(&self) -> [i32; 2];
    pub fn prompt(&self) -> Option<&str>;
    pub fn is_retry(&self) -> bool;
    pub fn board(&mut self) -> Result<Board, EngineError>;
    pub fn view<'b>(&'b self, board: &'b Board) -> DecisionView<'b>;
    pub fn answer(self, picks: &[usize]) -> Result<(), EncodeError>;
}

pub struct TimedEngine<E: DuelEngine> { /* wraps process() via EngineClock Drop guard */ }
impl<E: DuelEngine> TimedEngine<E> { pub fn new(inner: E, clock: Arc<EngineClock>) -> Self; }

pub enum RecordError { AlreadyEnded, Io(io::Error) }
impl<W: Write + Send + 'static> DuelRecord<W> {
    pub fn start(writer: W, meta: Option<&CliMeta>, start: &DuelStart) -> io::Result<Self>;
    pub fn abort_handle(&self) -> AbortHandle;
    pub fn set_turn(&self, turn: u32);
    pub fn log_decision(&self, entry: &DecisionLog<'_>) -> Result<(), RecordError>;
    pub fn finish(&self, outcome: DuelOutcome, turns: u32) -> Result<DuelResult, RecordError>;
    pub fn into_writer(self) -> Result<W, Self>;
}
impl AbortHandle {
    pub fn abort(&self, reason: impl Into<String>) -> Option<DuelResult>;
    pub fn ended_by_abort(&self) -> bool;
}
```

- **Invariants & errors:** `Pending::answer(self, ...)` consumes `Pending` (compile-time prevention of double-submit). Dropping `Pending` on Pilot error is legal; calling `next()` again returns `SessionError::UnansweredDecision`. `board()` is lazy (skipped for forced Decisions and `tests/decision.rs`). `DuelSession` hides `Track` (via `Reader`), `MSG_HINT` (`HINT_SELECTMSG`) prompt retention/clearing, `MSG_WIN` precedence, last-decision-in-batch, `MSG_RETRY` re-ask, and `RetryGuard`. `DuelRecord` guarantees one `duel_end` and nothing after under one `Mutex`, increments `decisions` only in `log_decision`, and keeps `turns` current via `set_turn`. `AlreadyEnded` is distinct from `Io`.
- **Seams & adapters:** `DuelEngine` (`EngineDuel`, `ScriptedEngine`, `TimedEngine<E>`); `Write` (`LineWriter<File>`, `Vec<u8>`).
- **Tests:** Offline tests cover `MSG_WIN` mid-batch, `MSG_RETRY` re-ask/abort, `MSG_HINT` capture/clear, LP/turn/phase, forced skipping, Pilot-error and spend-cap aborts (`ScriptedEngine` + `BudgetedJev<FakeJev>`), and `finish`-vs-`abort` races. `tests/decision.rs` deletes `driver::play` (`with_max_retries(1)`). `tests/duel_loop.rs` drops `RetryGuard` unit tests and keeps only the two `#[ignore]` vanilla smoke tests. `tests/watchdog.rs` drops `ClaimingLog`/`SharedLog` tests.
- **Watchdog fit:** Engine runs on main thread inside `TimedEngine`. Watchdog polls `EngineClock` every 50 ms, calls `abort_handle.abort("engine timeout")`, prints result (plus spend via `Arc<Mutex<Budget>>`), and calls `exit(2)`. Main thread sees `AlreadyEnded`, checks `ended_by_abort()`, and parks.

---

### Design 2: Event-Stream Session + Owned Typestate Record + Threaded Engine

Eliminates the watchdog thread, `EngineClock`, `Mutex`, `AbortHandle`, and `thread::park()` by isolating `EngineDuel` on a worker thread behind `recv_timeout`. The main thread owns `DuelRecord` exclusively.

```rust
pub enum SessionEvent {
    Turn(u32),
    Decision(PendingDecision), // owned: decision, turn, phase, life_points, prompt, is_retry
    Ended(DuelOutcome),
}
impl<'a, E: DuelEngine> DuelSession<'a, E> {
    pub fn new(engine: E, db: &'a CardDb, known: Vec<CardId>) -> Self;
    pub fn next_event(&mut self) -> Result<SessionEvent, SessionError>;
    pub fn board(&mut self) -> Result<Board, EngineError>;
    pub fn respond(&mut self, picks: &[usize]) -> Result<(), SessionError>;
}

impl ThreadedEngine {
    pub fn spawn<E: DuelEngine>(
        timeout: Duration, make: impl FnOnce() -> Result<E> + Send + 'static,
    ) -> Result<Self>;
} // impl DuelEngine -> Err(EngineError::Timeout) on recv_timeout

impl<W: Write> DuelRecord<W> {
    pub fn start(writer: W, meta: Option<&CliMeta>, start: &DuelStart) -> io::Result<Self>;
    pub fn note_turn(&mut self, turn: u32);
    pub fn log_decision(&mut self, entry: &DecisionLog<'_>) -> io::Result<()>;
    pub fn finish(self, outcome: DuelOutcome) -> io::Result<(DuelResult, W)>;
}
```

- **Invariants & errors:** `finish(self, ...)` consumes `DuelRecord`: writing after `duel_end` or ending twice is a compile error, with zero locks (a `Drop` fallback closes unfinished records on unwind). `DuelSession` yields owned `SessionEvent`s; out-of-order `next_event()`/`respond()` returns a runtime `SessionError`. `EngineError::Timeout` routes through `play_duel`'s single abort exit.
- **Seams & adapters:** `DuelEngine` (`EngineDuel` directly in tests, `ScriptedEngine` offline, `ThreadedEngine` in CLI and offline timeout tests wrapping a blocking `ScriptedEngine`). `EngineDuel<'a>` keeps borrowed lifetimes with zero `unsafe`: `ThreadedEngine::spawn` holds `Arc<CardDb>`, `Arc<ScriptDir>`, and `[Deck; 2]` on the worker thread stack and borrows them locally.
- **Tests:** All Design 1 offline tests plus an offline timeout test (`ThreadedEngine::spawn(20ms, || Ok(blocking_scripted))`) verifying `play_duel` writes one `duel_end` and returns `Ok(DuelResult)` in-process. `src/watchdog.rs` and `tests/watchdog.rs` are **deleted** (replaced by `tests/duel_record.rs` + `ThreadedEngine` tests). `tests/decision.rs` deletes `driver::play` and its manual thread timeout (`1132-1136`).
- **Watchdog fit:** No watchdog thread. Pilot work (Jev HTTP, `Budget`, JSONL) runs on the main thread between `process()` calls, so `recv_timeout` measures **only engine calls** with zero polling jitter. On timeout, `ThreadedEngine` detaches the hung worker thread (`tests/decision.rs:1005`), `play_duel` writes `duel_end` and returns `DuelResult`, and `main.rs` prints `spent:` and `result:` in one path before `exit(2)` reaps the worker.

---

### Design 3: Callback Driver + `RecordSink` / Returned `DuelTranscript`

Inverted control: one driver owns the loop, protocol, forced-Decision policy, and error routing, invoking a visitor trait and a record sink.

```rust
pub struct SessionConfig { pub decision_cap: u32, pub max_retries: u32, pub auto_forced: bool }
pub struct DecisionContext<'a> { /* decision, turn, phase, life_points, prompt, is_retry, board fn */ }
impl DecisionContext<'_> { pub fn board(&mut self) -> Result<Board, EngineError>; }

pub trait DuelHandler {
    fn decide(&mut self, ctx: &mut DecisionContext<'_>) -> Result<Choice>;
    fn on_forced(&mut self, _ctx: &DecisionContext<'_>, _picks: &[usize]) {}
    fn on_retry(&mut self, _decision: &Decision) -> ControlFlow<String> { ControlFlow::Continue(()) }
}
pub trait RecordSink {
    fn on_turn(&mut self, turn: u32);
    fn on_decision(&mut self, entry: &DecisionLog<'_>) -> Result<(), RecordError>;
    fn finish(&mut self, outcome: DuelOutcome, turns: u32) -> Result<DuelResult, RecordError>;
}
pub fn run_duel<E: DuelEngine>(
    engine: E, db: &CardDb, known: Vec<CardId>,
    config: SessionConfig, handler: &mut dyn DuelHandler, sink: &mut dyn RecordSink,
) -> Result<DuelResult, RecordError>;
```

- **Invariants & errors:** Ordering is enforced by construction; `run_duel` routes every failure into `sink.finish(Aborted { .. })`. A pure returned-value `DuelTranscript` (with no streaming sink) fails under hangs/crashes — `exit(2)` would lose every prior decision and break `tail -f` on slow Jev Duels — so `RecordSink` still needs a mutex-backed streaming `JsonlSink` alongside `MemorySink`.
- **Seams & adapters:** Three seams — `DuelEngine` (`EngineDuel`, `ScriptedEngine`, `TimedEngine`), `DuelHandler` (`PilotPair`, `tests/decision.rs` driver), and `RecordSink` (`JsonlSink`, `MemorySink`, `NoopSink`).
- **Tests & watchdog:** Same offline coverage and watchdog model as Design 1; `MemorySink` gives structured assertions without JSONL parsing, but `tests/decision.rs` and unit tests must wrap closures in `DuelHandler` + a sink instead of stepping directly.

---

## 3. Comparison

| Criterion | Design 1 (Linear Step + Shared Record) | Design 2 (Event Stream + Owned Record + Threaded Engine) | Design 3 (Callback Driver + Sink/Transcript) |
|---|---|---|---|
| **Depth** | Deep session (`next`/`Pending`); moderate record (`AbortHandle`, `AlreadyEnded`, `park()`). | Moderate session (runtime ordering); **deepest** record & timeout (no lock, no watchdog module). | Deep single entry (`run_duel`), but widened by `SessionConfig`, `DuelHandler`, `RecordSink`, `ControlFlow`. |
| **Leverage** | High for `play_duel`, `tests/decision.rs`, and M7 RL (PyO3 pull stepping). | High for `main.rs` (one exit prints `spent:` + `result:` on timeout) and `tests/decision.rs`. | Low for M7 RL (inverted control fights Gym `step` loops) and verbose for small tests. |
| **Locality** | Protocol in `DuelSession`, schema in `DuelRecord`; timeout still spans 4 places. | **Highest:** timeout localized in `ThreadedEngine`; every abort shares one exit in `play_duel` and `main.rs`. | Policy in `run_duel`, but timeout stays split like Design 1 and `RecordSink` splits schema. |
| **Seam placement** | Clean `DuelEngine` seam; `EngineClock` leaves `ffi_duel`. | Cleanest: un-interruptible FFI behind `ThreadedEngine`, everything above single-threaded. | Over-seamed: extra traits mostly compensate for inverted control. |
| **Cost of change** | **Lowest:** keeps Task 1's `EngineClock`/`Watchdog`; replaces `SharedLog`. | **Medium:** replaces all of Task 1 (`watchdog.rs`); `Arc<CardDb>` in `main.rs`; ~1–2 ms channel overhead per 500-decision Duel (negligible vs 100 ms greedy / 20 s Jev). | **Medium-high:** keeps Task 1's clock/watchdog, adds three traits, reshapes callers. |

---

## 4. Recommendation (Chosen)

Adopt a **hybrid of Design 1's Session and Design 2's Record + Timeout**:

1. **Duel Session (Design 1):** linear pull state machine (`DuelSession::next() -> Result<Step<'_, E>, SessionError>`, with `Pending<'_, E>` offering lazy `board(&mut self)`, `view(&Board)`, and consuming `answer(self, picks)`).
2. **Duel Record (Design 2):** single-owner typestate `DuelRecord<W: Write>` whose `finish(self, outcome, turns)` proves end-once at compile time with zero locks, zero `AbortHandle`, and zero byte-sniffing.
3. **Engine Timeout (Design 2):** `ThreadedEngine` at the `DuelEngine` seam using `recv_timeout`, deleting `src/watchdog.rs` (`Watchdog`, `EngineClock`, `SharedLog`, `Claim`) and `main.rs`'s `thread::park()` and duplicate `exit(2)` path.

**Reasons:**
- **Deletion test:** Isolating `OCG_DuelProcess` in `ThreadedEngine` makes concurrency complexity *vanish*; `DuelSession`, `DuelRecord`, `Budget`, and `main.rs` stay 100% single-threaded.
- **Task 9 spend on timeout:** Timeout returns a normal `DuelResult`, so `main.rs` prints `spent:` and `result:` in one place without sharing `Budget`.
- **Zero `unsafe` or lifetime churn:** `EngineDuel<'a>` stays borrowed; `ThreadedEngine::spawn` holds `Arc<CardDb>` and `Arc<ScriptDir>` on the worker stack.
- **M3 & M7 fit:** Pull stepping fits M7 PyO3 RL loops; M3 subprocess batching (`docs/handoff/2026-12-14-m1-handoff.md:37`) already reaps hung workers on `exit(2)`.

*Fallback:* pure **Design 1**, if preserving Task 1's `Watchdog` and `EngineClock` outweighs deleting the watchdog thread and mutex.

---

## 5. Impact on the M2 Plan (Tasks 1–9)

- **Task 1 (in flight now):**
  - *Hybrid:* `EngineClock`, `Watchdog`, `SharedLog`, and `tests/watchdog.rs` are replaced by `ThreadedEngine` + owned `DuelRecord`; `--timeout` help wording and the timeout test requirements survive; `DuelSetup.clock` is dropped.
  - *Design 1 fallback:* `EngineClock` and `Watchdog` survive verbatim (`EngineClock` moves from `ffi_duel.rs`/`DuelSetup` into `TimedEngine<E>` with a `Drop` guard); `SharedLog` becomes `DuelRecord` + `AbortHandle`.
- **Task 2 (Forced Decisions & Pilot errors):** `Decision::forced` stays in `decision.rs`. `play_duel` shrinks to ~35 lines routing every failure to `record.finish(Aborted { .. })`. `DuelRecord::log_decision` owns incrementing `decisions`, preventing the off-by-one bug. Both `tests/duel_loop.rs` Task 2 tests **stop being `#[ignore]`** via `ScriptedEngine` + fixtures.
- **Task 3 (Extra databases & scripts):** Unchanged.
- **Task 4 (`Board`):** `EngineDuel::query_location` stays in `ffi_duel.rs` and backs `EngineDuel::board(&mut self)`. `Pending::board(&mut self)` queries lazily only for non-forced Decisions. `DecisionView` gains `board: &'a Board` and `prompt: Option<&'a str>`.
- **Task 5 (Labels & `MSG_HINT`):** `MSG_HINT` (`HINT_SELECTMSG`) parsing lives in `DuelSession` via `Reader`, exposed as `Pending::prompt()`, and clears each step. `DecisionLog` adds `prompt` in `DuelRecord`. Offline-testable via `ScriptedEngine`.
- **Task 6 (Jev client & `Budget`):** Unchanged (under Hybrid, `Budget` never crosses threads in `main.rs`).
- **Task 7 (Jev questions):** `state()` borrows `view.prompt: Option<&str>` (no per-decision clone); otherwise unchanged.
- **Task 8 (`PilotProfile` & `JevPilot`):** `Choice.note` feeds `DecisionLog.note` in `DuelRecord`. Mid-Duel spend-cap abort (`ScriptedEngine` + `BudgetedJev<FakeJev>` + `DuelRecord`) becomes an offline `tests/duel_loop.rs` test.
- **Task 9 (CLI):** `DuelRecord::start` writes `"run"` (`pilots`, `profile`, `model`, `cap_usd`), removing JSONL formatting from `main.rs`. For `tests/cli.rs`:
  - **Stop `#[ignore]` now:** `jev_without_cap_exits_1`, `estimate_over_cap_exits_1_without_network`, `missing_key_exits_1`, `estimate_flag_prints_and_exits_0`, plus existing `duel_with_illegal_deck_exits_1_and_names_problem` and `duel_with_wrong_scripts_dir_gives_one_clear_error` (pass a temp `mini.cdb`, empty `0TCG.lflist.conf`, and empty `constant.lua`).
  - **Stay `#[ignore]`:** `duel_vanilla_mirror_exits_0`, `duel_timeout_aborts_with_exit_2_and_one_duel_end`, `fake_jev_cap_reached_aborts_with_exit_2`, and `live_jev_vs_greedy_vanilla` (they run ocgcore in the binary and need `vendor/CardScripts`). Skip adding a fake-engine env var since `ScriptedEngine` + `ThreadedEngine` cover those paths offline in-process.

---

## 6. Proposed Glossary Entries

For `GLOSSARY.md` under **Play** (not edited here):

- **Duel Session**: One in-progress **Duel** translated from raw engine messages into pending Decisions, board state, and a final outcome. _Avoid_: loop, runner, state machine.
- **Duel Record**: The single-writer, end-once JSONL chronicle of one **Duel** (CLI metadata, start, every Decision, and one ending line), owning turn and decision counts. _Avoid_: transcript, log writer, audit trail.

---

## 7. Open Questions

1. **Timeout thread model vs. keeping Task 1:**
   - *Option A (Recommended):* Hybrid (`ThreadedEngine` + owned `DuelRecord`), replacing Task 1's `Watchdog`/`EngineClock`/`SharedLog`.
   - *Option B:* Design 1, keeping Task 1's `EngineClock`/`Watchdog` and replacing only `SharedLog` with a shared-handle `DuelRecord` + `AbortHandle`.
2. **When to land this refactor:**
   - *Option A (Recommended):* Right after Task 1, before Tasks 2, 4, 5, 8, and 9 add fields to `play_duel` and the JSONL schema.
   - *Option B:* Finish M2 as planned first, then refactor before M3.
3. **Logging when `Decision::encode` rejects a Pilot's picks:**
   - *Option A (Recommended):* Log the rejected decision before aborting (matches `src/duel.rs:186-205`; preserves bad picks for debugging).
   - *Option B:* Encode before logging so every logged decision is engine-legal.
4. **Where forced-Decision skipping lives:**
   - *Option A (Recommended):* In `play_duel` above `DuelSession`, keeping `DuelSession` a faithful protocol translator so `tests/decision.rs` and M7 RL observe every prompt.
   - *Option B:* Inside `DuelSession` behind a flag so callers skip forced Decisions by default.

---

## 8. Decisions (2026-12-14)

The project owner chose Option A on all four questions, adopting the **hybrid design** (Design 1's linear `DuelSession` + Design 2's owned typestate `DuelRecord` and `ThreadedEngine`):

1. **Timeout and record ownership:** Use `ThreadedEngine` + owned typestate `DuelRecord`; delete `src/watchdog.rs` (`Watchdog`, `EngineClock`, `SharedLog`) and `src/main.rs`'s `thread::park()` and second exit path.
2. **Schedule:** Land immediately after Task 1 (before Task 2) as Tasks 1b and 1c in `docs/superpowers/plans/2026-12-14-m2-jev-pilot.md`.
3. **Invalid `encode` logging:** Log the rejected decision line, then abort with `duel_end`.
4. **Forced-Decision skipping:** Lives in `play_duel` above `DuelSession`, keeping `DuelSession` faithful to the engine stream.
