use super::strings::SystemStrings;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const TYPE_FUSION: u32 = 0x40;
const TYPE_SYNCHRO: u32 = 0x2000;
const TYPE_XYZ: u32 = 0x80_0000;
const TYPE_LINK: u32 = 0x400_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CardId(pub u32);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub id: CardId,
    pub alias: Option<CardId>,
    pub setcodes: Vec<u16>,
    /// Raw ocgcore TYPE_ bits.
    pub kind: u32,
    pub level: u32,
    pub lscale: u32,
    pub rscale: u32,
    pub attribute: u32,
    pub race: u64,
    pub attack: i32,
    pub defense: i32,
    pub link_marker: u32,
    pub name: String,
    pub text: String,
    /// `texts.str1..str16` in order, keeping empty strings so indices align.
    pub strings: Vec<String>,
}

impl Card {
    pub fn is_extra_deck(&self) -> bool {
        self.kind & (TYPE_FUSION | TYPE_SYNCHRO | TYPE_XYZ | TYPE_LINK) != 0
    }

    pub fn base_id(&self) -> CardId {
        self.alias.unwrap_or(self.id)
    }
}

pub struct CardDb {
    cards: HashMap<CardId, Card>,
    system_strings: SystemStrings,
}

impl CardDb {
    pub fn open(path: &Path) -> Result<CardDb> {
        let mut cards = HashMap::new();
        load_into(path, &mut cards)?;
        Ok(CardDb {
            cards,
            system_strings: SystemStrings::default(),
        })
    }

    /// Opens `data/cards.cdb`, every `data/cdb/*.cdb` in sorted name order, and
    /// `data/strings.conf` when present. A card id already loaded is kept
    /// (`cards.cdb` wins). Missing `data/cdb/` or `data/strings.conf` is fine.
    pub fn open_dir(data: &Path) -> Result<CardDb> {
        let mut cards = HashMap::new();
        load_into(&data.join("cards.cdb"), &mut cards)?;

        let cdb_dir = data.join("cdb");
        match std::fs::read_dir(&cdb_dir) {
            Ok(entries) => {
                let mut extras: Vec<PathBuf> = Vec::new();
                for entry in entries {
                    let path = entry?.path();
                    if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("cdb") {
                        extras.push(path);
                    }
                }
                extras.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
                for path in extras {
                    load_into(&path, &mut cards)?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("reading extra card databases in {}", cdb_dir.display())
                });
            }
        }

        let strings_path = data.join("strings.conf");
        let system_strings = match std::fs::read_to_string(&strings_path) {
            Ok(text) => SystemStrings::parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SystemStrings::default(),
            Err(e) => {
                return Err(e).with_context(|| format!("reading {}", strings_path.display()));
            }
        };

        Ok(CardDb {
            cards,
            system_strings,
        })
    }

    pub fn get(&self, id: CardId) -> Option<&Card> {
        self.cards.get(&id)
    }

    pub fn system_strings(&self) -> &SystemStrings {
        &self.system_strings
    }

    /// Every card, in no particular order.
    pub fn iter(&self) -> impl Iterator<Item = &Card> {
        self.cards.values()
    }

    pub fn len(&self) -> usize {
        self.cards.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cards.is_empty()
    }
}

fn load_into(path: &Path, cards: &mut HashMap<CardId, Card>) -> Result<()> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening card database {}", path.display()))?;
    let has_str_cols = conn
        .prepare("PRAGMA table_info(texts)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|col| col == "str1");

    let sql = if has_str_cols {
        "SELECT d.id, d.alias, d.setcode, d.type, d.atk, d.def, d.level, d.race, d.attribute,
                COALESCE(t.name, ''), COALESCE(t.desc, ''),
                COALESCE(t.str1, ''), COALESCE(t.str2, ''), COALESCE(t.str3, ''), COALESCE(t.str4, ''),
                COALESCE(t.str5, ''), COALESCE(t.str6, ''), COALESCE(t.str7, ''), COALESCE(t.str8, ''),
                COALESCE(t.str9, ''), COALESCE(t.str10, ''), COALESCE(t.str11, ''), COALESCE(t.str12, ''),
                COALESCE(t.str13, ''), COALESCE(t.str14, ''), COALESCE(t.str15, ''), COALESCE(t.str16, '')
         FROM datas d LEFT JOIN texts t ON t.id = d.id"
    } else {
        "SELECT d.id, d.alias, d.setcode, d.type, d.atk, d.def, d.level, d.race, d.attribute,
                COALESCE(t.name, ''), COALESCE(t.desc, '')
         FROM datas d LEFT JOIN texts t ON t.id = d.id"
    };

    let mut stmt = conn.prepare(sql)?;
    let rows = stmt.query_map([], |r| {
        let mut strings = Vec::new();
        if has_str_cols {
            strings.reserve(16);
            for i in 11..27 {
                strings.push(r.get::<_, String>(i)?);
            }
        }
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, i64>(5)?,
            r.get::<_, i64>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, String>(10)?,
            strings,
        ))
    })?;
    for row in rows {
        let (id, alias, setcode, kind, atk, def, level, race, attribute, name, text, strings) =
            row?;
        let id = CardId(id as u32);
        cards.entry(id).or_insert_with(|| {
            let kind = kind as u32;
            let level = level as u32;
            let is_link = kind & TYPE_LINK != 0;
            let setcode = setcode as u64;
            let setcodes = (0..4)
                .map(|i| ((setcode >> (16 * i)) & 0xFFFF) as u16)
                .filter(|&s| s != 0)
                .collect();
            Card {
                id,
                alias: (alias != 0).then_some(CardId(alias as u32)),
                setcodes,
                kind,
                level: level & 0xFF,
                lscale: (level >> 24) & 0xFF,
                rscale: (level >> 16) & 0xFF,
                attribute: attribute as u32,
                race: race as u64,
                attack: atk as i32,
                defense: if is_link { 0 } else { def as i32 },
                link_marker: if is_link { def as u32 } else { 0 },
                name,
                text,
                strings,
            }
        });
    }
    Ok(())
}
