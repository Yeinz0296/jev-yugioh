//! A fixed-rule Pilot: deterministic given the same Decision.

use super::{Choice, DecisionView, Pilot};
use crate::data::cards::CardDb;
use crate::engine::decision::{Action, Decision, DecisionKind};
use anyhow::Result;

const LOCATION_MZONE: u32 = 0x04;

pub struct GreedyPilot<'a> {
    db: &'a CardDb,
}

impl<'a> GreedyPilot<'a> {
    pub fn new(db: &'a CardDb) -> Self {
        GreedyPilot { db }
    }

    fn atk(&self, d: &Decision, option: usize) -> i32 {
        d.options[option]
            .card
            .and_then(|c| self.db.get(c.id))
            .map_or(0, |c| c.attack)
    }

    fn first_with(d: &Decision, wanted: &[Action]) -> Option<usize> {
        wanted
            .iter()
            .find_map(|a| d.options.iter().position(|o| &o.action == a))
    }

    fn idle(d: &Decision) -> usize {
        let has = |a: &Action| d.options.iter().any(|o| &o.action == a);
        let mut order = vec![Action::SpecialSummon, Action::Summon, Action::Activate];
        if !has(&Action::Summon) && !has(&Action::SpecialSummon) {
            order.push(Action::SetMonster);
        }
        order.extend([
            Action::SetSpellTrap,
            Action::ToBattlePhase,
            Action::ToEndPhase,
        ]);
        Self::first_with(d, &order).unwrap_or(0)
    }

    /// Highest-ATK attacker (the first on a tie), else leave the Battle Phase.
    fn battle(&self, d: &Decision) -> usize {
        let best = d
            .options
            .iter()
            .enumerate()
            .filter(|(_, o)| o.action == Action::Attack)
            .map(|(i, _)| i)
            .fold(None::<usize>, |best, i| match best {
                Some(b) if self.atk(d, b) >= self.atk(d, i) => Some(b),
                _ => Some(i),
            });
        best.or_else(|| Self::first_with(d, &[Action::ToMainPhase2, Action::ToEndPhase]))
            .unwrap_or(0)
    }

    /// An attack target prompt: a single choice among monsters of one
    /// controller. The lowest-ATK one (the first on a tie).
    fn lowest_atk_target(&self, d: &Decision) -> Option<usize> {
        let cards: Vec<_> = d.options.iter().map(|o| o.card).collect();
        let first = cards.first().copied().flatten()?;
        let all_monsters = cards.iter().all(|c| {
            c.is_some_and(|c| c.location & LOCATION_MZONE != 0 && c.controller == first.controller)
        });
        if !all_monsters || d.min != 1 || d.max != 1 {
            return None;
        }
        (0..d.options.len()).reduce(|best, i| {
            if self.atk(d, i) < self.atk(d, best) {
                i
            } else {
                best
            }
        })
    }

    /// The first `min` options; when the engine rejects that (sum and
    /// Tribute checks), the first valid subset in size then index order,
    /// within a fixed search budget.
    fn first_options(d: &Decision) -> Vec<usize> {
        let n = d.options.len();
        let mut budget = 2000u32;
        for k in d.min..=d.max.min(n) {
            let mut picks: Vec<usize> = (0..k).collect();
            loop {
                if d.encode(&picks).is_ok() {
                    return picks;
                }
                budget -= 1;
                if budget == 0 || !Self::next_combination(&mut picks, n) {
                    break;
                }
            }
            if budget == 0 {
                break;
            }
        }
        (0..d.min.min(n)).collect()
    }

    /// Advances `picks` to the next k-combination of `0..n`; false at the end.
    fn next_combination(picks: &mut [usize], n: usize) -> bool {
        let k = picks.len();
        let Some(i) = (0..k).rev().find(|&i| picks[i] < n - (k - i)) else {
            return false;
        };
        picks[i] += 1;
        for j in i + 1..k {
            picks[j] = picks[j - 1] + 1;
        }
        true
    }

    fn pick(&self, d: &Decision) -> Vec<usize> {
        match d.kind {
            DecisionKind::IdleCommand => vec![Self::idle(d)],
            DecisionKind::BattleCommand => vec![self.battle(d)],
            DecisionKind::SelectChain => {
                vec![Self::first_with(d, &[Action::Chain]).unwrap_or(0)]
            }
            DecisionKind::EffectYesNo | DecisionKind::YesNo => {
                vec![Self::first_with(d, &[Action::Yes]).unwrap_or(0)]
            }
            DecisionKind::SelectCard => match self.lowest_atk_target(d) {
                Some(i) => vec![i],
                None => Self::first_options(d),
            },
            _ if d.min == 1 && d.max == 1 => vec![0],
            _ => Self::first_options(d),
        }
    }
}

impl Pilot for GreedyPilot<'_> {
    fn name(&self) -> &str {
        "greedy"
    }

    fn decide(&mut self, view: &DecisionView) -> Result<Choice> {
        Ok(Choice {
            picks: self.pick(view.decision),
            confidence: None,
            note: None,
        })
    }
}
