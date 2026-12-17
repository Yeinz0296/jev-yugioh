# Yu-Gi-Oh Algo

A deck builder and duel simulator: it grows **Builds** around a player's **Core Cards**, then pits them against a **Gauntlet** of **Meta Decks** to measure and improve them.

## Language

### Decks

**Format**:
The card pool and banlist every deck must be legal in. Currently: TCG with the current banlist.
_Avoid_: Ruleset, region

**Core Cards**:
The cards a player insists on keeping; every **Build** must contain them.
_Avoid_: Seed cards, must-runs, key cards

**Build**:
One complete, **Format**-legal deck (main + extra) produced around a set of **Core Cards**.
_Avoid_: Version, variant, list

**Meta Deck**:
A deck list taken from real tournament play, used as an opponent and as evidence of which cards go together.
_Avoid_: Tournament deck, top deck

**Gauntlet**:
The set of **Meta Decks** a **Build** is tested against: by default the top archetypes from recent tournaments that are legal in the current **Format**, which the player can add to or remove from.
_Avoid_: Test suite, meta set, pool

### Play

**Duel**:
One game of Yu-Gi-Oh between two decks, ending in a win, loss or draw.
_Avoid_: Game, match, run

**Duel Session**:
One in-progress **Duel** translated from raw engine messages into pending Decisions, board state, and a final outcome.
_Avoid_: Loop, runner, state machine

**Duel Record**:
The single-writer, end-once JSONL chronicle of one **Duel** (CLI metadata, start, every Decision, and one ending line), owning turn and decision counts.
_Avoid_: Transcript, log writer, audit trail

**Teacher Log**:
An opt-in, per-side JSONL file written alongside the **Duel Record** holding exact Jev wire requests and full answers for every Jev Decision in a **Duel** (plus one ending line), used for distilling Laya from Jev.
_Avoid_: Training dump, distillation log, Jev trace

**Pilot**:
Whatever makes the in-duel decisions for one side of a **Duel**. A **Build**'s win rate is only measured in **Duels** where both sides have the same **Pilot**.
_Avoid_: Player, bot, agent, AI

**Pilot Profile**:
The settings chosen before a run for how a **Pilot** plays: how often it takes a less likely move (**Temperature**) and what it is allowed to remember (**Memory**). A **Sharp** profile has both at zero; a **Casual** profile does not.
_Avoid_: Difficulty, skill level, persona

**Natural error**:
A **Pilot Profile** setting: the chance a **Pilot** makes a random legal move instead of its intended one.
_Avoid_: blunder, noise

**Build Score**:
A **Build**'s win rate across its **Gauntlet** when played with a **Sharp** **Pilot Profile**; the number the deck search maximises.
_Avoid_: Rating, fitness, strength

**Forgiveness**:
How much a **Build**'s win rate drops when played with a **Casual** **Pilot Profile** instead of a **Sharp** one.
_Avoid_: Difficulty, skill floor

**Candidate Pool**:
The cards the deck search may add around the **Core Cards**; only cards the duel engine can actually play are eligible.
_Avoid_: Card pool, options

**Screening**:
The cheap first pass of the deck search, where a fast **Pilot** weeds out weak **Builds** before the finalists are played by Jev.
_Avoid_: Pre-filter, tier 1

**Matchup**:
A **Build** against one **Meta Deck**, played out as a series of **Duels** split evenly between going first and going second.
_Avoid_: Pairing, series

**Match**:
A best-of-3 set of **Duels** with side decking between games, as in real tournaments. Not simulated yet.
_Avoid_: Bo3, set
