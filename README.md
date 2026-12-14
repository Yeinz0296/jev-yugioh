# jev-yugioh

A Yu-Gi-Oh deck builder and duel simulator built on the Project Ignis `ocgcore` engine.
Milestone 1 provides the data pipeline, a logged Duel loop, a greedy Pilot and the `ygo` CLI.

## Setup

```sh
git clone --recursive <repo-url>        # or: git submodule update --init --recursive
cargo build --release

ygo data sync          # card databases (data/cards.cdb, data/cdb/*.cdb) and TCG banlist (data/lflist/)
ygo data scrape        # Meta Decks into data/meta_decks.jsonl (1 request/s; resumable)
ygo data export-meta --index 0 --out a.ydk    # one scraped Meta Deck as a .ydk file
ygo duel --first a.ydk --second b.ydk --seed 1
```

(`cargo run --release --bin ygo -- <args>` works too.)

`ygo data sync` downloads `data/cards.cdb`, all non-rush `release-*.cdb` and `prerelease-*.cdb`
databases from Project Ignis BabelCDB into `data/cdb/`, and the TCG banlist into `data/lflist/`.
Card scripts are looked up in `--scripts` root, `official/`, and `pre-release/`.

`ygo duel` checks both Decks with the full construction check (banlist, sizes, copies) and
exits 1, listing every problem, if either is illegal. `--no-banlist` skips banlist, size and
copy-count legality but still requires every card to exist and have a script; use it for
older Meta Decks.

Options: `--seed N`, `--data data`, `--scripts vendor/CardScripts`,
`--log runs/<unix-time>-seed<N>.jsonl` (default), `--timeout 60` (seconds).
Exit codes: 0 Win or Draw, 1 error or illegal Deck, 2 Aborted (including engine timeout).

The log is JSONL: a `run` line (Deck paths, seed, Pilots, and for Jev runs `profile`, `model`, `cap_usd`), `duel_start`, one line per
decision, `duel_end`.

## Jev Pilot

To let TypeSafe's Jev API (`jev-1.14.0`) play one or both sides, set `TYPESAFE_API_KEY` in the
environment or in a local `.env` file (see `.env.example`; a variable already set in the shell
wins):

```sh
ygo duel --first a.ydk --second b.ydk --pilots jev,greedy --profile casual --cap 0.10
ygo duel --first a.ydk --second b.ydk --pilots jev,greedy --estimate
```

- `--pilots <a>,<b>`: Pilot for player 0 and player 1 (`greedy` or `jev`; default `greedy,greedy`).
- `--profile <sharp|casual>`: Pilot Profile applied to every Jev side (default `sharp`).
  `sharp` uses argmax with full memory and no natural errors (`T=0, memory=0, error_rate=0`);
  `casual` uses `T=1.0`, `memory=0.3`, `error_rate=0.03`.
- `--cap <usd>`: hard dollar cap across all Jev calls in the Duel. Required whenever a Jev Pilot
  plays. Before the Duel starts, `ygo` prints the cost estimate (`estimate: $X.XXXX for this duel
  (cap $Y)`) and exits 1 with no network call if the estimate exceeds the cap. During the Duel,
  each call is sent only if `spent + worst_case_cost <= cap`; otherwise the Duel aborts cleanly
  with exit code 2 and prints `spent: $X.XXXX of $Y cap`.
- `--estimate`: prints the estimated cost and exits 0 without starting the Duel or reading the API
  key.

Every unforced Jev decision line in the JSONL log carries a `note` object (`profile`, `jev_top`,
`effect`, `forgot`, top-5 `probs`, `tokens`, `calls`, `fallback`, `skipped`). `note.effect`
records which Pilot Profile effect was active on that decision:

- `"error"`: a natural error replaced Jev's pick with a uniformly random legal move.
- `"temperature"`: temperature sampling changed the pick away from Jev's top choice.
- `"memory"`: one or more memory sections (`graves`, `banished`, `my_deck`) were withheld from
  Jev's state for that decision (even if the pick stayed the same).
- `null`: Jev's unmodified top choice was played with full memory.

## Tests

```sh
cargo test --workspace
cargo test --workspace -- --ignored   # needs data/ and vendor/CardScripts
```

## Known issues

- The engine hangs inside `OCG_DuelProcess` in about 2% of random Meta Deck Duels (seen
  with the "Kewl Tune" Deck). It cannot be interrupted in-process, so `ygo duel` runs a
  watchdog: after `--timeout` seconds it appends a `duel_end` line with outcome
  `Aborted: engine timeout` (turn and decision counts taken from the log so far), prints
  the result and exits with code 2.
- BabelCDB (even with `data/cdb/` release and pre-release databases) can still miss a few
  cards, so some Meta Decks fail the playability check with "card N is not in the card
  database" (often a side deck card, which only the full check looks at). Use `--no-banlist`
  or pick another Deck.
