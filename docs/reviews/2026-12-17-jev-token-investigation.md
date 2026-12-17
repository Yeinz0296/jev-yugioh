# Investigation Report: 48,596-Token Jev Call on Turn 19 (`jev-yugioh`)

> Written by Antigravity (report-only) on 2026-12-17 and copied here from a session scratch folder. Paths under `/tmp/claude-1000/...` (replay tool, reconstructed requests, smoke-test log) may no longer exist.

**Scope:** Read-only offline investigation of `/tmp/claude-1000/s/770037392925/scratchpad/smoke/duel.jsonl` (seed 1, `a.ydk` vs `b.ydk`, pilots `jev,greedy`, profile `casual`, `cap_usd = 0.05`, model `jev-1.14.0`). No repo files modified; no live Jev calls made.

---

## Executive Summary

- **Triggering decision:** Decision `#663` (JSONL line 666, Turn 19, Player 0): `SelectCard` from **The Dragon that Devours the Dogma**'s Trigger Effect (*"shuffle up to 2 cards from any GY(s) and/or banishment into the Deck"*), with `min = 1`, `max = 2`, and `48` options (19 own GY + 26 opponent GY + 3 banished).
- **Plan selected:** **`Plan::Many`** (`src/jev/questions.rs:427–457`) — the **only** `Plan::Many` call in the entire 102-call duel (the other 101 calls were all `Plan::One`; 0 `Plan::Chunked`; 0 `Plan::Skip`).
- **Exact reconstructed payload:** `112,354` bytes (`JevRequest`) / `112,375` bytes (HTTP POST body with `"model":"jev-1.14.0"`), `48` `noul` questions (`"o0"`..`"o47"`), `worst_case_tokens = 37,452` (`bytes / 3` rounded up).
- **Did actual tokens exceed `bytes / 3`? Can the spend cap be overrun?** **Yes — decisively.**
  - Turn 19 actual **`48,596` tokens** exceeded `worst_case_tokens` (`37,452`) by **`+11,144` tokens (`+29.8%`, `1.298×`)**.
  - **Systemic finding:** **`101 / 102` calls** in the smoke duel exceeded `bytes / 3` (including `100 / 101` normal `Plan::One` calls; median `actual / worst_case = 1.420×`, max `1.831×`). Across the whole duel, actual tokens (`197,095`, `$0.008278`) were **`1.334×`** the sum of `worst_case_tokens` (`147,790`, `$0.006207`). Thus `BudgetedJev`'s spend cap can be overrun on almost any boundary call, and by `+$0.000468` (`+11,144` tokens) on a Turn-19-like call alone.
- **Root cause (hypothesis tested & falsified):**
  - **The "`~48 × state`" billing hypothesis is falsified.** Exact regression across the 101 `Plan::One` calls (`R² = 0.9991`, `RMSE = 14.0` tokens) puts Turn 19's `state` (`17,102` bytes) at **`~4,983` tokens**. Billing `state` 48× would cost `~239,200` tokens for `state` alone (`~272k–280k` total), ~`5.6×` higher than the `48,596` billed. TypeSafe's `models.md` also states Jev ingests `state` once per request.
  - **Actual primary cause (~72% of the bill): self-inflicted `O(N²)` payload duplication in `Plan::Many` (`src/jev/questions.rs:433–452`)**, compounded by dense tokenization of JSON card-name arrays (`~2.39 bytes/token`, not `3.0`). `build_plan()` copies the entire 48-element `"options"` array (`1,735` bytes) into **all 48** `noul` questions' `instructions`, generating **`48 × 1,735 = 83,280` bytes** of redundant JSON (`87.5%` of `questions`, `74.1%` of the entire request, **`~34,860` tokens**).
  - **Secondary causes:** `state["cards"]` dumps full text of 33 distinct cards (`14,781` bytes = `86.4%` of `state`, `~4,011` tokens), plus fixed request overhead (`~261` tokens) and per-question framing overhead (`~74` tokens × 47 extra questions ≈ `~3,486` tokens).

---

## 1. Plan Selection & Code Walkthrough (`questions.rs` and `client.rs`)

### Why `Plan::Many` was selected
On Turn 19, Player 0 Fusion Summoned **The Dragon that Devours the Dogma** (`dec#654`–`dec#659`) and activated its Trigger Effect (`dec#660`):
> *"If this card is Special Summoned: You can shuffle up to 2 cards from any GY(s) and/or banishment into the Deck."*

The engine emitted `MSG_SELECT_CARD` (`DecisionKind::SelectCard`) with:
- `min = 1`, `max = 2`
- `options.len() = 48` (19 in Player 0's GY, 26 in Opponent's GY, 3 banished)
- `prompt = Some("Select the card(s) to return to the Deck")`

### Step-by-step trace through `src/pilot/jev.rs` → `src/jev/questions.rs` → `src/jev/budget.rs` → `src/jev/client.rs`

1. **Recall draw & shuffle (`src/pilot/jev.rs:263–269`):**
   - `casual` profile (`memory = 0.3`) drew `forgot = ["banished"]`, yielding `Recall { graves: true, banished: false, my_deck: true }`.
   - `order` is a shuffled permutation of `0..48`. (Byte length of the serialized request is invariant to `order`; verified `112,354` bytes under both ascending and reversed orders.)
   - Calls `questions::plan(view, self.db, recall, &order)`.

2. **Plan construction (`src/jev/questions.rs:417–485`):**
   - `build_plan()` skips only `SortChain | SortCard | RockPaperScissors` (lines `418–423`), so `SelectCard` proceeds.
   - Line `425` builds `st = state(view, db, recall)`. Lines `327–347` iterate over all 48 `view.decision.options` and insert every visible card's full `card.text` into `state["cards"]` (`33` unique cards → `14,781` bytes out of `17,102` total `state` bytes).
   - **Line `427`: `if view.decision.max > 1`** — because `max == 2`, execution enters the **`Plan::Many`** branch (lines `427–457`) and never reaches `Plan::One` / `Plan::Chunked` (lines `459–484`, which only handle `max <= 1`).
   - **Lines `433–452` (the `O(N²)` bug):**
     ```rust
     let options: Vec<&str> = order
         .iter()
         .map(|&idx| view.decision.options[idx].label.as_str())
         .collect();
     for &idx in order {
         let opt = &view.decision.options[idx];
         let question = NOUL_QUESTION_TEMPLATE.replace("{label}", &opt.label);
         questions.insert(
             format!("o{idx}"),
             json!({
                 "type": "noul",
                 "instructions": {
                     "question": question,
                     "focus": focus,
                     "select": select,
                     "options": options,   // <-- 1,735-byte array cloned into ALL 48 questions!
                 },
             }),
         );
     }
     ```
   - Produces `Plan::Many(JevRequest { state: st, questions })` with **`48` `noul` questions** (`"o0"`..`"o47"`).

3. **Size guard (`fits_limits`, `src/jev/questions.rs:382–407` & `plan`, lines `491–503`):**
   - Check 1 (`line 383`): `worst_case_tokens(req) <= REQUEST_TOKEN_LIMIT (60_000)`.
     - `worst_case_tokens(req)` (`src/jev/budget.rs:38–41`) serializes `JevRequest` to `112,354` bytes and computes `112_354_u64.div_ceil(3) = 37,452`. Since `37,452 <= 60,000`, it **passes**.
   - Check 2 (`lines 386–405`): for each `(qid, qval)`, checks `(state_bytes + k_bytes + v_bytes + 26).div_ceil(3) <= QUESTION_TOKEN_LIMIT (30_000)`.
     - Single-question sizes range from `19,097` to `19,126` bytes → max `6,376` tokens `<= 30,000`, so all 48 **pass**.
   - **What `fits_limits` does NOT check:**
     - No upper bound on `req.questions.len()` (no guard against Laya's 64-question limit).
     - No fixed/per-question overhead and assumes `3 bytes/token` is an upper bound.
   - Because both checks pass, `plan()` returns the full untrimmed `Plan::Many` (`EMPTY_RECALL` fallback never triggers; `Plan::Skip` never triggers).

4. **Budget gate & HTTP transport (`src/jev/budget.rs` & `src/jev/client.rs`):**
   - `JevPilot::decide` (`src/pilot/jev.rs:323–328`) sends `Plan::Many` in **one** `self.api.ask(&req)` call (`calls = 1`).
   - `BudgetedJev::ask` (`src/jev/budget.rs:68–82`) checks `budget.can_afford(worst_case_tokens(req))` (`37,452` tokens = `$0.001573`), which passes against the `$0.05` cap.
   - `HttpJev::ask` (`src/jev/client.rs:170–194`) wraps `req` into:
     ```json
     {"model": "jev-1.14.0", "state": ..., "questions": ...}
     ```
     (`112,375` bytes — `+21` bytes for `"model":"jev-1.14.0",` that `worst_case_tokens` does not include), serializes via `serde_json::to_vec` (`ReqwestTransport::send`, line `56`), and POSTs to `https://api.typesafe.ai/v1/systemone` in a single request with no question-count check or splitting.
   - On HTTP 200, `client.rs:179–184` parses `RawResponse { answers, usage: RawUsage { input_tokens } }` (`48,596`), and `BudgetedJev::ask` charges `48,596` tokens (`$0.002041`) **after** the request has already been billed (`budget.rs:79`).
   - `resolve_many` (`src/pilot/jev.rs:141–210`) reads `o0..o47` (`sum(top_5_probs) = 2.31`, confirming independent Noul probabilities), sees 0 probabilities `> 0.5` (top 5 are `0.47, 0.47, 0.46, 0.46, 0.45`), clamps `k = 0.clamp(1, 2) = 1`, and picks index `11` (`The Dragon that Devours the Dogma (GY 8)`).

---

## 2. Exact Offline Reconstruction

### Method
Built a standalone offline Rust binary (`/tmp/claude-1000/s/770037392925/scratchpad/tokens/replay/src/main.rs`, compiled `--offline` into `/tmp/claude-1000/s/770037392925/scratchpad/tokens/target`) depending directly on `jev-yugioh` via path dependency (zero edits to the repo, zero network calls).

It replayed `a.ydk` vs `b.ydk` (`seed = 1`) through the real `EngineDuel` + `DuelSession` using the logged `picks` from `duel.jsonl`:
- Replayed all **679 decisions** to `Win { winner: 0, reason: 1 }` with **0 mismatches** in `turn`, `player`, `kind`, `forced`, or option labels.
- At all **102** non-forced Jev decisions, reconstructed the exact `Recall` from `note.forgot` and ran `jev_yugioh::jev::questions::plan`.
- Verified shuffle invariance on Turn 19 (`orig_req_bytes == rev_req_bytes == 112,354`).

Saved artifacts:
- Reconstructed `JevRequest`: `/tmp/claude-1000/s/770037392925/scratchpad/tokens/turn19_jev_request.json`
- Reconstructed HTTP POST body: `/tmp/claude-1000/s/770037392925/scratchpad/tokens/turn19_http_body.json`
- Full per-call stats for all 102 Jev calls: `/tmp/claude-1000/s/770037392925/scratchpad/tokens/replayed_calls.jsonl`

### Reconstructed Turn 19 (`dec#663`) Metrics

| Metric | Exact Value | Notes |
|---|---:|---|
| Decision parameters | `min=1, max=2, opts=48` | `SelectCard`, `forgot=["banished"]` |
| Plan / Question count | `Plan::Many`, **`48` questions** | `"o0"`..`"o47"`, all `"type":"noul"` |
| `state` size (compact UTF-8 JSON) | **`17,102` bytes** | `state["cards"]` = `14,781` B (33 cards, `86.4%` of `state`); other fields = `2,321` B |
| `questions` size (compact UTF-8 JSON) | **`95,229` bytes** | `84.8%` of `JevRequest`; `1,964..1,993` B per question |
| — duplicated `"options"` array (`48 × 1,735` B) | **`83,280` bytes** | **`87.5%` of `questions`**, **`74.1%` of `JevRequest`** |
| — non-`"options"` question JSON | **`11,949` bytes** | `~249` B per question (`type`, `question`, `focus`, `select`, key) |
| **`JevRequest` bytes** (`worst_case_tokens` input) | **`112,354` bytes** | `17,102 + 95,229 + 23` envelope bytes |
| **HTTP POST body bytes** (`HttpJev::ask` wire payload) | **`112,375` bytes** | `+21` bytes for `"model":"jev-1.14.0",` |
| **`bytes / 3` (`worst_case_tokens(&req)`)** | **`37,452` tokens** | `ceil(112,354 / 3)` (`112,354 / 3 = 37,451.33`) |
| **HTTP `bytes / 3`** | **`37,459` tokens** | `ceil(112,375 / 3)` (`112,375 / 3 = 37,458.33`) |
| `fits_limits` max single-question check | `19,126` B → **`6,376` tok** | Well below `QUESTION_TOKEN_LIMIT = 30,000` |
| **Actual `usage.input_tokens` billed by Jev** | **`48,596` tokens** | `$0.002041`; **`2.312` bytes/token** |

---

## 3. Exceeding `bytes / 3` & Spend-Cap Overrun Risk

**Yes — `48,596` tokens exceeded `bytes / 3` (`37,452`) by `+11,144` tokens (`+29.8%`, `1.298×`), and the spend cap CAN be overrun.**

Even more importantly, **`bytes / 3` failed as an upper bound on `101 / 102` calls in the entire duel** — not just on Turn 19:

| Slice | Calls | Calls where `actual > bytes/3` | `actual / worst_case_tokens` (min / med / max) | `req_bytes / actual` (min / med / max) |
|---|---:|---:|---|---|
| `Plan::One` (1 Choice) | 101 | **`100 / 101`** | `0.982×` / **`1.420×`** / **`1.831×`** | `1.637` / `2.112` / `3.054` B/tok |
| `Plan::Many` (48 Nouls, T19) | 1 | **`1 / 1`** | **`1.298×`** | `2.312` B/tok |
| **All calls combined** | **102** | **`101 / 102`** | Sum actual `197,095` vs sum worst `147,790` (**`1.334×`**) | `$0.008278` vs `$0.006207` |

*(The single call that stayed below `bytes / 3` was `dec#130`, `SelectCard` 33 options `Plan::One`: `req_bytes = 12,864`, `worst = 4,288`, `actual = 4,212`, `0.982×`, only because `state["cards"]` prose was `9,131` B = `71%` of the request and English prose tokenizes at `3.69 B/tok`.)*

### Concrete Cap-Overrun Scenarios
Because `BudgetedJev::ask` (`src/jev/budget.rs:68–82`) gates on `can_afford(worst_case_tokens(req))` before sending, and then charges `resp.input_tokens` afterward:
1. **Turn-19-like `Plan::Many` overrun:** If remaining budget before `dec#663` is `$0.001573` (`37,452` tokens), `can_afford(37,452)` returns **`true`**. Jev bills `48,596` tokens (`$0.002041`), **overrunning the cap by `+$0.000468` (`+11,144` tokens, `+29.8%` of remaining budget)**.
2. **Normal `Plan::One` overrun:** On small calls such as `dec#666` (`IdleCommand`, `1,205` B, `worst = 402`, `actual = 736`), fixed server-side prompt overhead makes actual cost **`1.831×`** the bound — overrunning a tight remaining cap by `+334` tokens (`+83.1%`).
3. **API 64k-token hard-limit overrun (crash/abort):** `fits_limits` (`questions.rs:383`) uses the same `worst_case_tokens <= 60_000` check to stay below Jev's `64,000`-token per-request limit. At Turn 19's real `2.312 B/tok` density, a `Plan::Many` request of `~148 KB` (`worst = 49,334 <= 60,000`, e.g., `~55–57` options) passes `fits_limits` yet exceeds `64,000` input tokens and fails with HTTP 400 `max_tokens_exceeded`, aborting the duel.

---

## 4. Why 48,596 Tokens? Testing the `48 × state` Hypothesis

### Regression Model From the 101 `Plan::One` Calls
A 3-variable OLS fit over all 101 `Plan::One` calls explains Jev's billing to within 14 tokens (**`R² = 0.999087`**, **`RMSE = 14.03` tokens**, max `|residual| = 38.2` tokens):

```text
actual_tokens ≈ 0.27138 × cards_bytes        (3.685 B/tok — English card prose)
              + 0.41863 × meta_state_bytes   (2.389 B/tok — JSON arrays of card names/zones)
              + 0.34021 × questions_bytes    (2.939 B/tok — Choice JSON)
              + 261.27                       (fixed server-side prompt/template overhead)
```

The `2.39 B/tok` rate for JSON card-name arrays is independently confirmed by two exact controlled pairs on Turn 19 where only `forgot: ["my_deck"]` differed:
- `dec#654 − dec#652`: `+391` bytes → `+162` tokens (**`2.414 B/tok`**)
- `dec#657 − dec#656`: `+393` bytes → `+164` tokens (**`2.396 B/tok`**)

### Hypothesis Test: Does Jev Bill `state` Once Per Question (`~48 × state`)?
**No — falsified.**
- Using the `R² = 0.9991` model on Turn 19's `state` (`17,102` B = `14,781` B `cards` + `2,321` B metadata):
  - **`1 × state` ≈ `4,983` tokens** (`4,011` `cards` + `972` metadata).
- If Jev billed `state` 48 times:
  - `48 × state` alone would be **`~239,180` tokens** (and `~272k–280k` with `questions`) — **`~5.0–5.6×` higher** than the actual **`48,596`** tokens.
- This agrees with TypeSafe's `models.md`: *"Jev ingests the `state` once and evaluates every question against it in parallel."*

### Actual Token Decomposition of the 48,596 Tokens

| Component | Bytes | Est. Tokens | Share of 48,596 | Why |
|---|---:|---:|---:|---|
| **`questions` — duplicated `"options"` (`48 × 1,735` B)** | `83,280` B | **`~34,860`** | **`71.7%`** | `questions.rs:448` clones all 48 labels into every Noul; card-label arrays tokenize at `~2.39 B/tok` |
| **`questions` — per-Noul fields (`o0..o47` non-options)** | `11,949` B | **`~5,006`** | **`10.3%`** | `48` Noul objects (`type`, `question`, `focus`, `select`) at `~2.39 B/tok` |
| **`state` (billed ONCE)** | `17,102` B | **`~4,983`** | **`10.3%`** | `state["cards"]` = `14,781` B (`~4,011` tok, 33 cards) + board/GY/deck = `2,321` B (`~972` tok) |
| **Base fixed prompt overhead (1st question)** | — | **`~261`** | **`0.5%`** | Same fixed intercept seen on all 101 `Plan::One` calls |
| **Residual per-question overhead (`47` extra questions)** | — | **`~3,486`** | **`7.2%`** | **`~74.2` tok / extra question** (server-side per-question framing + slightly denser tokenization of `(opponent's GY N)` labels) |
| **Total** | **`112,354` B** | **`48,596`** | **`100.0%`** | Exact logged `note.tokens` |

### Scaling Across Other Calls in `duel.jsonl`
- **There are NO other `Plan::Many` calls in `duel.jsonl`.** Across all 102 non-forced Jev calls (`note.calls = 1` on all 102; `0` `Plan::Chunked`; `0` `Plan::Skip`), **101** had `max == 1` (`Plan::One`, 1 question) and **only `dec#663`** had `max > 1` (`Plan::Many`, 48 questions).
- Comparing `dec#663` against the largest `Plan::One` `SelectCard` calls in the same log illustrates the `O(N)` vs `O(N²)` cliff:

| Decision | Turn | Plan | `min..max` | Opts | Questions (`note.calls`) | `state` B (`cards` B) | `questions` B (`B/opt`) | `req` B | Actual Tokens | Top-2 Probs |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---|
| `dec#549` | 17 | `One` | `1..1` | 7 | 1 (`1`) | 5,921 (3,464) | 554 (79) | 6,498 | 2,403 | `0.21 / 0.19` |
| `dec#465` | 15 | `One` | `1..1` | 15 | 1 (`1`) | 8,758 (6,360) | 945 (63) | 9,726 | 3,300 | `0.18 / 0.12` |
| `dec#130` | 5 | `One` | `1..1` | 33 | 1 (`1`) | 11,329 (9,131) | 1,512 (46) | 12,864 | **4,212** | **`0.31 / 0.08`** |
| **`dec#663`** | **19** | **`Many`** | **`1..2`** | **48** | **48 (`1`)** | **17,102 (14,781)** | **95,229 (1,984)** | **112,354** | **48,596** | **`0.47 / 0.47`** |

- **`Plan::One` scales `O(N)`** (`46 B/option` in `questions` on `dec#130`, `4,212` tokens for 33 options, sharp `3.9×` top-vs-second signal).
- **`Plan::Many` scales `O(N²)`** (`1,984 B/option` in `questions` on `dec#663` — **43× more question bytes/option** and **11.5× more tokens** than `dec#130`), while collapsing into flat, uninformative Noul scores (`0.47, 0.47, 0.46, 0.46, 0.45` — zero options above `0.5`).

---

## 5. Ranked Proposed Fixes (Do Not Implement)

**Laya / Jev constraints to design around:**
- **Laya ~1k-token window:** `95 / 102` calls in the smoke duel exceeded `1,000` tokens (median `1,412.5`, max `48,596`); Turn 19's `state` alone was `~4,983` tokens (`~5×` the window).
- **Laya accuracy drop above ~20 options:** `2 / 102` calls exceeded 20 options (`dec#130` = 33, `dec#663` = 48), yet `MAX_CHOICE_OPTIONS` is currently `255`.
- **Laya max 64 questions per request:** Currently **unenforced** in `questions.rs` (`dec#663` already reached `48 / 64`; any multi-pick with `>64` options or chunked pass with `>64` chunks will exceed it).
- **Note on `box` questions:** In Jev (`jev-1.14.0`), `box` is an **image bounding-box** primitive (`{top, bottom, left, right}`, requires `TypeSafe-Danger-Zone-Images: true`) — it cannot be used for text/card selection. Large text selections should use **`choice`** (not `box`), optionally chunked/shortlisted.

### Rank 1 (Highest impact — eliminates ~72–88% of Turn 19 tokens & fixes 64-question / 20-option limits)
**Replace `O(N²)` `Plan::Many` with `Choice`-based multi-pick for small `max` / large option lists, and remove `"options"` duplication from Noul instructions:**
1. **Never repeat `"options"` inside every Noul question (`src/jev/questions.rs:433–451`).** If Nouls are used at all, put the option list **once** in `state` (e.g., `state["candidates"]`) and reference `candidates[i]` in each Noul, or drop `"options"` (the GY/field/hand zones are already in `state`). On Turn 19 alone, this cuts `questions` from `95,229` B → `11,949` B (`-87.5%`), reducing Turn 19 from `48,596` → `~10k–14k` tokens immediately.
2. **Switch multi-picks with large option counts (e.g., `options.len() > 16–20`, or small `max` like `max <= 3`) from N Nouls to `Choice`:**
   - Option A (**Single or chunked `Choice` ranking**): Ask `Choice` over chunks of `<= 20` options (respecting Laya's ~20-option accuracy limit; for 48 options, 3 Choice questions of 16 options in pass 1 + 1 final Choice over chunk winners = `<= 4` questions total, `<= 2` calls, well within the 64-question limit), then take the top-`k` options by `Choice` probability (or for `min < max`, pair with a companion Noul / `max` sequential Choice picks with `"Stop selecting"`). Counterfactual Turn 19 cost: **`~6,000` tokens** (`~8×` cheaper than `48,596`) with comparative probabilities instead of flat `0.45–0.47` Noul coin flips.
   - Option B (**Chunked Nouls if Noul semantics are required for large `max`**): Hard-cap Nouls per request at `MAX_NOULS_PER_REQUEST` (strictly `<= 64`, ideally `<= 16–20`) and chunk across requests (or shortlist first with chunked `Choice` down to `<= 20` candidates, then score survivors with Nouls).

### Rank 2 (Correctness & spend-cap safety — fixes `101 / 102` invariant violations)
**Fix `worst_case_tokens`, `fits_limits`, and `estimate.rs` to account for byte density, fixed/per-question overhead, and question count:**
1. **Calibrate `worst_case_tokens(req)` (`src/jev/budget.rs:38–41`):**
   - Measure the actual HTTP body bytes (including `"model":"jev-1.14.0",` — `+21` bytes), divide by `2` instead of `3` (since dense JSON card arrays tokenize at `~2.39 B/tok`), and add fixed + per-question overhead:
     ```rust
     // Verified against all 102 smoke-duel calls:
     // 0 / 102 violations (vs 101 / 102 today); actual/bound = 0.597..0.792 (median 0.693).
     http_body_bytes.div_ceil(2) + 400 + 100 * (req.questions.len() as u64)
     ```
   - This restores `BudgetedJev`'s hard spend-cap invariant (`real_tokens <= worst_case_tokens`) across small `Plan::One`, large `Plan::One`, and multi-question requests alike.
2. **Add `MAX_QUESTIONS_PER_REQUEST` (e.g. `<= 64`) to `fits_limits` (`src/jev/questions.rs:382–407`):**
   - Reject / chunk any request with `req.questions.len() > 64` (and use the updated `worst_case_tokens` against `REQUEST_TOKEN_LIMIT` so a `~148 KB` request can no longer slip past `fits_limits` and hit HTTP 400 `max_tokens_exceeded`).
3. **Update `src/jev/estimate.rs`:**
   - The smoke duel took **`102` calls** for 1 Jev side (vs `EST_CALLS_PER_SIDE = 50`, `2×` too low), while median `Plan::One` was `1,408` tokens (mean `1,470` without Turn 19; `1,932` with Turn 19; vs `EST_TOKENS_PER_CALL = 2,500`). Re-calibrate from multi-duel logs once `Plan::Many` is fixed.

### Rank 3 (Accuracy & cost across ALL calls — bringing requests closer to Laya's ~1k-token window)
**Trim `state["cards"]` and irrelevant state sections:**
- `95 / 102` calls exceeded Laya's ~1k-token window; on Turn 19, `state["cards"]` alone was **`14,781` bytes (`~4,011` tokens, `86.4%` of `state`)** because `questions.rs:327–347` dumps full card text for all 33 distinct cards across both GYs.
- **Fixes:**
  - Cap or drop `state["cards"]` when option count is large (e.g., only include card text when `unique_option_cards <= 6`, or cap `cards` to a tight byte budget, or drop `cards` as the **first** trim step in `questions::plan` before dropping `Recall`).
  - Omit irrelevant board sections for narrow decisions (`SelectPlace`, `SelectPosition`, `YesNo` don't need full `your_deck` / both GYs / `your_extra` — reducing both cost and Laya context rot).
  - Deduplicate functionally identical copies in `SelectCard` options (Turn 19 had 48 options but only 33 distinct cards, e.g., 2× `Aluber` in own GY, 3× `Maliss <P> March Hare` in opp GY) — shrinking both option count and prompt size before calling Jev.

### Rank 4 (Choice accuracy at Laya's ~20-option knee)
**Lower `MAX_CHOICE_OPTIONS` (`src/jev/questions.rs:16`) from `255` to `16–20`:**
- Keeps every `Choice` question within Laya's ~20-option accuracy regime (`dec#130`'s 33 options would split into two 17-option Choice questions in pass 1 + 1 final Choice in pass 2, staying within `<= 2` calls and `<= 64` questions/request).
- Note trade-off: increases calls from 1 → 2 on decisions with `21..255` options (only `2 / 102` decisions in the smoke duel), so keep chunking capped at `<= 64` chunks per request (`<= 1,280` options in pass 1).
