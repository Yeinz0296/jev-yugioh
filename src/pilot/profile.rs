//! Pilot Profiles controlling how a Jev Pilot translates probabilities into play.

use anyhow::{bail, Result};

/// Human-like play settings applied on top of Jev's probability distribution.
#[derive(Debug, Clone, PartialEq)]
pub struct PilotProfile {
    pub name: String,
    /// Sampling temperature (>= 0.0; 0.0 means argmax).
    pub temperature: f64,
    /// Probability in 0.0..=1.0 that each Recall section is forgotten for one Decision.
    pub memory: f64,
    /// Probability in 0.0..=1.0 that a Decision is replaced by a uniformly random legal answer.
    pub error_rate: f64,
}

impl PilotProfile {
    /// Optimal play according to Jev: no temperature, full memory, no natural errors.
    pub fn sharp() -> Self {
        PilotProfile {
            name: "sharp".into(),
            temperature: 0.0,
            memory: 0.0,
            error_rate: 0.0,
        }
    }

    /// Casual human play: sampling at T=1.0, 30% chance to drop each memory section, 3% natural error.
    pub fn casual() -> Self {
        PilotProfile {
            name: "casual".into(),
            temperature: 1.0,
            memory: 0.3,
            error_rate: 0.03,
        }
    }

    /// Looks up a built-in Pilot Profile by name (`"sharp"` or `"casual"`).
    pub fn by_name(name: &str) -> Result<Self> {
        match name {
            "sharp" => Ok(Self::sharp()),
            "casual" => Ok(Self::casual()),
            other => bail!("unknown pilot profile '{other}' (expected 'sharp' or 'casual')"),
        }
    }
}
