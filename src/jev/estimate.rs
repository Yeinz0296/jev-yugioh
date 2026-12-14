use super::USD_PER_INPUT_TOKEN;

/// About 67 unforced decisions per greedy Meta Deck Duel, split across two sides,
/// plus margin. Update from real logs once Jev Duels have run.
pub const EST_CALLS_PER_SIDE: u64 = 40;

/// Estimated input tokens per Jev call. Update from real logs once Jev Duels have run.
pub const EST_TOKENS_PER_CALL: u64 = 2_500;

/// Estimated USD cost for one Duel with `jev_sides` (0, 1, or 2) Jev Pilots.
pub fn duel_cost_usd(jev_sides: usize) -> f64 {
    (jev_sides as f64)
        * (EST_CALLS_PER_SIDE as f64)
        * (EST_TOKENS_PER_CALL as f64)
        * USD_PER_INPUT_TOKEN
}
