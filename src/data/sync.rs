use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::Path;

pub const CARDS_URL: &str = "https://github.com/ProjectIgnis/BabelCDB/raw/master/cards.cdb";
pub const BABEL_CONTENTS_URL: &str = "https://api.github.com/repos/ProjectIgnis/BabelCDB/contents";
pub const BANLIST_URL: &str =
    "https://raw.githubusercontent.com/ProjectIgnis/LFLists/master/0TCG.lflist.conf";
pub const STRINGS_URL: &str =
    "https://raw.githubusercontent.com/ProjectIgnis/Distribution/master/config/strings.conf";

#[derive(Deserialize)]
struct GitHubContent {
    name: String,
    download_url: Option<String>,
}

fn is_extra_cdb(name: &str) -> bool {
    (name.starts_with("release-") || name.starts_with("prerelease-"))
        && name.ends_with(".cdb")
        && !name.to_ascii_lowercase().contains("rush")
        && !name.contains(['/', '\\'])
        && !name.contains("..")
}

/// Downloads `cards.cdb`, extra release/pre-release databases into `cdb/`,
/// `strings.conf`, and `lflist/0TCG.lflist.conf` into `data_dir`, each written
/// atomically.
pub fn sync(data_dir: &Path) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    let client = reqwest::blocking::Client::builder()
        .user_agent("jev-yugioh")
        .build()?;
    download(&client, CARDS_URL, &data_dir.join("cards.cdb"))?;
    sync_extra_cdbs(&client, &data_dir.join("cdb"))?;
    download(&client, STRINGS_URL, &data_dir.join("strings.conf"))?;
    let lflist_dir = data_dir.join("lflist");
    fs::create_dir_all(&lflist_dir)?;
    download(&client, BANLIST_URL, &lflist_dir.join("0TCG.lflist.conf"))?;
    Ok(())
}

fn sync_extra_cdbs(client: &reqwest::blocking::Client, cdb_dir: &Path) -> Result<()> {
    let body = client
        .get(BABEL_CONTENTS_URL)
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("listing {BABEL_CONTENTS_URL}"))?
        .bytes()?;
    let entries: Vec<GitHubContent> = serde_json::from_slice(&body)
        .with_context(|| format!("parsing listing from {BABEL_CONTENTS_URL}"))?;

    fs::create_dir_all(cdb_dir)?;
    let mut keep = HashSet::new();
    for entry in entries {
        if !is_extra_cdb(&entry.name) {
            continue;
        }
        let Some(url) = entry.download_url else {
            continue;
        };
        download(client, &url, &cdb_dir.join(&entry.name))?;
        keep.insert(entry.name);
    }

    for item in fs::read_dir(cdb_dir)? {
        let item = item?;
        if !item.file_type()?.is_file() {
            continue;
        }
        let name = item.file_name();
        let listed = name.to_str().is_some_and(|s| keep.contains(s));
        if !listed {
            fs::remove_file(item.path())?;
        }
    }
    Ok(())
}

fn download(client: &reqwest::blocking::Client, url: &str, dest: &Path) -> Result<()> {
    let bytes = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .with_context(|| format!("downloading {url}"))?
        .bytes()?;
    let tmp = dest.with_extension("tmp");
    let mut f = fs::File::create(&tmp)?;
    f.write_all(&bytes)?;
    f.sync_all()?;
    fs::rename(&tmp, dest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_extra_cdb;

    #[test]
    fn filters_extra_cdb_names() {
        assert!(is_extra_cdb("release-2026.cdb"));
        assert!(is_extra_cdb("prerelease-ocg.cdb"));
        assert!(!is_extra_cdb("cards.cdb"));
        assert!(!is_extra_cdb("release-rush.cdb"));
        assert!(!is_extra_cdb("prerelease-Rush-duel.cdb"));
        assert!(!is_extra_cdb("release-notes.txt"));
        assert!(!is_extra_cdb("../release-x.cdb"));
    }
}
