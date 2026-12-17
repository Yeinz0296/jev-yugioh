# Handoff: M3 Steps 1 and 2 (Jev fixes, query_decision, Teacher Log), 2026-12-17

## Where things stand

- `main` holds everything below and is pushed to GitHub. No branch or worktree is open.
- Plan: `docs/superpowers/plans/2026-12-15-m3-matchups-and-gauntlet.md` (Step 2 Tasks 1 to 3 ticked).
- Reviews (written by Antigravity, report-only):
  - `docs/reviews/2026-12-17-jev-token-investigation.md`
  - `docs/reviews/2026-12-17-m3-architecture-review.md`
- Checks on `main` after the merge: `cargo fmt --check` and `clippy -D warnings` clean; `cargo test --workspace` 189 passed, 12 ignored; `cargo test --release --workspace -- --ignored --skip live_` 10 passed.

## What happened

1. **Live Jev smoke test (first real Jev call).** Meta Decks 2000 vs 1987, seed 1, `--pilots jev,greedy --profile casual --cap 0.05`.
   - Exit 0. Jev won in 19 turns. Spent $0.0083 of $0.05.
   - 344 Jev decisions, 242 forced, 102 sent to Jev. All 102 had `note.probs`: the parser matches real responses.
   - Both `live_` tests passed.
   - Profile effects: `temperature` changed the pick on 43 decisions, `error` on 6, `memory` was active on 27.
2. **Token investigation** (offline replay of the whole Duel, 0 mismatches).
   - One 48-option multi-select cost 48,596 tokens: the Many plan copied the full option list into every Noul.
   - The spend-cap worst case (`bytes / 3`) was below the real token count on 101 of 102 calls. Real: about 2.1 to 2.4 bytes per token plus about 261 fixed tokens per call.
3. **Step 1, `dc4dc3a`:** worst case = `body_bytes / 2 + 400 + 100 per question` on the exact HTTP body (`wire_body`), 0 of 102 smoke calls above it; 64-question cap; option list sent once (`state.selection_options`); `EST_CALLS_PER_SIDE` 50 to 100. Turn-19 request: 112 KB to 31 KB.
4. **Step 2:**
   - `96fa60b` `query_decision` refactor. A golden Duel log (`tests/fixtures/golden_jev_pilot_duel.jsonl`) recorded from the old code still matches byte for byte; the same test also passes on the pre-refactor `main`. One intended change: the second call of a Chunked plan also goes through the size guard.
   - `dbfbd63` shortlist-then-score: multi-picks over 20 options take 2 calls (Choice shortlist of 20, then Nouls). `min` over 20 skips Jev.
   - `b201197` Teacher Log: `ygo duel --teacher-log` writes `<log>.teacher-p<player>.jsonl` per Jev side.
5. **Second live smoke Duel** (same Decks and seed, `--teacher-log`; report: `docs/reviews/2026-12-17-smoke2-teacher-log.md`).
   - Exit 0. Jev won in 20 turns. 118 Jev calls, 165,869 tokens, $0.0070 (estimate $0.0105).
   - Teacher Log: 118 exchange lines (one per non-skipped Jev decision), all fields equal the Duel log, one `duel_end`, no key or header. About 3.8 KB per decision.
   - New worst case: 0 of 118 calls above it (real / worst 0.61 to 0.74).
   - No multi-select happened, so the `many` and `many_shortlist` plans are still untested against live Jev.
   - **Jev drift:** byte-identical requests got slightly different probabilities from run to run (the first 12 requests matched the first smoke Duel exactly, same token counts). At turn 5 this changed a temperature-sampled pick and the Duel diverged. The same seed does not reproduce a Jev Duel; the Duel log and Teacher Log are the record.

## Open findings

- **Spend cap under parallel Duels:** `BudgetedJev::ask` releases its lock between the check and the charge, so parallel Duels sharing one Budget can pass the check together (architecture review, Candidate 1).
- **Jev calls serialize:** `JevApi::ask(&mut self)` forces `SharedJev(Arc<Mutex<_>>)` in `main.rs`, held across the HTTP call and retries.
- **Card stats have no data yet:** draws and plays are not recorded, and the Duel log has no reader (Candidate 3).
- **Laya fit:** 95 of 102 smoke calls are above Laya's ~1k-token window, mostly from `state.cards` text.
- **Teacher Log gaps:** see the plan's Progress section.
- The `many` and `many_shortlist` plans have not been sent to live Jev yet (only offline tests).

## Next steps (the user approves each)

1. Step 3: architecture-review Candidates 1 (thread-safe `JevApi`, reserve-and-settle spend cap) and 3 (card draw and play tracking, readable Duel log).
2. Then the M3 features: Matchups, Gauntlet, adaptive Duel counts, first/second balance, parallel Duels, Build Score, Forgiveness, card stats.

## Orchestration notes

- Antigravity (`agy`) implemented each task as a herdr child in a worktree; Claude reviewed, reran every check and committed between tasks.
- A new worktree needs: `ln -s <main repo>/data <worktree>/data` and `git submodule update --init --recursive --reference <main repo>`. The `data` symlink shows as untracked (`.gitignore` has `/data/`, which matches only a folder): never commit it, remove it before `git worktree remove --force`.
- agy asks before `hc send` to its parent and before ai-lab brain tools. Approve each once; a blanket "always allow hc" was refused by the permission classifier.
- `hc wait` returns on timeout while agy is still working: check `status` and wait again.
- Files that exist untracked on `main` and committed on the branch block a fast-forward: compare, then delete `main`'s copy first.
