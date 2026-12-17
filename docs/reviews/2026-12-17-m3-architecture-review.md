# Architecture Review: `jev-yugioh` `main` Before Milestone 3

> Written by Antigravity (report-only) on 2026-12-17 and copied here from a session scratch folder. Paths under `/tmp/claude-1000/...` (replay tool, reconstructed requests, smoke-test log) may no longer exist.

**Scope:** Read-only architecture review of `main` (`3451cc7`) ahead of Milestone 3 (**Matchups**, **Gauntlet**, parallel **Duels**, adaptive **Duel** counts, first/second balance, **Build Score**, **Forgiveness**, card stats, Task 1 **Teacher Log**, and the in-flight 48k-token `Plan::Many` fix).
**Vocabulary:** `codebase-design` (`module`, `interface`, `depth`, `seam`, `adapter`, `leverage`, `locality`, `deletion test`, `"one adapter = hypothetical seam, two = real"`) and `GLOSSARY.md`.
**Respect for settled decisions:** Preserves ADR 0001 (`docs/adr/0001-wrap-ygopro-core-instead-of-own-engine.md`) and the M2 refactor (`docs/superpowers/specs/2026-12-14-duel-session-and-record.md`: linear pull **Duel Session**, single-owner typestate **Duel Record**, `ThreadedEngine` at the `DuelEngine` seam, forced-Decision skipping in `play_duel_with_engine`).

---

## 1. Module Map (Code M3 Will Touch)

| Module | Location | Interface (what callers must know) | Rough Depth | Callers |
|---|---|---|---|---|
| **CLI (`ygo`)** | `src/main.rs` (386 L) | Subcommands `data {sync, scrape, export-meta}` and `duel` (`DuelArgs`); exit codes `0` (Win/Draw/estimate), `1` (usage/legality/cap), `2` (Aborted); hidden env seam `YGO_FAKE_JEV` (`src/main.rs:212`). | **Shallow glue with leaked orchestration.** `duel()` (`221–362`, 142 L) mixes CLI parsing with environment loading, deck validation, `SharedJev` (`113–123`), side-seed hashing (`311`), `known` collection (`337–340`), and Pilot/engine wiring. None of it is reusable from the library. | User CLI, `tests/cli.rs`. |
| **Duel runner** | `src/duel/mod.rs` (174 L) | `play_duel_with_engine(Result<E, EngineError>, &CardDb, Vec<CardId>, [&mut dyn Pilot; 2], DuelRecord<W>) -> Result<(DuelResult, W)>`; `play_duel(DuelSetup, [&mut dyn Pilot; 2], &mut dyn Write) -> Result<DuelResult>`. Owns `DECISION_CAP` (5000), forced-Decision skip, lazy `board()`, single abort exit. | **Moderate-to-deep.** Good locality for single-Duel control flow. `play_duel` (`154–174`) is a thin wrapper used only by two ignored tests. `DuelOutcome`/`DuelResult` derive `Serialize` only (`18, 25`). | `src/main.rs:350`, `tests/duel_loop.rs`. |
| **Duel Session** | `src/duel/session.rs` (324 L) | `DuelSession::new(engine, db, known)`, `with_max_retries(u32)`, `next(&mut self) -> Result<Step<'_, E>, SessionError>`, `turn()`, `into_engine()`. `Pending` exposes `decision()`, `turn()`, `phase()`, `life_points()`, `is_retry()`, `prompt()`, `board(&mut self)`, `view(&Board)`, consuming `answer(self, picks)`. | **Deep.** Hides raw `MSG_*` batch decoding, `Track` (turn/phase/LP via `Reader`), `MSG_WIN` precedence, `MSG_HINT` (`HINT_SELECTMSG`) prompt retention/clearing, `MSG_RETRY` re-ask/cap, and compile-time single-answer enforcement. Ignores `MSG_DRAW` and card-play messages (`78–103`). | `src/duel/mod.rs:63`, `tests/duel_session.rs`, `tests/decision.rs`, `tests/jev_questions.rs`. |
| **Duel Record** | `src/duel/record.rs` (161 L) | `DuelRecord::start(writer: W, Option<&RunMeta>, &DuelStart)`, `note_turn(u32)`, `decisions()`, `log_decision(&DecisionLog)`, consuming `finish(self, DuelOutcome, u32) -> io::Result<(DuelResult, W)>`, plus `Drop` fallback. | **Deep for writing; absent for reading.** Compile-time end-once guarantee with zero locks; sole owner of the Duel JSONL schema. Write-only: no deserializer/reader exists, and `DecisionLog` stores option label strings rather than `CardId`s or drawn cards. | `src/duel/mod.rs:36, 170`, `src/main.rs:342`, `tests/duel_record.rs`, `tests/duel_loop.rs`. |
| **Engine seam** | `src/engine/mod.rs` (103 L), `ffi_duel.rs` (430 L), `threaded.rs` (175 L), `scripted.rs` (106 L) | `trait DuelEngine { process, respond, is_ended, board }`. Three adapters: `EngineDuel<'a>` (ocgcore FFI, `!Send + !Sync`), `ThreadedEngine` (`spawn`, `spawn_duel`; `Send + !Sync`), `ScriptedEngine` (offline tests). | **Deep.** Real seam (3 adapters). All `unsafe` is localized to `ffi_duel.rs`. `ThreadedEngine` isolates per-call `recv_timeout` without polling or watchdog threads; `spawn_duel` holds `Arc<CardDb>`, `Arc<ScriptDir>`, `[Deck; 2]` on the worker stack. | `src/duel/`, `src/main.rs:343`, `tests/{duel_loop,duel_session,decision,engine_start,board}.rs`. |
| **Decision / Board / Labels** | `src/engine/{decision,board,labels,reader}.rs` | `Decision::{parse, forced, encode}`, `Board::{read, parse_location}`, `labels::*`, `pub(crate) Reader`. | **Deep.** Hides 21 binary `MSG_*` protocols, sum/tribute checks, 14 `OCG_DuelQueryLocation` queries, and card/zone/system-string formatting. | `src/duel/`, `src/pilot/`, `src/jev/questions.rs`, `tests/`. |
| **Pilot seam** | `src/pilot/{mod,greedy,jev,profile}.rs` | `trait Pilot { name(&self), decide(&mut self, &DecisionView) -> Result<Choice> }`. Two adapters: `GreedyPilot<'a>` (`Send + Sync`, stateless) and `JevPilot<'a, A: JevApi>` (`Send` iff `A: Send`). `PilotProfile::{sharp, casual, by_name}`. | **Deep** at the trait seam (2 real adapters, 3rd in M7). `JevPilot::decide` (`src/pilot/jev.rs:263–366`) is 104 L and leaks `questions.rs` internals (`Plan::Chunked` two-round driver, `first.state.get(...)` recall sniffing at `309–313`, `MAX_CHOICE_OPTIONS` cap at `318`). | `src/duel/mod.rs:40`, `src/main.rs:305–318`, `tests/{greedy,jev_pilot,duel_loop}.rs`. |
| **Jev client & fake** | `src/jev/{mod,client,fake}.rs` | `trait JevApi { fn ask(&mut self, &JevRequest) -> Result<JevResponse> }`. `trait Transport { fn send(&mut self, &Value) -> Result<(u16, Option<u64>, String)> }`. Adapters: `HttpJev<T>`, `FakeJev`, `BudgetedJev<A>` (+ `SharedJev` in `main.rs`). | **Deep** for HTTP retry/backoff/key-redaction, **undermined by `&mut self`**. `ReqwestTransport::send` never mutates `self` (`client.rs:55–75`), yet `&mut self` prevents lock-free sharing across threads. `MODEL` is injected only in `HttpJev::ask` (`171–175`). | `src/pilot/jev.rs`, `src/jev/budget.rs`, `src/main.rs:108–123, 208–219`, `tests/{jev_client,jev_pilot,duel_loop}.rs`. |
| **Jev questions** | `src/jev/questions.rs` (572 L) | `state(view, db, recall)`, `plan(view, db, recall, order) -> Plan`, `final_request(view, db, recall, winners)`, `choice_probs`, `noul_probs`, `Recall`, `Plan::{One, Chunked, Many, Skip}`. | **Moderate.** Good locality for hidden-information filtering and wording, but `Plan` splits multi-call orchestration across `questions.rs` and `JevPilot`. `Plan::Many` (`427–457`) embeds the full `options` array inside every Noul question ($O(N^2)$). | `src/pilot/jev.rs`, `tests/jev_questions.rs`. |
| **Budget & estimate** | `src/jev/{budget,estimate}.rs` | `Budget::{new, can_afford, charge, spent_usd, cap_usd}`, `worst_case_tokens(&JevRequest)`, `BudgetedJev::new(A, Arc<Mutex<Budget>>)`. `estimate::duel_cost_usd(jev_sides)`. | **Shallow-to-moderate.** Single-threaded safe only: `BudgetedJev::ask` (`budget.rs:68–82`) unlocks `Budget` during the network call (TOCTOU race) and returns an untyped `anyhow` string error on cap exhaustion. | `src/main.rs:264–288, 310, 353`, `tests/{jev_client,jev_pilot,duel_loop}.rs`. |
| **Data & Decks** | `src/data/{cards,deck,banlist,meta_decks,strings,sync}.rs` | `CardDb::{open, open_dir, get, system_strings}` (`Send + Sync`); `Deck::{from_ydk, to_ydk, check, check_playable}`; `ScriptDir::{new, has_script, read}` (`Send + Sync`); `Banlist::{parse, limit}`; `meta_decks::{scrape, parse_page}`. | **Deep** for cards/decks/banlist. Two M3 gaps: `ScriptDir::read` (`deck.rs:58–60`) has no in-memory cache (disk I/O on every Lua callback), and `meta_decks.rs` has no loader or **Gauntlet** filter (`main.rs:183–192` reads `meta_decks.jsonl` manually). | `src/main.rs`, `src/engine/`, `src/pilot/`, `src/jev/questions.rs`, `tests/`. |

---

## 2. Where M3 Will Hurt

### 2.1 Parallel Duels: Concurrency & Thread-Safety Audit

Type-level thread-safety of the current stack:
- **Shareable across threads (`Send + Sync`):** `CardDb`, `ScriptDir`, `Banlist`, `Deck`, `GreedyPilot`, `PilotProfile`.
- **Per-Duel movable (`Send`, `!Sync`):** `ThreadedEngine` (owns `mpsc::Sender`), `DuelSession<'a, ThreadedEngine>`, `DuelRecord<File>`, `JevPilot<'a, A>` (only when `A: Send`).
- **Thread-pinned (`!Send + !Sync`):** `EngineDuel<'a>` (raw pointers + `RefCell`), which `ThreadedEngine::spawn_duel` already isolates on its own worker thread. Project Ignis ocgcore v11 allocates a per-`OCG_Duel` C++ `duel` instance and Lua state (`vendor/ygopro-core/ocgapi.cpp:23–60`), so independent `EngineDuel` worker threads run safely in parallel.

**Three concrete parallel-Duel blockers:**

1. **`SharedJev` serializes all Jev HTTP traffic (`src/main.rs:113–123`, `src/jev/mod.rs:33–35`, `src/jev/client.rs:16–18`).**
   Because `JevApi::ask(&mut self, ...)` and `Transport::send(&mut self, ...)` require `&mut self`, `src/main.rs:113` wraps `CliJev` in `Arc<Mutex<CliJev>>` and holds the mutex across the entire blocking HTTP call and 429/529 retry sleeps (`src/jev/client.rs:187`). Running 8–16 parallel **Duels** through this wrapper will serialize every Jev call single-file, collapsing throughput to ~1 RTT at a time and stalling every other **Duel** whenever one call backs off for 4 seconds. `ReqwestTransport` (`reqwest::blocking::Client` + `api_key: String`) does not mutate `self` at all.

2. **Global spend cap has a TOCTOU overshoot race (`src/jev/budget.rs:68–82`).**
   `BudgetedJev::ask` locks `budget`, checks `can_afford(worst)` (`72`), **drops the lock**, performs the HTTP call (`76`), and re-locks to `charge(resp.input_tokens)` (`79`). Across `P` parallel **Duels** sharing one global `Arc<Mutex<Budget>>`, all `P` threads can pass `can_afford` simultaneously and overshoot `cap_usd` by up to `(P - 1) * worst_case_cost`. Furthermore, cap exhaustion returns `bail!("spend cap reached")` (`73`) — an untyped string — so a **Matchup**/**Gauntlet** scheduler cannot distinguish "global cap reached, stop dispatching new **Duels**" from a transient 500 or parse error without string-matching `DuelOutcome::Aborted { reason }`.

3. **Detached hung workers under long-lived batches (`src/engine/threaded.rs:18–20`).**
   `ThreadedEngine` handles single-**Duel** CLI hangs cleanly because `ygo duel` exits with code `2` right after timeout and the OS reaps the hung worker. In a long-lived in-process M3 **Gauntlet** running hundreds of **Duels**, any ocgcore infinite loop leaks a spinning OS thread until the batch process exits. (M2 handoff measured 0 hangs in 32 Meta Deck **Duels** with updated scripts, down from M1's 2% in random play — so in-process threads are the right default because they share `CardDb`, TLS pools, and atomic `Budget`, unlike subprocesses which would force re-loading SQLite per **Duel** and slicing `--cap` across processes. Still, `ThreadedEngine` should track detached-worker count so a batch runner can detect leaked workers instead of silently degrading.) Also, `EngineDuel::new` (`src/engine/ffi_duel.rs:110–115`) re-runs `deck.check_playable` (filesystem `stat` per card) and `ScriptDir::read` (`src/data/deck.rs:58–60`) re-reads `.lua` files from disk on every **Duel**.

### 2.2 Aggregating Results & Card Stats

1. **Write-only `DuelRecord` (`src/duel/mod.rs:18–31`, `src/duel/record.rs`).**
   `DuelOutcome` and `DuelResult` derive `Serialize` only, not `Deserialize`, and `DuelRecord` has no reader. Any M3 resumable batch runner or post-hoc analyzer (and M6 gameplay-notes extractor) would have to re-parse raw `serde_json::Value` lines outside `record.rs`, breaking schema locality.
2. **Card stats (`win rate when drawn`, `dead-card rate`) have no data source today.**
   `DuelSession::Track` (`src/duel/session.rs:78–103`) ignores `MSG_DRAW` and card-play messages (`MSG_SUMMONING`, `MSG_SPSUMMONING`, `MSG_SET`, `MSG_CHAINING`, `MSG_MOVE`). `DuelRecord::log_decision` (`src/duel/record.rs:105–120`) logs only formatted option label strings, never `CardId`s or hands. A dead card — one drawn into hand and never playable — **never appears in any `Decision` option at all**, so card stats cannot be computed from today's **Duel Record** or `DuelResult`.

### 2.3 Teacher Log Seam (M3 Task 1)

M3 Task 1 (`docs/superpowers/plans/2026-12-15-m3-matchups-and-gauntlet.md:21–49`) needs:
- One exchange line per Jev decision containing **both** Pilot-level context (`seed`, `player`, `turn`, `phase`, `kind`, `prompt`, `options`, `order`, `recall`, `forgot`, `plan`, final `picks`, final `effect`) **and** exact wire-level calls (`{"model", "state", "questions"}`, full `answers`, `input_tokens`).
- One `{"duel_end": <DuelResult>}` line appended when the **Duel** ends (including Aborted **Duels**), without touching the **Duel Record**.

Three friction points in the current design and Task 1 draft:
1. **A `JevApi` wrapper is the wrong seam:** it sees one `JevRequest` at a time and knows neither the Pilot context (`turn`, `phase`, `order`, `recall`, `forgot`, `picks`, `effect`) nor that two calls belong to one `Chunked` exchange.
2. **Task 1's `JevPilot::with_teacher_log(Box<dyn Write>)` breaks `duel_end` ownership and `Send`:** `src/main.rs:305–350` erases `JevPilot` behind `Box<dyn Pilot + '_>`. Once `JevPilot` owns the `File`, the caller cannot write `{"duel_end": result}` without dropping the Pilot and reopening the file in append mode (losing the end-once guarantee `DuelRecord` just established), and `Box<dyn Write>` makes `JevPilot` `!Send` for parallel M3 **Duels**.
3. **Wire body duplication:** `JevRequest` does not carry `model`; `HttpJev::ask` injects `"model": MODEL` at `src/jev/client.rs:171–175`, so `JevPilot`/Teacher Log must share one helper or risk drifting from what was actually sent.

### 2.4 `Plan::Many` 48k-Token Explosion & Leaky `questions.rs` / `JevPilot` Split

- In `src/jev/questions.rs:427–457`, `Plan::Many` creates one Noul question per option and embeds the entire `options` array (`"options": options`, line `448`) inside **every** Noul question. On a 48-option selection, that emits `48 × 48 = 2,304` option labels in a single request (48,596 tokens, near Jev's 64k limit).
- `fits_limits` (`382–407`) only knows how to drop `Recall` (which does not shrink `questions`) before giving up with `Plan::Skip`.
- Because `Plan::{One, Chunked, Many, Skip}` is exposed across the seam to `JevPilot` (`src/pilot/jev.rs:269–329`), fixing `Plan::Many` (e.g., compacting Noul instructions or batching Noul questions across multiple calls) will ripple across `questions.rs`, `pilot/jev.rs`, **and** Task 1's **Teacher Log** unless multi-call plan execution is localized behind one interface first.

### 2.5 `src/main.rs` Growth

`src/main.rs` is already 386 lines for `data` + single `duel`. Adding `--teacher-log`, `ygo matchup`, `ygo gauntlet`, TOML run configs, adaptive stopping, seat swapping, parallel workers, and **Build Score** / **Forgiveness** reporting directly into `main.rs` will duplicate environment loading, legality checks, Pilot construction, and spend reporting across subcommands while keeping orchestration untestable outside slow binary CLI tests.

---

## 3. Deepening Candidates (Ranked by Value for M3)

### Candidate 1 (Rank 1): Concurrent `JevApi` (`&self` + `Send + Sync`) & Reserve-and-Settle `SharedBudget`

- **Problem:** `JevApi::ask(&mut self, ...)` (`src/jev/mod.rs:34`) and `Transport::send(&mut self, ...)` (`src/jev/client.rs:17`) force `SharedJev(Arc<Mutex<CliJev>>)` (`src/main.rs:113–123`), serializing all Jev HTTP calls across threads. Simultaneously, `BudgetedJev::ask` (`src/jev/budget.rs:68–82`) releases the mutex between `can_afford(worst)` and `charge(actual)`, creating a TOCTOU spend-cap overshoot race under parallel **Duels**, and returns an untyped string error (`73`).
- **Dependency category:** True external (TypeSafe Jev endpoint). `JevApi` is already a real seam (3 adapters: `HttpJev`, `FakeJev`, `BudgetedJev`).
- **Proposed module & interface** (`src/jev/{mod,client,budget,fake}.rs`):
  ```rust
  // src/jev/mod.rs
  pub trait JevApi: Send + Sync {
      fn ask(&self, req: &JevRequest) -> Result<JevResponse>;
  }
  impl<A: JevApi + ?Sized> JevApi for Arc<A> {
      fn ask(&self, req: &JevRequest) -> Result<JevResponse> { (**self).ask(req) }
  }

  // src/jev/client.rs
  pub trait Transport: Send + Sync {
      fn send(&self, body: &Value) -> Result<(u16, Option<u64>, String)>;
  }
  impl<T: Transport> HttpJev<T> {
      /// Single source of truth for the exact JSON payload sent over HTTP.
      pub fn wire_body(req: &JevRequest) -> Value;
  }

  // src/jev/budget.rs
  #[derive(Debug, Clone, Copy)]
  pub struct SpendCapReached { pub spent_usd: f64, pub reserved_usd: f64, pub cap_usd: f64 }
  impl std::error::Error for SpendCapReached {}

  #[derive(Debug, Clone, Copy)]
  pub struct BudgetSnapshot { pub cap_usd: f64, pub spent_usd: f64, pub reserved_usd: f64, pub tokens: u64 }

  #[derive(Clone)]
  pub struct SharedBudget { /* Arc<Mutex<BudgetInner>> */ }
  impl SharedBudget {
      pub fn new(cap_usd: f64) -> Self;
      pub fn reserve(&self, worst_tokens: u64) -> Result<Reservation, SpendCapReached>;
      pub fn snapshot(&self) -> BudgetSnapshot;
  }
  /// RAII guard: `commit(actual_tokens)` settles; `Drop` without commit releases reservation.
  pub struct Reservation { /* ... */ }
  impl Reservation {
      pub fn commit(self, actual_tokens: u64);
  }
  ```
  - `BudgetedJev<A>` holds `(A, SharedBudget)`, reserves `worst_case_tokens(req)` atomically before `self.inner.ask(req)`, commits `resp.input_tokens` on `Ok`, and auto-releases via `Drop` on `Err`/panic.
  - `FakeJev` moves `cursor` + `requests` behind an internal `Mutex`, becoming `Send + Sync`.
  - Remove unused `_api_key` field on `HttpJev` (`src/jev/client.rs:124`) and delete `SharedJev` from `src/main.rs:113–123`.
- **What gets hidden:** Mutex locking, in-flight spend reservation and rollback on network error/panic, concurrent HTTP connection pooling inside `ReqwestTransport`, and wire-envelope formatting (`wire_body`).
- **Deletion test:** Deleting `SharedBudget` and `JevApi: Send + Sync` forces every parallel caller (**Matchup**, **Gauntlet**, two-sided Jev **Duel**, M4 Jev builder) to reimplement locking and reservation accounting or silently break the spend cap / serialize requests. Deleting `SharedJev` in `main.rs` makes complexity vanish — it was a pass-through working around `&mut self`.
- **How tests change (replace, don't layer):**
  - Update `tests/jev_client.rs` transport closures to `Fn` (with `Mutex<VecDeque<_>>` in the 3 retry tests) and replace `Arc<Mutex<Budget>>` with `SharedBudget`.
  - Add two tests at the `BudgetedJev` interface: (1) N concurrent threads against a barrier-synchronized `FakeJev` proving calls execute concurrently AND `spent + reserved` never exceeds `cap_usd`; (2) a failing `FakeJev` call releasing its reservation so a later call succeeds.
- **Comes before:** **M3 Parallel Duels / Matchups** (and `HttpJev::wire_body` helps **Task 1 Teacher Log** immediately).

---

### Candidate 2 (Rank 2): Deepen `jev::questions::query_decision` + End-Once `TeacherLog`

- **Problem:** Multi-call Jev execution is split across `src/jev/questions.rs:417–521` and `src/pilot/jev.rs:269–329`: `JevPilot::decide` drives `Plan::Chunked`'s two-round tournament, peeks into `first.state.get("your_graveyard")` (`src/pilot/jev.rs:309–313`) to reconstruct `effective_recall`, and recomputes `MAX_CHOICE_OPTIONS - usize::from(optional)` (`318`). Meanwhile, two changes hit this seam now: (1) fixing the 48k-token `Plan::Many` bug (`src/jev/questions.rs:427–457`), which may add multi-call Noul batching, and (2) Task 1's **Teacher Log**, where `JevPilot::with_teacher_log(Box<dyn Write>)` would make `JevPilot` `!Send` and force callers to reopen files to append `{"duel_end": ...}` because `main.rs` boxes Pilots as `Box<dyn Pilot>`.
- **Dependency category:** In-process orchestration over the existing `JevApi` seam + local-substitutable `W: Write` (`File` / `Vec<u8>`). No new custom trait needed for Teacher Log (`"one adapter = hypothetical seam, two = real"` — `Write` is already the seam).
- **Proposed module & interface** (`src/jev/questions.rs` + `src/pilot/teacher.rs`):
  ```rust
  // src/jev/questions.rs
  #[derive(Debug, Clone)]
  pub struct JevCallRecord {
      pub request: JevRequest,
      pub response: JevResponse,
  }

  pub enum ScoredOptions {
      /// Probabilities aligned to `order`, plus optional trailing Do Nothing entry.
      Choice { probs: Vec<f64>, optional: bool },
      /// Independent selection probabilities aligned to engine option indices `0..n`.
      Multi { probs: Vec<f64> },
      Skipped,
  }

  pub struct QueryResult {
      pub scored: ScoredOptions,
      pub plan: &'static str,       // "one" | "chunked" | "many" | "skip"
      pub calls: Vec<JevCallRecord>,
      pub total_tokens: u64,
  }

  /// Plans, executes (0, 1, or N calls), parses probabilities, and records every exchange.
  pub fn query_decision(
      api: &dyn JevApi,
      view: &DecisionView<'_>,
      db: &CardDb,
      recall: Recall,
      order: &[usize],
  ) -> Result<QueryResult>;
  ```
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
  #[derive(Clone)]
  pub struct TeacherSink { /* lightweight Send handle writing exchange lines */ }

  impl<W: Write + Send + 'static> TeacherLog<W> {
      pub fn start(writer: W, seed: u64, model: &str) -> Self;
      pub fn sink(&self) -> TeacherSink;
      /// Writes the single `{"duel_end": result}` line, flushes, and returns `W`.
      /// Drop writes an aborted fallback if unfinished.
      pub fn finish(self, result: &DuelResult) -> io::Result<W>;
  }

  // On JevPilot:
  impl<'a, A: JevApi> JevPilot<'a, A> {
      pub fn with_teacher_sink(self, sink: TeacherSink) -> Self;
  }
  ```
- **What gets hidden:**
  - All multi-call planning (`One`, `Chunked`, `Many`, and any future Noul batching / option compaction for the 48k-token fix), `effective_recall` tracking, size-guard retries, and `choice_probs`/`noul_probs` extraction stay inside `questions.rs`. `JevPilot` becomes purely: roll `Recall` & `order` → `query_decision(...)` → apply **Pilot Profile** (`temperature`, `error_rate`, fallback) → emit `TeacherExchange` (if sink present) + `Choice`.
  - `TeacherLog` hides exchange JSONL formatting, `wire_body` `"model"` wrapping, `LineWriter` buffering, and end-once `duel_end` guarantees without touching `DuelRecord` or reopening files. `JevPilot` stays `Send`.
- **Deletion test:** Delete `query_decision` → `JevPilot` must re-own multi-call plans, recall sniffing, and `calls` collection, breaking whenever `Plan::Many` is reworked. Delete `TeacherLog` → `main.rs` and M3 batch runners each duplicate file reopening, `duel_end` appending, and schema serialization.
- **How tests change:**
  - `tests/jev_questions.rs`: keep hidden-information `state()` tests; replace `Plan::Chunked` + `final_request` glue tests with direct `query_decision(&fake, ...)` tests asserting `ScoredOptions` and `calls.len()`. When the 48k-token `Plan::Many` fix lands, `tests/jev_pilot.rs` needs zero structural edits.
  - `tests/teacher_log.rs` (Task 1): tests `JevPilot::with_teacher_sink` + `TeacherLog::start(Vec::new(), ...)` + `ScriptedEngine` + `FakeJev` fully in-memory, verifying `calls[i].request` equals captured `HttpJev::wire_body`, full probabilities, `Skip`/forced silence, and single `duel_end` on abort.
- **Comes before:** **M3 Task 1 (Teacher Log)** and the **48k-token `Plan::Many` fix**.

---

### Candidate 3 (Rank 3): Card Telemetry in `DuelSession` + Readable `DuelRecord`

- **Problem:** M3 requires card stats (`win rate when drawn`, `dead-card rate`) and **Matchup**/**Gauntlet** aggregation, but: (1) `DuelSession::Track` (`src/duel/session.rs:56–105`) discards `MSG_DRAW` and card-play messages, so dead cards never appear in any decision option or log; (2) `DuelOutcome` and `DuelResult` (`src/duel/mod.rs:18–31`) only derive `Serialize` (no `Deserialize`); and (3) `DuelRecord` (`src/duel/record.rs`) has no reader.
- **Dependency category:** In-process (raw message decoding already inside `DuelSession` + JSONL deserialization inside `DuelRecord`). Zero new adapters.
- **Proposed module & interface** (`src/duel/{session,record,mod}.rs`):
  ```rust
  // src/duel/mod.rs
  #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
  pub struct PlayerCardEvents {
      /// Distinct CardIds drawn into hand (opening hand + draws via MSG_DRAW).
      pub drawn: BTreeSet<CardId>,
      /// Distinct CardIds played from hand (summoned, special-summoned, set, or activated).
      pub played_from_hand: BTreeSet<CardId>,
  }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub enum DuelOutcome { /* unchanged variants, now also Deserialize */ }

  #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
  pub struct DuelResult {
      pub outcome: DuelOutcome,
      pub turns: u32,
      pub decisions: u32,
      #[serde(default, skip_serializing_if = "Option::is_none")]
      pub card_events: Option<[PlayerCardEvents; 2]>,
  }

  // src/duel/session.rs
  impl<'a, E: DuelEngine> DuelSession<'a, E> {
      pub fn card_events(&self) -> &[PlayerCardEvents; 2];
  }

  // src/duel/record.rs
  pub struct LoggedDuel {
      pub run: Option<RunMeta>, // RunMeta & DuelStart derive Serialize + Deserialize
      pub start: DuelStart,
      pub decisions: Vec<LoggedDecision>,
      pub end: DuelResult,
  }
  pub fn read_record(reader: impl BufRead) -> Result<LoggedDuel>;
  ```
- **What gets hidden:**
  - Binary parsing of `MSG_DRAW` and hand-to-field/chain card-play messages via `Reader` inside `DuelSession` (same loop that already updates LP/turn/phase).
  - Exact card-stats primitives (`drawn` vs `played_from_hand` ⇒ dead = `drawn \ played_from_hand`, per `CardId`, immune to label formatting).
  - Backwards-compatible JSONL deserialization in `record.rs` (M1/M2 logs without `card_events` still read cleanly via `#[serde(default)]`).
- **Deletion test:** Delete `card_events` from `DuelSession` → M3 card stats either duplicates `DuelSession`'s raw message loop or misses dead cards completely. Delete `read_record` → M3 resumable batches and M6 report generation each write their own untyped JSONL parsers that drift from `DuelRecord`.
- **How tests change:**
  - `tests/duel_session.rs`: add offline `ScriptedEngine` tests sending `MSG_DRAW` and card-play messages, asserting `session.card_events()`.
  - `tests/duel_record.rs`: add a write-then-`read_record` round-trip test and a backwards-compatibility test parsing an M2-shaped `duel_end` without `card_events`.
  - `tests/duel_loop.rs`: assert opening hand (`drawn.len() == 5` per side) on the ignored real-engine vanilla smoke test.
- **Comes before:** **M3 Card Stats & Matchup/Gauntlet Aggregation** (explicitly **after** Task 1 so Task 1 keeps the Duel Record schema unchanged).

---

### Candidate 4 (Rank 4): Extract `DuelEnv` & `run_configured_duel` (with Script Caching) out of `src/main.rs`

- **Problem:** `src/main.rs:221–362` embeds 142 lines of reusable domain orchestration (loading `CardDb`/`ScriptDir`/`Banlist`, checking deck legality, deriving side seeds, deduplicating/collecting `known` cards — duplicated with `src/duel/mod.rs:160–164` — constructing Pilots, spawning `ThreadedEngine`, and invoking `play_duel_with_engine`). M3 adds `ygo matchup` and `ygo gauntlet`, which cannot reuse code trapped in `src/main.rs`. Additionally, `ScriptDir::read` (`src/data/deck.rs:58–60`) hits disk on every Lua callback across parallel **Duels**, and `EngineDuel::new` (`src/engine/ffi_duel.rs:110–115`) re-runs `check_playable` on every **Duel** start.
- **Dependency category:** Local-substitutable (`CardDb`/`ScriptDir` from temp dirs; `DuelRecord<Vec<u8>>` in memory; `Arc<dyn JevApi>` injected).
- **Proposed module & interface** (`src/duel/runner.rs`, plus internal cache in `src/data/deck.rs::ScriptDir`):
  ```rust
  #[derive(Clone)]
  pub struct DuelEnv {
      pub db: Arc<CardDb>,
      pub scripts: Arc<ScriptDir>, // internally caches read script bytes via RwLock<HashMap<..>>
      pub banlist: Option<Arc<Banlist>>,
  }
  impl DuelEnv {
      pub fn open(data_dir: &Path, scripts_dir: &Path, load_banlist: bool) -> Result<Self>;
      pub fn check_deck(&self, deck: &Deck) -> Vec<DeckProblem>;
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub enum PilotKind { Greedy, Jev }

  pub struct JevContext {
      pub api: Arc<dyn JevApi>, // BudgetedJev wrapping HttpJev or FakeJev
      pub budget: SharedBudget,
      pub model: String,
  }

  pub struct DuelSpec<'a> {
      pub decks: [&'a Deck; 2],
      pub pilots: [PilotKind; 2],
      pub profile: &'a PilotProfile,
      pub seed: u64,
      pub timeout: Duration,
  }

  pub fn run_configured_duel<W: Write>(
      env: &DuelEnv,
      spec: &DuelSpec<'_>,
      jev: Option<&JevContext>,
      record: DuelRecord<W>,
      teacher_sinks: [Option<TeacherSink>; 2],
  ) -> Result<(DuelResult, W)>;
  ```
- **What gets hidden:** Data-directory layout (`cards.cdb`, `cdb/`, `strings.conf`, `constant.lua`, `lflist/0TCG.lflist.conf`), in-memory Lua script caching inside `ScriptDir`, deduplicated `known: Vec<CardId>` construction, deterministic per-side Pilot seed derivation, and concrete Pilot construction without `Box<dyn Pilot>` erasure. `src/main.rs` shrinks to thin CLI parsing + stdout formatting.
- **Deletion test:** Delete `DuelEnv` + `run_configured_duel` → `ygo duel`, `ygo matchup`, `ygo gauntlet` (and later M4/M6 search) all copy-paste environment setup, side-seed derivation, `known` collection, and `ThreadedEngine::spawn_duel` calls.
- **How tests change:**
  - `tests/cli.rs` stays lean (flags, exit codes, stdout, `YGO_FAKE_JEV` end-to-end).
  - Add in-process library tests exercising `DuelEnv` + `run_configured_duel` across parallel threads sharing one `DuelEnv` and `JevContext` (`FakeJev`).
- **Comes before:** **M3 Matchups & Parallel Duels** (can land right after Task 1, or before Task 1 if you want `ygo duel --teacher-log` wired through it immediately).

---

### Candidate 5 (Rank 5): `MetaDeck` Loader & `Gauntlet` Builder (`src/data/`)

- **Problem:** `src/data/meta_decks.rs` only scrapes and writes `meta_decks.jsonl`. Reading it is open-coded in `src/main.rs:183–201` (`export_meta`), and nothing filters **Meta Decks** for current **Format** legality/playability or assembles a **Gauntlet** with player add/remove overrides.
- **Dependency category:** In-process (`build_gauntlet` operates on `&[MetaDeck]` and `&DuelEnv`); `load_meta_decks` is local-substitutable (temp file). No new trait/seam.
- **Proposed module & interface** (`src/data/meta_decks.rs` + `src/data/gauntlet.rs`):
  ```rust
  // src/data/meta_decks.rs
  pub fn load_meta_decks(data_dir: &Path) -> Result<Vec<MetaDeck>>;

  // src/data/gauntlet.rs
  pub struct GauntletEntry {
      pub name: String,
      pub deck: Deck,
      pub source: GauntletSource, // MetaDeck(u64) | CustomFile(PathBuf)
  }
  pub struct GauntletSpec {
      pub max_decks: usize,
      pub since: Option<NaiveDate>,
      pub include: Vec<PathBuf>,
      pub exclude: Vec<String>,
  }
  pub fn build_gauntlet(
      meta: &[MetaDeck],
      env: &DuelEnv,
      spec: &GauntletSpec,
  ) -> Result<Vec<GauntletEntry>>;
  ```
- **What gets hidden:** Streaming `meta_decks.jsonl` parsing, **Format** legality + engine playability filtering (M2 handoff noted ~8–20% of scraped decks are unplayable), recency/archetype selection, and custom `.ydk` include/exclude overrides.
- **Deletion test:** Delete `load_meta_decks` + `build_gauntlet` → `export-meta`, `ygo gauntlet`, and M4/M6 deck search all duplicate JSONL parsing and legality/playability filtering.
- **How tests change:** Add pure in-memory unit tests for `build_gauntlet` (filtering illegal/unplayable **Meta Decks**, recency ordering, include/exclude overrides) using a temp `DuelEnv`; simplify `main.rs::export_meta`.
- **Comes before:** **M3 Gauntlet, Build Score & Forgiveness**.

---

## 4. Fine As They Are (Do Not Churn)

- **ADR 0001 & `EngineDuel` (`src/engine/ffi_duel.rs`, `ocg-sys`):** All `unsafe` is confined to one file with `catch_unwind` callbacks and clean `Drop` ordering; `#![deny(unsafe_code)]` holds everywhere else. Do not touch.
- **`DuelEngine` seam, `ThreadedEngine`, and `ScriptedEngine` (`src/engine/{mod,threaded,scripted}.rs`):** Settled in the M2 refactor. Clean 4-method seam with 3 real adapters. (At most add an atomic counter for detached timed-out workers if M3 batch monitoring wants it; do not redesign the seam.)
- **`DuelSession` pull state machine (`src/duel/session.rs`):** Linear `next() -> Step::Pending` with consuming `Pending::answer(self, picks)` is deep, enforces single-answer at compile time, and fits M7 PyO3 RL stepping. Only extend internally with `PlayerCardEvents` (Candidate 3).
- **`DuelRecord` typestate writer (`src/duel/record.rs`) & forced-Decision skip (`src/duel/mod.rs`):** Single-writer, zero-lock end-once guarantee works cleanly. Keep **Teacher Log** in its own file; do not introduce a `RecordSink` trait (`W: Write` already gives `File` and `Vec<u8>` — one adapter = hypothetical seam).
- **`Pilot` trait, `GreedyPilot`, and `PilotProfile` (`src/pilot/{mod,greedy,profile}.rs`):** Small 2-method real seam; `GreedyPilot` is fast, stateless, and `Send + Sync`; `PilotProfile` is a clean value type (just add `Serialize`/`Deserialize` if TOML config needs it).
- **Engine & data leaf modules (`src/engine/{decision,board,labels,reader}.rs`, `src/data/{cards,banlist,strings,sync}.rs`):** Already deep and well-tested. Leave `decision.rs`'s internal split (`is_declarable`) and `Card::base_id()`'s alias rule (M1 handoff, needed before M4 builders) out of M3 scope.
