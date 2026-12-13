use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

pub const CARDS_URL: &str = "https://github.com/ProjectIgnis/BabelCDB/raw/master/cards.cdb";
pub const BANLIST_URL: &str =
    "https://raw.githubusercontent.com/ProjectIgnis/LFLists/master/0TCG.lflist.conf";

/// Downloads `cards.cdb` and `lflist/0TCG.lflist.conf` into `data_dir`, each written atomically.
pub fn sync(data_dir: &Path) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    let client = reqwest::blocking::Client::builder()
        .user_agent("yugioh-algo")
        .build()?;
    download(&client, CARDS_URL, &data_dir.join("cards.cdb"))?;
    let lflist_dir = data_dir.join("lflist");
    fs::create_dir_all(&lflist_dir)?;
    download(&client, BANLIST_URL, &lflist_dir.join("0TCG.lflist.conf"))?;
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
