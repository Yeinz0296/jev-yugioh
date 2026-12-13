# Wrap ygopro-core for duel rules instead of writing our own engine

The duel simulator is written in Rust, but it does not implement Yu-Gi-Oh rules or card effects itself: it drives ygopro-core (C++ engine plus its Lua card scripts) over FFI, and owns orchestration, parallel duels, logging and analysis. The hard part of a Yu-Gi-Oh engine is the ~13k card effects, which ygopro-core already scripts and the community keeps current with new sets; re-implementing them in Rust would take years before a single real **Meta Deck** could be played.

## Considered options

- **Rules engine from scratch in Rust**: full control and pure Rust, but card-effect coverage would stay tiny for a long time.
- **Wrap ygopro-core (chosen)**: real card coverage from day one; costs us a C/C++ FFI boundary and dependence on its message protocol and script updates.

## Consequences

- Card legality and effect behaviour are whatever ygopro-core + its scripts say, including their bugs.
- Rust code never reasons about card text directly; it sees ygopro-core's messages and legal-action lists.
- The license of the ygopro-core fork we pick binds how this project can be distributed. Candidate: Project Ignis's fork (edo9300/ygopro-core, used by EDOPro, cleaner C API) with ProjectIgnis/CardScripts; EDOPro is AGPL-3.0, so assume this project must be AGPL-compatible if ever published.
