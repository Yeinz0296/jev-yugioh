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

The log is JSONL: a `run` line (Deck paths, seed, Pilots), `duel_start`, one line per
decision, `duel_end`.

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
