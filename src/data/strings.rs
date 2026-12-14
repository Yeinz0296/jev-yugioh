//! Parsing Project Ignis `strings.conf` (`!system <n> <text>` entries).

use std::collections::HashMap;

/// System UI strings from `strings.conf`, keyed by ocgcore system string id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemStrings {
    entries: HashMap<u32, String>,
}

impl SystemStrings {
    /// Parses `!system <n> <text>` lines and ignores all other lines.
    pub fn parse(text: &str) -> SystemStrings {
        let mut entries = HashMap::new();
        for raw in text.lines() {
            let line = raw.trim();
            let Some(rest) = line.strip_prefix("!system") else {
                continue;
            };
            let rest = rest.trim_start();
            let Some((num, value)) = rest.split_once(char::is_whitespace) else {
                continue;
            };
            let Ok(id) = num.parse::<u32>() else {
                continue;
            };
            let value = value.trim();
            if !value.is_empty() {
                entries.insert(id, value.to_string());
            }
        }
        SystemStrings { entries }
    }

    pub fn get(&self, n: u32) -> Option<&str> {
        self.entries.get(&n).map(String::as_str)
    }
}
