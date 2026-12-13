# yugioh-algo design

Settled in a grilling session on 2026-12-13. Vocabulary: `GLOSSARY.md`. Engine decision: `docs/adr/0001-wrap-ygopro-core-instead-of-own-engine.md`.

## Purpose

A Yu-Gi-Oh deck builder and duel simulator, and a showcase use case of Jev (TypeSafe's System One model) for an article. Jev both builds decks and pilots duels, and is compared against a trained deck model and (later) an RL Pilot. Human-like mistakes from the Jev Pilot are wanted, not a defect.

## Data

- **Cards**: Project Ignis `cards.cdb` (BabelCDB; ids, stats, setcodes, name, text). Card ids match YGOPRODeck passcodes.
- **Banlist**: Project Ignis `0TCG.lflist.conf` (current TCG list). Format = TCG, current banlist.
- **Meta Decks**: a polite scraper script over YGOPRODeck's site endpoint `https://ygoprodeck.com/api/decks/getDecks.php?format=Tournament%20Meta%20Decks&limit=N&offset=M` (undocumented; returns main/extra/side as JSON-encoded id arrays, tournament, placement, date in `deck_description`). Download everything; keep every deck with its tournament date; "legal now" is checked against the current banlist when a Gauntlet is built.
- **Scripts**: Project Ignis CardScripts (root + `official/`). A card with no script is not playable: never in a Candidate Pool; a Core Card without one is warned about.

## Duel engine

- Rust harness over Project Ignis ocgcore (`edo9300/ygopro-core`, AGPL-3.0-or-later, API v11.0) via FFI. Master Rule 5 (`DUEL_MODE_MR5`), 8000 LP, 5-card opening hand, draw 1 per turn.
- Both sides of a Duel use the same Pilot when measuring a Build. Duels per Matchup are adaptive (stop early when the result is clear) and always balanced between going first and second.
- Single Duels only. Best-of-3 Matches with siding: future.
- Every Duel is logged (decisions, options offered, choice, Pilot confidence where available, result).

## Pilots

- **Greedy** (screening): summon/activate/attack when possible, otherwise pass.
- **Jev** (finalists and the experiment): one Choice over the legal actions per decision; state = current game situation + text of cards involved in the decision. **Pilot Profile** per run: temperature (sample from Jev's probabilities), memory (withhold parts of the state), natural errors; each optional. Sharp = zero temperature, full memory.
- **RL** (later, trained on Colab via PyO3 bindings): faster screening and a strong baseline for Jev.

## Deck building (input: Core Cards, each "at least 1 copy" unless a count is fixed)

Three builders, compared on the same Gauntlet with the same Jev Pilot:
1. **Model builder**: a deck model trained once on Colab from all Meta Decks (predict hidden cards from the rest of a deck); sampled to produce 5+ Builds. Retrained when a new set or banlist lands.
2. **Jev builder**: code gathers a pool (Core Cards' archetypes + related + common staples), Jev scores fit per card, code assembles a legal deck.
3. **Model + Jev check**: the model's Builds, with Jev flagging or swapping weak picks and adding cards the model doesn't know.

Build size is dynamic (40–60 main, 0–15 extra, at most 3 copies, banlist limits). Default output: top 5 Builds, with how they differ.

## Evaluation and output

- **Gauntlet**: automatic (top recent archetypes, legal now), player can add/remove decks in the run config.
- **Build Score** from a Sharp profile; **Forgiveness** = drop with a Casual profile.
- Search: Screening with the greedy (later RL) Pilot, Jev plays finalists.
- Every run has a required dollar cap with a cost estimate first (≈ $0.017 per Jev Duel at ~2k tokens × ~200 decisions; rate limit 4,800 RPM / 6M TPM ⇒ ~50 decisions/s).
- Report: card stats (win rate when drawn, dead-card rate), swap suggestions, gameplay notes on close or swinging decisions. Written up by a local Qwen model (llama.cpp HTTP server); Jev does not generate text.

## Stack

Rust for everything (CLI + TOML run config, data, simulator, Jev client, builders, reports). Python only for Colab training, using the simulator via PyO3. Runs on the user's machine; Colab is the backup. Web UI: later.

## Milestones (one plan each)

1. **Foundation**: data sync, Meta Deck scraper, ocgcore FFI, decision parsing, greedy Pilot, one logged Duel from the CLI.
2. **Jev Pilot**: Jev client, decision → Choice state, Pilot Profiles, spend cap and cost estimate.
3. **Matchups and Gauntlet**: adaptive Duel counts, first/second balance, parallel Duels, Build Score, Forgiveness, card stats.
4. **Jev builder**: Candidate Pool, Jev fit scoring, legal assembly, Core Card rules.
5. **Deck model**: Colab training, Model builder, Jev check, three-way comparison report.
6. **Search and report**: Screening → finalists, swap suggestions, gameplay notes, Qwen-written report.
7. **RL Pilot**: PyO3 bindings, self-play training on Colab.
