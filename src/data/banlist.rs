use crate::data::cards::CardId;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Banlist {
    pub name: String,
    pub limits: HashMap<CardId, u8>,
}

impl Banlist {
    /// Parses the first `!<name>` list in an lflist.conf (the current list).
    pub fn parse(text: &str) -> Result<Banlist> {
        let mut name = None;
        let mut limits = HashMap::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('$') {
                continue;
            }
            if let Some(list) = line.strip_prefix('!') {
                if name.is_some() {
                    break;
                }
                name = Some(list.trim().to_string());
                continue;
            }
            if name.is_none() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(id), Some(limit)) = (parts.next(), parts.next()) else {
                bail!("line {}: expected '<id> <limit>'", n + 1);
            };
            let id: u32 = id
                .parse()
                .with_context(|| format!("line {}: bad card id", n + 1))?;
            let limit: u8 = limit
                .parse()
                .with_context(|| format!("line {}: bad limit", n + 1))?;
            limits.insert(CardId(id), limit);
        }
        let Some(name) = name else {
            bail!("no '!<name>' list found");
        };
        Ok(Banlist { name, limits })
    }

    pub fn limit(&self, id: CardId) -> u8 {
        self.limits.get(&id).copied().unwrap_or(3)
    }
}
