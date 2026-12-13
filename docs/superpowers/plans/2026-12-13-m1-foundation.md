# Milestone 1: Foundation Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** From the CLI, sync card data, scrape Meta Decks, and play one complete, logged Duel between two real decks in ocgcore with the greedy Pilot.

**Architecture:** A Cargo workspace. `ocg-sys` compiles the vendored ocgcore (C++17) and its bundled Lua (compiled as C++) and exposes raw bindings. The `yugioh-algo` crate holds safe layers: `data` (cards, banlist, decks, scraper), `engine` (safe Duel wrapper, message framing, decision parsing/response encoding), `pilot` (the `Pilot` trait and greedy Pilot), `duel` (the loop and JSONL log), and a `ygo` binary.

**Tech Stack:** Rust stable (2021 edition), `cc` + `bindgen` (ocg-sys), `rusqlite` (bundled), `reqwest` (blocking, rustls), `serde`/`serde_json`, `clap` (derive), `anyhow`/`thiserror`, `rand_chacha`.

**Spec:** `docs/superpowers/specs/2026-12-13-yugioh-algo-design.md` (Milestone 1). Vocabulary: `GLOSSARY.md`. Engine choice: `docs/adr/0001-wrap-ygopro-core-instead-of-own-engine.md`.

## Global Constraints

- Engine: `edo9300/ygopro-core` (Project Ignis ocgcore), API v11.0 (`OCG_VERSION_MAJOR 11`, `OCG_VERSION_MINOR 0`). Project is AGPL-3.0-or-later.
- Duel options: `flags = DUEL_MODE_MR5`, both teams `startingLP 8000`, `startingDrawCount 5`, `drawCountPerTurn 1`; seed is four `u64` from the run seed.
- Format: TCG, current banlist from Project Ignis `0TCG.lflist.conf`. Main 40–60, extra 0–15, at most 3 copies per id (aliases count as the same card), banlist limits 0/1/2.
- Card data from Project Ignis `cards.cdb`; scripts from Project Ignis CardScripts (root dir and `official/`).
- `unsafe` lives only in `ocg-sys` and `src/engine/ffi_duel.rs`.
- Scraper: at most 1 request per second, a descriptive non-personal User-Agent (`yugioh-algo/0.1`), cache raw pages on disk, never refetch a cached offset unless `--refresh`.
- Data lives under `data/` (gitignored): `data/cards.cdb`, `data/lflist/0TCG.lflist.conf`, `data/meta_decks.jsonl`, `data/raw/`. Logs under `runs/` (gitignored).
- Language in code, logs and CLI text follows `GLOSSARY.md` (Duel, Pilot, Meta Deck, Build...).

## Review Focus

- A `.ydk` or Meta Deck containing an id missing from `cards.cdb` → load error naming the id, never a panic or a silent drop. (Task 3)
- A card with no script → Duel creation fails with an error naming the card, not an engine hang. (Task 5)
- Engine keeps answering `MSG_RETRY` to the Pilot's response → after 3 retries in a row the Duel ends as `Aborted { reason }` and is logged. (Task 7)
- A Duel that never ends (loop, stalemate) → hard cap of 5,000 decisions, ends as `Aborted`. (Task 7)
- Scraper interrupted midway or the endpoint returns an empty page / non-JSON → resumable from cache, stops cleanly at the first empty page, reports the bad page instead of crashing. (Task 4)

---

### Task 1: Workspace and ocg-sys

**Files:**
- Create: `Cargo.toml` (workspace), `.gitignore`, `LICENSE` (AGPL-3.0 text), `ocg-sys/Cargo.toml`, `ocg-sys/build.rs`, `ocg-sys/src/lib.rs`, `ocg-sys/wrapper.h`
- Submodules: `vendor/ygopro-core` (https://github.com/edo9300/ygopro-core, recursive: it has `lua/src`), `vendor/CardScripts` (https://github.com/ProjectIgnis/CardScripts)
- Test: `ocg-sys/tests/version.rs`

**Interfaces:**
- Produces: raw bindgen items `OCG_GetVersion`, `OCG_CreateDuel`, `OCG_DestroyDuel`, `OCG_DuelNewCard`, `OCG_StartDuel`, `OCG_DuelProcess`, `OCG_DuelGetMessage`, `OCG_DuelSetResponse`, `OCG_LoadScript`, `OCG_DuelQueryField`, `OCG_DuelQueryLocation`, structs `OCG_DuelOptions`, `OCG_CardData`, `OCG_NewCardInfo`, `OCG_Player`, and all `#define`s from `ocgapi_constants.h` (bindgen-generated `pub const`s).

- [ ] **Step 1:** `git init`, add the two submodules (`git submodule update --init --recursive`), write `.gitignore` (`target/`, `data/`, `runs/`).
- [ ] **Step 2: Write the failing test** `ocg-sys/tests/version.rs::reports_api_11_0`: calls `OCG_GetVersion(&mut major, &mut minor)` and asserts `(major, minor) == (11, 0)`.
- [ ] **Step 3:** Run `cargo test -p ocg-sys`. Expected: FAIL (crate does not build).
- [ ] **Step 4: Implement `ocg-sys/build.rs`.** Compile Lua as C++ the way `vendor/ygopro-core/lua/meson.build` does: each `lua/src/*.c` file listed there (not `lua.c`/`luac.c`) is compiled as C++ with `luaconf-customize.h` force-included (`-x c++ -include <path>/lua/luaconf-customize.h`). Then compile the 16 `.cpp` files listed in `vendor/ygopro-core/meson.build` with `-std=c++17 -fno-rtti`, include dirs `vendor/ygopro-core` and `vendor/ygopro-core/lua/src`. Link statically, plus `stdc++`. Run `bindgen` on `wrapper.h` (includes `ocgapi.h` and `ocgapi_constants.h`), allowlisting `OCG_.*`, `MSG_.*`, `DUEL_.*`, `LOCATION_.*`, `POS_.*`, `TYPE_.*`, `QUERY_.*`.
- [ ] **Step 5:** Run `cargo test -p ocg-sys`. Expected: PASS.
- [ ] **Step 6: Commit** `feat: vendor ocgcore and build ocg-sys`.

### Task 2: Card database and banlist

**Files:**
- Create: `Cargo.toml` for crate `yugioh-algo` (lib + bin `ygo`), `src/lib.rs`, `src/data/mod.rs`, `src/data/cards.rs`, `src/data/banlist.rs`, `src/data/sync.rs`
- Test: `tests/cards.rs`, `tests/banlist.rs`, fixtures `tests/fixtures/mini.cdb` (built by the test helper from SQL, see Step 1) and `tests/fixtures/mini.lflist.conf`

**Interfaces:**
- Produces:
  - `pub struct CardId(pub u32)`
  - `pub struct Card { id: CardId, alias: Option<CardId>, setcodes: Vec<u16>, kind: u32 /* ocgcore TYPE_ bits */, level: u32, lscale: u32, rscale: u32, attribute: u32, race: u64, attack: i32, defense: i32, link_marker: u32, name: String, text: String }` with `fn is_extra_deck(&self) -> bool` (Fusion/Synchro/Xyz/Link bits) and `fn base_id(&self) -> CardId` (alias if set, else id).
  - `pub struct CardDb` with `fn open(path: &Path) -> Result<CardDb>` (loads everything into memory), `fn get(&self, id: CardId) -> Option<&Card>`, `fn len(&self) -> usize`.
  - `pub struct Banlist { name: String, limits: HashMap<CardId, u8> }` with `fn parse(text: &str) -> Result<Banlist>` and `fn limit(&self, id: CardId) -> u8` (3 when unlisted).
  - `pub fn sync(data_dir: &Path) -> Result<()>` downloads `cards.cdb` from `https://github.com/ProjectIgnis/BabelCDB/raw/master/cards.cdb` and `0TCG.lflist.conf` from `https://raw.githubusercontent.com/ProjectIgnis/LFLists/master/0TCG.lflist.conf`, atomically (temp file + rename).

`cards.cdb` schema: table `datas(id, ot, alias, setcode, type, atk, def, level, race, attribute, category)` and `texts(id, name, desc, str1..str16)`. `setcode` packs up to four `u16` values into one `i64` (low 16 bits first, 0 = none). `level` packs: low 8 bits = level/rank/link rating, bits 16–23 = right scale, bits 24–31 = left scale. For Link monsters `def` holds the link markers and the defense is 0. lflist format: a `!<name>` line names the list, then `<id> <limit> --comment` lines; `#` lines are comments; the file's first `!` list is the current one.

- [ ] **Step 1: Write the failing tests.** `tests/cards.rs::decodes_packed_fields`: a test helper creates `mini.cdb` in a temp dir with two rows (a Link monster with `def = 0x0A` and a Pendulum with `level = (8<<24)|(8<<16)|4` and `setcode = 0x0002_0001`); assert `card.link_marker == 0x0A && card.defense == 0`, `(lscale, rscale, level) == (8, 8, 4)`, `setcodes == vec![1, 2]`. `tests/cards.rs::alias_resolves_base_id`. `tests/banlist.rs::parses_limits_and_defaults_to_3`: fixture with `!2026.10 TCG`, `21044178 0 --Abyss Dweller`, `#Limited`, `14558127 1 --x`; assert `name == "2026.10 TCG"`, limits 0, 1, and 3 for an unlisted id.
- [ ] **Step 2:** Run `cargo test --test cards --test banlist`. Expected: FAIL (module missing).
- [ ] **Step 3:** Implement `CardDb::open`, `Banlist::parse` and `sync` as specified.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat: card database, banlist and data sync`.

### Task 3: Decks, .ydk files and legality

**Files:**
- Create: `src/data/deck.rs`
- Test: `tests/deck.rs`

**Interfaces:**
- Consumes: `CardDb`, `Card::is_extra_deck`, `Card::base_id`, `Banlist::limit` (Task 2).
- Produces:
  - `pub struct Deck { main: Vec<CardId>, extra: Vec<CardId>, side: Vec<CardId> }`
  - `fn Deck::from_ydk(text: &str) -> Result<Deck>` (`#main`, `#extra`, `!side` sections; `#created by` and blank lines ignored)
  - `fn Deck::to_ydk(&self) -> String`
  - `fn Deck::check(&self, db: &CardDb, banlist: &Banlist, scripts: &ScriptDir) -> Vec<DeckProblem>` (empty = legal)
  - `pub enum DeckProblem { UnknownCard(CardId), NoScript(CardId), MainSize(usize), ExtraSize(usize), WrongSection(CardId), TooManyCopies { id: CardId, count: usize, limit: u8 } }`
  - `pub struct ScriptDir { root: PathBuf }` with `fn has_script(&self, id: CardId) -> bool` (looks for `c<id>.lua` in `root/official/`) and `fn read(&self, name: &str) -> Option<Vec<u8>>` (looks in `root/` then `root/official/`).

- [ ] **Step 1: Write the failing tests.** `ydk_round_trip`; `rejects_unknown_id` (expects `UnknownCard`); `counts_alias_as_same_card` (2 copies of an id + 2 of its alias → `TooManyCopies { count: 4, limit: 3 }`); `extra_deck_monster_in_main_is_wrong_section`; `main_size_39_and_61_rejected`; `forbidden_card_rejected` (limit 0, 1 copy); `missing_script_reported` (temp `ScriptDir` without the file).
- [ ] **Step 2:** Run `cargo test --test deck`. Expected: FAIL.
- [ ] **Step 3:** Implement. Copy counting groups main + extra + side by `base_id`.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat: decks, ydk parsing and TCG legality`.

### Task 4: Meta Deck scraper

**Files:**
- Create: `src/data/meta_decks.rs`
- Test: `tests/meta_decks.rs`, fixture `tests/fixtures/getDecks_page.json` (two real records saved from the endpoint, trimmed)

**Interfaces:**
- Consumes: `Deck`, `CardId` (Task 3).
- Produces:
  - `pub struct MetaDeck { deck_num: u64, name: String, tournament: Option<String>, placement: Option<String>, player_count: Option<u32>, date: Option<NaiveDate>, deck: Deck }`
  - `fn parse_page(json: &str) -> Result<Vec<MetaDeck>>`: the page is a JSON array of records. `main_deck`/`extra_deck`/`side_deck` are JSON *strings* holding arrays of id strings. Structured fields: `deckNum`, `deck_name`, `tournamentName`, `tournamentPlacement` (e.g. "Winner", "Runner-Up", "Top 4"), `tournamentPlayerCount`. `submit_date` is relative text ("1 week ago"), so `date` comes from the `<p>Tournament: … – December 5th 2026</p>` line in `deck_description` (month name, day with ordinal suffix, year); `None` if absent.
  - `fn scrape(data_dir: &Path, refresh: bool) -> Result<ScrapeReport>`: walks `https://ygoprodeck.com/api/decks/getDecks.php?format=Tournament%20Meta%20Decks&offset=N`, advancing `offset` by the number of records the page returned (the endpoint returned 20 per page in testing and ignores `limit`), raw page cached as `data/raw/meta_decks_<offset>.json`, stops at the first empty array, writes `data/meta_decks.jsonl` (one `MetaDeck` per line, deduped by `deck_num`).
  - `pub struct ScrapeReport { pages: usize, decks: usize, bad_pages: Vec<(usize, String)> }`

- [ ] **Step 1: Write the failing tests.** `parses_fixture_page` (2 decks; the first has `deck_num == 749238`, `tournament == Some("Asuncion WCQ Regional")`, `placement == Some("Winner")`, `player_count == Some(47)`, `date == 2026-12-05`, 41 main, 15 extra); `empty_array_page_yields_no_decks`; `non_json_page_is_error`.
- [ ] **Step 2:** Run `cargo test --test meta_decks`. Expected: FAIL.
- [ ] **Step 3:** Implement `parse_page` and `scrape` (1 request/s, User-Agent `yugioh-algo/0.1`, a bad page goes to `bad_pages` and scraping stops there so it can resume later).
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat: Meta Deck scraper`.

### Task 5: Safe Duel wrapper

**Files:**
- Create: `src/engine/mod.rs`, `src/engine/ffi_duel.rs`
- Test: `tests/engine_start.rs`, fixture `tests/fixtures/vanilla.ydk` (40 copies-legal Normal Monsters that exist in `cards.cdb`, e.g. 3× Blue-Eyes White Dragon 89631139 and other vanillas; extra deck empty)

**Interfaces:**
- Consumes: `CardDb`, `ScriptDir`, `Deck` (Tasks 2–3).
- Produces:
  - `pub struct DuelSetup<'a> { db: &'a CardDb, scripts: &'a ScriptDir, decks: [&'a Deck; 2], seed: u64 }` (index 0 goes first)
  - `pub struct EngineDuel` (owns the `OCG_Duel`; `Drop` calls `OCG_DestroyDuel`) with `fn new(setup: DuelSetup) -> Result<EngineDuel>`, `fn process(&mut self) -> Result<Vec<RawMessage>>` (runs `OCG_DuelProcess` until it returns `AWAITING` or `END`, returns all messages produced), `fn respond(&mut self, bytes: &[u8])`, `fn is_ended(&self) -> bool`.
  - `pub struct RawMessage { kind: u8, body: Vec<u8> }`
  - `pub fn split_messages(buf: &[u8]) -> Result<Vec<RawMessage>>`: the buffer is a sequence of `[u32 little-endian length][length bytes]`, where the first byte of each record is the `MSG_*` id.

Card reader callback: fills `OCG_CardData` from `CardDb` (setcodes as a 0-terminated `u16` array kept alive until `cardReaderDone`). Script reader: loads `name` through `ScriptDir::read` and `OCG_LoadScript`; returns 0 when missing. Before `OCG_StartDuel`, load `constant.lua` and `utility.lua` from the scripts root (fail with an error naming the file if either is missing). Cards are added with `OCG_DuelNewCard` (team = duelist index, `loc` = `LOCATION_DECK` or `LOCATION_EXTRA`, `pos = POS_FACEDOWN_DEFENSE`); the main deck is shuffled by the engine. Seed: expand the `u64` into `[u64; 4]` with `rand_chacha::ChaCha8Rng`. Before creating the duel, run `Deck::check` and fail with the list of `DeckProblem`s if non-empty (catches `NoScript` before the engine sees it).

- [ ] **Step 1: Write the failing tests.** `split_messages_reads_length_prefixed_records` (hand-built buffer with two records); `split_messages_rejects_truncated_buffer`; `vanilla_duel_reaches_first_decision` (needs `data/cards.cdb` and the CardScripts submodule; marked `#[ignore]` unless `YGO_DATA` is set): after `new` + `process`, the last message kind is one of `MSG_SELECT_IDLECMD`, `MSG_SELECT_CHAIN`, `MSG_SELECT_EFFECTYN`; `deck_with_unscripted_card_fails_before_engine`.
- [ ] **Step 2:** Run `cargo test --test engine_start` and `YGO_DATA=1 cargo test --test engine_start -- --ignored`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both commands. Expected: PASS.
- [ ] **Step 5: Commit** `feat: safe ocgcore duel wrapper`.

### Task 6: Decisions (parse select messages, encode responses)

**Files:**
- Create: `src/engine/decision.rs`, `src/engine/reader.rs` (little-endian cursor helpers)
- Test: `tests/decision.rs` with byte fixtures captured from real duels (save them with a `YGO_CAPTURE=dir` env hook in `EngineDuel::process` that writes every select message to `dir/<msg>_<n>.bin`)

**Interfaces:**
- Consumes: `RawMessage` (Task 5).
- Produces:
  - `pub struct Decision { player: u8, kind: DecisionKind, options: Vec<DecisionOption>, min: usize, max: usize }` (`min`/`max` = how many options must be chosen; 1/1 for single choice)
  - `pub struct DecisionOption { action: Action, card: Option<CardRef>, label: String }` where `CardRef { id: CardId, controller: u8, location: u32, sequence: u32 }` and `Action` is an enum: `Summon, SpecialSummon, Reposition, SetMonster, SetSpellTrap, Activate, ToBattlePhase, ToMainPhase2, ToEndPhase, Attack, Chain, PassChain, Yes, No, Pick, Finish, Place { zone: u32 }, Position(u32), Announce(u64)`.
  - `pub enum DecisionKind` mirroring the message: `IdleCommand, BattleCommand, EffectYesNo, YesNo, Option, SelectCard, SelectChain, SelectPlace, SelectPosition, SelectTribute, SelectSum, SelectUnselectCard, SelectCounter, SortChain, SortCard, SelectDisfield, AnnounceRace, AnnounceAttribute, AnnounceCard, AnnounceNumber, RockPaperScissors`
  - `fn Decision::parse(msg: &RawMessage) -> Result<Option<Decision>>` (`None` for non-decision messages)
  - `fn Decision::encode(&self, chosen: &[usize]) -> Result<Vec<u8>>` (indices into `options`; errors if count is outside `min..=max`)

Byte layouts for every `MSG_SELECT_*`/`MSG_ANNOUNCE_*` and their response formats are defined by the engine; the reference implementation to follow is EDOPro's client, `edo9300/edopro` `gframe/duelclient.cpp` (parsing) and the `SetResponse*` calls in `gframe/event_handler.cpp` / `gframe/game.cpp` (responses). `sbl1996/ygo-agent` (`ygoenv`) is a second reference that already turns these into option lists for an AI. Labels are short human-readable strings ("Normal Summon Ash Blossom", "Attack with X → Y", "Pass") using `CardDb` names, because later milestones show them to Jev.

- [ ] **Step 1: Write the failing tests**, one per `DecisionKind` that appears in captured fixtures: parse the fixture, assert option count and a few labels/actions; then `encode` a chosen index and assert the exact response bytes (taken from the EDOPro reference format). Plus `encode_rejects_wrong_count` and `non_decision_message_is_none` (e.g. `MSG_DRAW`).
- [ ] **Step 2:** Run `cargo test --test decision`. Expected: FAIL.
- [ ] **Step 3:** Implement `parse` and `encode` for all kinds. `AnnounceCard` and `SelectDisfield` may offer a reduced option list (e.g. AnnounceCard: the ids already seen in the Duel plus the opponent's deck list) as long as every option is a valid response.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5: Commit** `feat: parse decisions and encode responses`.

### Task 7: Pilot trait, greedy Pilot, Duel loop and log

**Files:**
- Create: `src/pilot/mod.rs`, `src/pilot/greedy.rs`, `src/duel.rs`
- Test: `tests/duel_loop.rs`, `tests/greedy.rs`

**Interfaces:**
- Consumes: `EngineDuel`, `DuelSetup`, `Decision`, `Action` (Tasks 5–6).
- Produces:
  - `pub trait Pilot { fn name(&self) -> &str; fn decide(&mut self, view: &DecisionView) -> Result<Choice>; }`
  - `pub struct DecisionView<'a> { decision: &'a Decision, turn: u32, phase: u32, life_points: [i32; 2], me: u8 }` (Milestone 2 extends this with zones and card text for Jev)
  - `pub struct Choice { picks: Vec<usize>, confidence: Option<f32> }`
  - `pub struct GreedyPilot<'a> { db: &'a CardDb }` with `fn new(db: &'a CardDb) -> Self` (deterministic given the same `Decision`; uses printed ATK from `CardDb`). Rule order in `IdleCommand`: SpecialSummon > Summon > Activate > SetMonster (only when no Summon/SpecialSummon is offered) > SetSpellTrap > ToBattlePhase > ToEndPhase. `BattleCommand`: attack with the highest-ATK attacker; for its target pick a direct attack if offered, else the lowest-ATK target; else ToMainPhase2 > ToEndPhase.
  - `pub struct RetryGuard` with `fn on_retry(&mut self) -> Result<(), String>` (third consecutive call returns `Err("retry loop")`) and `fn on_accepted(&mut self)` (resets the count). `SelectChain`/`EffectYesNo`/`YesNo`: chain/yes. Multi-pick kinds: the first `min` options. Everything else: option 0.
  - `pub fn play_duel(setup: DuelSetup, pilots: [&mut dyn Pilot; 2], log: &mut dyn Write) -> Result<DuelResult>`
  - `pub enum DuelOutcome { Win { winner: u8, reason: u32 }, Draw, Aborted { reason: String } }` and `pub struct DuelResult { outcome: DuelOutcome, turns: u32, decisions: u32 }`
  - Log: JSONL, one line per decision `{"turn","player","pilot","kind","options":[labels],"picks":[..],"confidence"}`, a first line `{"duel_start": {seed, decks (ydk names), pilots}}` and a last line `{"duel_end": DuelResult}`.

Loop: `process` → for each message: `MSG_WIN` ends the Duel (winner byte; 2 = draw), `MSG_RETRY` goes through `RetryGuard::on_retry` and, if allowed, re-asks the same Pilot with the previous decision (an `Err` ends the Duel as `Aborted("retry loop")`), decisions go to the Pilot of `decision.player` → `encode` → `respond`. Track `turn`, `phase`, and life points from `MSG_NEW_TURN`, `MSG_NEW_PHASE`, `MSG_DAMAGE`, `MSG_RECOVER`, `MSG_LPUPDATE`, `MSG_PAY_LPCOST`. 5,000 decisions → `Aborted("decision cap")`.

- [ ] **Step 1: Write the failing tests.** `tests/greedy.rs`: hand-built `Decision`s → `prefers_special_summon_over_summon`, `attacks_lowest_atk_target_with_highest_atk`, `multi_pick_returns_min_options`. `tests/duel_loop.rs` (data-gated like Task 5): `vanilla_mirror_finishes` (greedy vs greedy, seed 1 → `Win` or `Draw`, `decisions < 5000`, log's first line has `duel_start` and last line `duel_end`); `same_seed_same_log` (two runs, identical log bytes). Engine-free: `retry_guard_aborts_on_third_consecutive_retry` and `retry_guard_resets_after_accepted_response`.
- [ ] **Step 2:** Run `cargo test --test greedy` and `YGO_DATA=1 cargo test --test duel_loop -- --ignored`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both. Expected: PASS.
- [ ] **Step 5: Commit** `feat: greedy Pilot and logged duel loop`.

### Task 8: `ygo` CLI and real-deck smoke test

**Files:**
- Create: `src/main.rs`, `README.md` (setup: submodules, `ygo data sync`, `ygo data scrape`, `ygo duel`)
- Test: `tests/cli.rs`

**Interfaces:**
- Consumes: `sync`, `scrape`, `Deck::from_ydk`, `play_duel`, `GreedyPilot` (Tasks 2–7).
- Produces CLI commands:
  - `ygo data sync [--data data]`
  - `ygo data scrape [--data data] [--refresh]` → prints `ScrapeReport`
  - `ygo data export-meta --index N --out file.ydk` (writes one scraped Meta Deck as .ydk)
  - `ygo duel --first A.ydk --second B.ydk [--seed 1] [--data data] [--scripts vendor/CardScripts] [--log runs/<timestamp>.jsonl]` → prints winner, turns, decisions and the log path; exit code 0 on Win/Draw, 2 on Aborted, 1 on errors (e.g. illegal deck, listing each `DeckProblem`).

- [ ] **Step 1: Write the failing tests** (`assert_cmd`): `duel_with_illegal_deck_exits_1_and_names_problem`; `duel_vanilla_mirror_exits_0` (data-gated).
- [ ] **Step 2:** Run `cargo test --test cli`. Expected: FAIL.
- [ ] **Step 3:** Implement with `clap` derive.
- [ ] **Step 4:** Run the tests. Expected: PASS.
- [ ] **Step 5: Manual smoke:** `ygo data sync && ygo data scrape`, export two recent Meta Decks of different archetypes, run `ygo duel` with seeds 1–10. Expected: every Duel ends in Win/Draw; note any `Aborted` reasons or engine log errors in the README's "Known issues".
- [ ] **Step 6: Commit** `feat: ygo CLI`.
