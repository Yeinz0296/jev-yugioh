# Second Live Jev Smoke Duel Report (`--teacher-log`)

> Written by Antigravity (report-only) on 2026-12-17; numbers re-checked by Claude from the Teacher Log. Copied from a session scratch folder: the paths under `/tmp/claude-1000/...` (decks, Duel log, Teacher Log) may no longer exist.

- **Repo**: `/home/hazrien/Desktop/Project/Personal/yugioh-algo` (`main`, `e461a1a`, clean working tree)
- **Output directory**: `/tmp/claude-1000/s/770037392925/scratchpad/smoke2/`
- **Files**:
  - `a.ydk` (669 bytes) — Meta Deck #2000: `Despia Branded (715760)` (byte-identical to smoke1)
  - `b.ydk` (670 bytes) — Meta Deck #1987: `@Ignister Maliss (715906)` (byte-identical to smoke1)
  - `duel.jsonl` (161,753 bytes / 157.96 KiB)
  - `duel.teacher-p0.jsonl` (450,164 bytes / 439.61 KiB)

---

## 1. Build & Deck Export

- `cargo build --release`: exit `0` (`Finished release profile [optimized] target(s) in 3.45s`).
- Exported Meta Decks:
  - `--index 2000` -> `Despia Branded (715760)` -> `smoke2/a.ydk` (669 bytes)
  - `--index 1987` -> `@Ignister Maliss (715906)` -> `smoke2/b.ydk` (670 bytes)

---

## 2. Live Duel Execution

Command:
```bash
./target/release/ygo duel --no-banlist \
  --first /tmp/claude-1000/s/770037392925/scratchpad/smoke2/a.ydk \
  --second /tmp/claude-1000/s/770037392925/scratchpad/smoke2/b.ydk \
  --pilots jev,greedy --profile casual --cap 0.05 --seed 1 --teacher-log \
  --log /tmp/claude-1000/s/770037392925/scratchpad/smoke2/duel.jsonl
```

- **Exit code**: `0` (wall time ~25s)
- **Printed lines**:
  ```text
  estimate: $0.0105 for this duel (cap $0.05)
  spent: $0.0070 of $0.05 cap
  result: winner player 0; turns 20; decisions 645; spent_usd 0.006966; log /tmp/claude-1000/s/770037392925/scratchpad/smoke2/duel.jsonl
  ```

---

## 3. Teacher Log Verification (`duel.teacher-p0.jsonl`)

All checks **PASSED**:

| Check | Result |
|---|---|
| `duel.teacher-p0.jsonl` exists | Yes (`450,164` bytes / `439.61 KiB`, `119` lines) |
| `duel.teacher-p1.jsonl` exists | **No** (expected: player 1 is `greedy`) |
| `exchange` line count == Duel log non-skipped Jev decisions (`note != null && note.skipped == false`) | **Match**: `118 == 118` (0 skipped, 211 no-note trivial Jev decisions, 329 total Jev decisions, 0 fallbacks) |
| Exactly one `duel_end` line, last, equal to Duel log `duel_end` | **Pass**: 1 `duel_end` line at index 118 (last line), no other line types; exact match `{"duel_end":{"outcome":{"Win":{"winner":0,"reason":1}},"turns":20,"decisions":645}}` |
| Every exchange's `picks`, `effect`, `forgot`, `turn`, `kind`, `options` match Duel log | **Pass**: `0` mismatches across all 118 exchanges (`player`, `prompt`, `calls` count, and sum of `input_tokens` vs `note.tokens` also have `0` mismatches) |
| No API key (`TYPESAFE_API_KEY`), `"Authorization"`, or `"Bearer"` anywhere in file | **Pass**: all `False` (both exact and case-insensitive) |
| Per-call schema (`request.model == "jev-1.14.0"`, `request.state`, `request.questions`, full `answers`, `input_tokens`) | **Pass**: `0` issues across all 118 calls. Every call has `model == "jev-1.14.0"`, non-empty `state` and `questions`, full `answers` matching all question keys (with `type`, `choice`, `confidence`, `probabilities`), and positive integer `input_tokens`. |

---

## 4. Worst-Case Token Bound vs Real Tokens

Formula checked per call:
- `body_bytes` = UTF-8 byte length of compact JSON of `call.request` (`serde_json` style, no spaces, stored key order)
- `questions` = number of keys in `call.request.questions`
- `worst = ceil(body_bytes / 2) + 400 + 100 * questions`

| Metric | Value |
|---|---|
| Calls evaluated | `118` |
| Calls with `input_tokens > worst` | **`0`** |
| Min `input_tokens / worst` | **`0.606654`** (ex #13, turn 5 `SelectCard`, 33 options: `4,212 / 6,943`, `body_bytes = 12,885`, `q = 1`) |
| Median `input_tokens / worst` | **`0.691143`** |
| Max `input_tokens / worst` | **`0.737916`** (ex #27, turn 7 `BattleCommand`, 2 options: `1,374 / 1,862`, `body_bytes = 2,724`, `q = 1`) |
| Min / Max `input_tokens` | `816` (ex #112, turn 19 `SelectPlace`, 4 options) / `4,212` (ex #13, turn 5 `SelectCard`, 33 options) |

All 118 calls sit comfortably inside the `[0.607, 0.738]` band (tighter than and fully within the smoke1 calibration band `0.597–0.792`), with zero violations.

### Python `json.dumps` vs `serde_json` Compact Output Note
- **Empirically verified byte-for-byte**: Comparing `json.dumps(call["request"], separators=(",", ":"), ensure_ascii=False).encode("utf-8")` against the exact raw `serde_json`-serialized `"request"` substring inside `duel.teacher-p0.jsonl` produced **0 mismatches across all 118 calls** (0-byte delta everywhere).
- **`ensure_ascii=False` was required**: 28 of the 118 calls contained the UTF-8 character `'●'` (3 bytes raw vs 6 bytes `\u25cf` under `ensure_ascii=True`).
- **Why they match here**: `Cargo.toml` enables `serde_json` feature `preserve_order` (matching Python 3.7+ insertion-ordered `dict`), and there are `0` floats anywhere inside `call.request`.
- **Theoretical caveats (none triggered here)**:
  1. **Floating-point formatting**: `serde_json` (`ryu`) and Python (`dtoa`) can format some floats differently (e.g., scientific-notation thresholds or `.0` suffixes) if floats were ever added to `request`.
  2. **Non-`preserve_order` builds**: Without `preserve_order`, `serde_json::Map` sorts keys lexicographically whereas Python preserves insertion order (not an issue here since `preserve_order` is enabled and round-tripping from the Teacher Log preserves stored key order).
  3. **String escaping**: Standard JSON control/escape sequences (`"`, `\`, `\b`, `\f`, `\n`, `\r`, `\t`, `\u0000`–`\u001f`) and unescaped `/` and UTF-8 match between both serializers.

---

## 5. Comparison with First Smoke Test (`smoke/duel.jsonl`)

| Metric | Smoke 1 (`smoke/duel.jsonl`) | Smoke 2 (`smoke2/duel.jsonl`) |
|---|---|---|
| Winner / Turns / Total decisions | Player 0 / 19 turns / 679 decisions | Player 0 / 20 turns / 645 decisions |
| Jev decisions (total / non-skipped / no-note trivial) | 344 / 102 / 242 | 329 / 118 / 211 |
| Jev API calls | 102 (all 1-call decisions) | 118 (all 1-call decisions) |
| Total `input_tokens` | 197,095 | 165,869 (`-15.8%`) |
| Spent USD (`tokens * 4.2e-8`) | `$0.008278` | `$0.006966` (`-15.8%`) |
| Max tokens per call | `48,596` (turn 19 `SelectCard`, 48 options, multi-select `"Select the card(s) to return to the Deck"`) | `4,212` (turn 5 `SelectCard`, 33 options, single-select) |
| Plan breakdown (`one` / `chunked` / `many` / `many_shortlist` / `skip`) | `plan` not logged in smoke1 `duel.jsonl` (`102` 1-call non-skipped, `0` skipped) | `one`: **118**, `chunked`: **0**, `many`: **0**, `many_shortlist`: **0**, `skip`: **0** |

### `many_shortlist` Decisions
- **None (`0`)** in Smoke 2. Every non-skipped Jev decision in this Duel was a single-pick (`plan: "one"`, `1` question `"pick"`). No multi-pick (`many` / `many_shortlist`) or `chunked` decision was triggered along this Duel's game trajectory.

### Divergence from Smoke 1
- **Yes, the Duel diverged** at **global decision index `121` (1-based #122)**, **Jev decision #51** (**12th non-skipped Jev decision**), Turn 5 (`SelectCard`, 6 options):
  - **Smoke 1**: `picks = [4]` (`Branded Retribution (Spell & Trap Zone 3)`), `effect = "temperature"`, `tokens = 1,582`, top probs: `Triple Tactics Talent (hand 1): 0.51`, `Super Polymerization (hand 2): 0.23`, `Super Polymerization (Spell & Trap Zone 4): 0.12`, `Super Polymerization (hand 3): 0.07`, `Gold Sarcophagus (Spell & Trap Zone 1): 0.04`.
  - **Smoke 2**: `picks = [5]` (`Super Polymerization (Spell & Trap Zone 4)`), `effect = "temperature"`, `tokens = 1,582`, top probs: `Triple Tactics Talent (hand 1): 0.45`, `Super Polymerization (hand 2): 0.23`, `Super Polymerization (Spell & Trap Zone 4): 0.15`, `Super Polymerization (hand 3): 0.08`, `Gold Sarcophagus (Spell & Trap Zone 1): 0.05`.
- **Cause of divergence**: Through the first 12 non-skipped Jev decisions (indices 0 through 121), token counts were identical between Smoke 1 and Smoke 2 on every call (e.g., `1131, 965, 1204, 1023, 1284, 1244, 1169, 1251, 1252, 1220, 1321, 1582`), indicating small live-API probability drift from Jev (already visible without changing the pick at global decision index `50` / turn 3 `IdleCommand`, where `jev_top` flipped while `picks` stayed `[1]`) shifted the seeded temperature sample at global decision index `121`. Because the game branched from Turn 5 onward, Smoke 1's Turn 19 48-option multi-select decision (`48,596` tokens) never occurred in Smoke 2, though Player 0 still won (Turn 20 vs Turn 19).
