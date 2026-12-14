use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use jev_yugioh::data::banlist::Banlist;
use jev_yugioh::data::cards::CardDb;
use jev_yugioh::data::deck::{Deck, DeckProblem, ScriptDir};
use jev_yugioh::data::meta_decks::{self, MetaDeck};
use jev_yugioh::data::sync;
use jev_yugioh::duel::{play_duel, DuelOutcome, DuelResult};
use jev_yugioh::engine::DuelSetup;
use jev_yugioh::pilot::GreedyPilot;
use jev_yugioh::watchdog::{Claim, ClaimingLog, Watchdog};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{LineWriter, Write};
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
    /// Abort the Duel and exit 2 if the engine has not finished after this many seconds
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
    let db = CardDb::open(&args.data.join("cards.cdb")).context("opening the card database")?;
    if !args.scripts.join("constant.lua").is_file() {
        bail!(
            "{} is not a card scripts directory (no constant.lua); pass --scripts",
            args.scripts.display()
        );
    }
    let scripts = ScriptDir::new(&args.scripts);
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
    File::create(&log_path)?;
    let claim = Arc::new(Claim::default());
    let mut log = ClaimingLog::new(
        LineWriter::new(
            // Append mode, like the watchdog's handle, so neither writer
            // overwrites the other's bytes.
            OpenOptions::new().append(true).open(&log_path)?,
        ),
        claim.clone(),
    );
    let run_line = json!({"run": {
        "first": args.first, "second": args.second, "seed": args.seed,
        "pilots": ["greedy", "greedy"],
    }});
    serde_json::to_writer(&mut log, &run_line)?;
    log.write_all(b"\n")?;

    // The engine can hang inside OCG_DuelProcess and cannot be interrupted, so
    // a timer thread records the abort, reports, and ends the process. The
    // claim guarantees exactly one `duel_end` line: whoever claims first owns
    // the ending, and the loser does nothing (the Duel loop's write fails).
    let wd_log = log_path.clone();
    let wd_claim = claim.clone();
    let watchdog = Watchdog::arm(Duration::from_secs(args.timeout), move || {
        if !wd_claim.claim_for_watchdog() {
            return;
        }
        let result = timeout_result(&wd_log);
        if let Ok(mut f) = OpenOptions::new().append(true).open(&wd_log) {
            let _ = writeln!(f, "{}", json!({"duel_end": result}));
        }
        print_result(&result, &wd_log);
        exit(2);
    });

    let mut a = GreedyPilot::new(&db);
    let mut b = GreedyPilot::new(&db);
    let played = play_duel(
        DuelSetup {
            db: &db,
            scripts: &scripts,
            decks: [&decks[0], &decks[1]],
            seed: args.seed,
        },
        [&mut a, &mut b],
        &mut log,
    );
    if claim.watchdog_won() {
        // The watchdog is writing the result and will exit the process.
        loop {
            std::thread::park();
        }
    }
    let result = played?;
    watchdog.disarm();
    log.flush()?;
    print_result(&result, &log_path);
    Ok(match result.outcome {
        DuelOutcome::Aborted { .. } => 2,
        _ => 0,
    })
}

/// The result for a Duel the watchdog cut off, with the turn and decision
/// counts recovered from the log written so far.
fn timeout_result(log_path: &Path) -> DuelResult {
    let (mut turns, mut decisions) = (0u32, 0u32);
    if let Ok(text) = fs::read_to_string(log_path) {
        for v in text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        {
            if v.get("pilot").is_some() {
                decisions += 1;
                turns = turns.max(v["turn"].as_u64().unwrap_or(0) as u32);
            }
        }
    }
    DuelResult {
        outcome: DuelOutcome::Aborted {
            reason: "engine timeout".into(),
        },
        turns,
        decisions,
    }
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
