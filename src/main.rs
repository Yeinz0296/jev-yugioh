use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use jev_yugioh::data::banlist::Banlist;
use jev_yugioh::data::cards::{CardDb, CardId};
use jev_yugioh::data::deck::{Deck, DeckProblem, ScriptDir};
use jev_yugioh::data::meta_decks::{self, MetaDeck};
use jev_yugioh::data::sync;
use jev_yugioh::duel::{
    play_duel_with_engine, DuelOutcome, DuelRecord, DuelResult, DuelStart, RunMeta,
};
use jev_yugioh::engine::ThreadedEngine;
use jev_yugioh::pilot::{GreedyPilot, Pilot};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Parser)]
#[command(name = "ygo", about = "Yu-Gi-Oh deck builder and duel simulator")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Download and scrape data
    Data {
        #[command(subcommand)]
        command: DataCmd,
    },
    /// Play one Duel between two Decks
    Duel(DuelArgs),
}

#[derive(Subcommand)]
enum DataCmd {
    /// Download the card database and banlist
    Sync {
        #[arg(long, default_value = "data")]
        data: PathBuf,
    },
    /// Scrape Meta Decks into data/meta_decks.jsonl
    Scrape {
        #[arg(long, default_value = "data")]
        data: PathBuf,
        /// Refetch pages that are already cached
        #[arg(long)]
        refresh: bool,
    },
    /// Write one scraped Meta Deck as a .ydk file
    ExportMeta {
        #[arg(long, default_value = "data")]
        data: PathBuf,
        /// Zero-based line number in meta_decks.jsonl
        #[arg(long)]
        index: usize,
        #[arg(long)]
        out: PathBuf,
    },
}

#[derive(clap::Args)]
struct DuelArgs {
    #[arg(long)]
    first: PathBuf,
    #[arg(long)]
    second: PathBuf,
    #[arg(long, default_value_t = 1)]
    seed: u64,
    #[arg(long, default_value = "data")]
    data: PathBuf,
    #[arg(long, default_value = "vendor/CardScripts")]
    scripts: PathBuf,
    /// JSONL log path (default runs/<unix-time>-seed<N>.jsonl)
    #[arg(long)]
    log: Option<PathBuf>,
    /// Abort the Duel and exit 2 if a single engine call runs longer than this many seconds
    #[arg(long, default_value_t = 60)]
    timeout: u64,
    /// Skip banlist, size and copy-count legality (playability is still required)
    #[arg(long)]
    no_banlist: bool,
}

fn main() {
    let code = match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            1
        }
    };
    exit(code);
}

fn run(cli: Cli) -> Result<i32> {
    match cli.command {
        Cmd::Data { command } => {
            match command {
                DataCmd::Sync { data } => {
                    sync::sync(&data)?;
                    println!("synced card database and banlist into {}", data.display());
                }
                DataCmd::Scrape { data, refresh } => {
                    let report = meta_decks::scrape(&data, refresh)?;
                    println!("{report:#?}");
                }
                DataCmd::ExportMeta { data, index, out } => export_meta(&data, index, &out)?,
            }
            Ok(0)
        }
        Cmd::Duel(args) => duel(args),
    }
}

fn export_meta(data: &Path, index: usize, out: &Path) -> Result<()> {
    let path = data.join("meta_decks.jsonl");
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let Some(line) = text.lines().nth(index) else {
        bail!(
            "no Meta Deck at index {index} ({} decks)",
            text.lines().count()
        );
    };
    let deck: MetaDeck = serde_json::from_str(line).context("parsing Meta Deck")?;
    fs::write(out, deck.deck.to_ydk())?;
    println!(
        "wrote {} ({}) to {}",
        deck.name,
        deck.deck_num,
        out.display()
    );
    Ok(())
}

fn load_deck(path: &Path) -> Result<Deck> {
    let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Deck::from_ydk(&text).with_context(|| format!("parsing {}", path.display()))
}

fn duel(args: DuelArgs) -> Result<i32> {
    let decks = [load_deck(&args.first)?, load_deck(&args.second)?];
    let db = Arc::new(CardDb::open_dir(&args.data).context("opening the card database")?);
    if !args.scripts.join("constant.lua").is_file() {
        bail!(
            "{} is not a card scripts directory (no constant.lua); pass --scripts",
            args.scripts.display()
        );
    }
    let scripts = Arc::new(ScriptDir::new(&args.scripts));
    let banlist = if args.no_banlist {
        None
    } else {
        let path = args.data.join("lflist/0TCG.lflist.conf");
        let text =
            fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
        Some(Banlist::parse(&text)?)
    };

    let mut illegal = false;
    for (deck, path) in decks.iter().zip([&args.first, &args.second]) {
        let problems: Vec<DeckProblem> = match &banlist {
            Some(b) => deck.check(&db, b, &scripts),
            None => deck.check_playable(&db, &scripts),
        };
        for p in &problems {
            eprintln!("{}: {p}", path.display());
        }
        illegal |= !problems.is_empty();
    }
    if illegal {
        return Ok(1);
    }

    let log_path = match args.log {
        Some(p) => p,
        None => {
            fs::create_dir_all("runs")?;
            let ts = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            PathBuf::from(format!("runs/{ts}-seed{}.jsonl", args.seed))
        }
    };
    if let Some(dir) = log_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }

    let mut a = GreedyPilot::new(&db);
    let mut b = GreedyPilot::new(&db);
    let pilot_names = [a.name().to_string(), b.name().to_string()];
    let run_meta = RunMeta {
        first: args.first,
        second: args.second,
        seed: args.seed,
        pilots: pilot_names.clone(),
    };
    let duel_start = DuelStart {
        seed: args.seed,
        deck_sizes: [
            (decks[0].main.len(), decks[0].extra.len()),
            (decks[1].main.len(), decks[1].extra.len()),
        ],
        pilots: pilot_names,
    };
    let known: Vec<CardId> = decks
        .iter()
        .flat_map(|d| d.main.iter().chain(&d.extra).copied())
        .collect();

    let record = DuelRecord::start(File::create(&log_path)?, Some(&run_meta), &duel_start)?;
    let engine = ThreadedEngine::spawn_duel(
        Duration::from_secs(args.timeout),
        Arc::clone(&db),
        Arc::clone(&scripts),
        decks,
        args.seed,
    );
    let (result, _) = play_duel_with_engine(engine, &db, known, [&mut a, &mut b], record)?;
    print_result(&result, &log_path);
    Ok(match result.outcome {
        DuelOutcome::Aborted { .. } => 2,
        _ => 0,
    })
}

fn print_result(result: &DuelResult, log_path: &Path) {
    let outcome = match &result.outcome {
        DuelOutcome::Win { winner, .. } => format!("winner player {winner}"),
        DuelOutcome::Draw => "draw".to_string(),
        DuelOutcome::Aborted { reason } => format!("aborted ({reason})"),
    };
    println!(
        "result: {outcome}; turns {}; decisions {}; log {}",
        result.turns,
        result.decisions,
        log_path.display()
    );
}
