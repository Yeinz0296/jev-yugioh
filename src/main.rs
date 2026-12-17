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
use jev_yugioh::jev::{
    estimate, Budget, BudgetedJev, FakeJev, HttpJev, JevApi, JevRequest, JevResponse, MODEL,
};
use jev_yugioh::pilot::{teacher_log_path, GreedyPilot, JevPilot, Pilot, PilotProfile, TeacherLog};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::sync::{Arc, Mutex};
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
    /// Pilots for player 0 and player 1: <a>,<b> where each is greedy or jev
    #[arg(long, default_value = "greedy,greedy")]
    pilots: String,
    /// Pilot Profile for every Jev side: sharp or casual
    #[arg(long, default_value = "sharp")]
    profile: String,
    /// Maximum USD spend across all Jev calls (required when a Jev Pilot plays)
    #[arg(long)]
    cap: Option<f64>,
    /// Print the estimated USD cost for this Duel and exit 0 without playing
    #[arg(long)]
    estimate: bool,
    /// Write per-side Teacher Logs of exact Jev requests and full answers alongside the Duel log
    #[arg(long)]
    teacher_log: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PilotKind {
    Greedy,
    Jev,
}

enum CliJev {
    Http(HttpJev),
    Fake(FakeJev),
}

struct SharedJev(Arc<Mutex<CliJev>>);

impl JevApi for SharedJev {
    fn ask(&mut self, req: &JevRequest) -> Result<JevResponse> {
        let mut guard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *guard {
            CliJev::Http(h) => h.ask(req),
            CliJev::Fake(f) => f.ask(req),
        }
    }
}

fn parse_pilots(spec: &str) -> Result<[PilotKind; 2]> {
    let parts: Vec<&str> = spec.split(',').collect();
    if parts.len() != 2 {
        bail!("--pilots must be '<a>,<b>' (each 'greedy' or 'jev'), got '{spec}'");
    }
    let parse_one = |s: &str| -> Result<PilotKind> {
        match s.trim() {
            "greedy" => Ok(PilotKind::Greedy),
            "jev" => Ok(PilotKind::Jev),
            other => bail!("unknown pilot '{other}' in --pilots (expected 'greedy' or 'jev')"),
        }
    };
    Ok([parse_one(parts[0])?, parse_one(parts[1])?])
}

fn format_usd_cap(usd: f64) -> String {
    let s = format!("{usd:.6}");
    let trimmed = s.trim_end_matches('0');
    let dot = trimmed.find('.').unwrap_or(trimmed.len());
    let decimals = trimmed.len().saturating_sub(dot + 1);
    if decimals < 2 {
        format!("{usd:.2}")
    } else {
        trimmed.to_string()
    }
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

fn build_jev_client() -> Result<CliJev> {
    // Test-only seam: YGO_FAKE_JEV=<path to JSONL of scripted Jev responses>
    // replaces HttpJev with FakeJev so CLI tests can verify --cap, spend output,
    // and exit code 2 end-to-end without network access.
    if let Some(fake_path) = std::env::var("YGO_FAKE_JEV")
        .ok()
        .filter(|s| !s.trim().is_empty())
    {
        return Ok(CliJev::Fake(FakeJev::from_jsonl(Path::new(&fake_path))?));
    }
    Ok(CliJev::Http(HttpJev::from_env()?))
}

fn duel(args: DuelArgs) -> Result<i32> {
    let pilot_kinds = parse_pilots(&args.pilots)?;
    let profile = PilotProfile::by_name(&args.profile)?;
    if let Some(cap) = args.cap {
        if !cap.is_finite() || cap < 0.0 {
            bail!("--cap must be a non-negative finite USD amount");
        }
    }
    let jev_sides = pilot_kinds.iter().filter(|&&k| k == PilotKind::Jev).count();
    if args.teacher_log && jev_sides == 0 {
        bail!("--teacher-log requires at least one Jev Pilot");
    }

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

    let est = estimate::duel_cost_usd(jev_sides);

    if args.estimate {
        match args.cap {
            Some(cap) => println!(
                "estimate: ${est:.4} for this duel (cap ${})",
                format_usd_cap(cap)
            ),
            None => println!("estimate: ${est:.4} for this duel"),
        }
        return Ok(0);
    }

    let jev_state = if jev_sides > 0 {
        let Some(cap) = args.cap else {
            bail!("--cap is required when a Jev Pilot plays");
        };
        let cap_str = format_usd_cap(cap);
        println!("estimate: ${est:.4} for this duel (cap ${cap_str})");
        if est > cap {
            bail!("estimate: ${est:.4} for this duel exceeds cap ${cap_str}");
        }
        let api = Arc::new(Mutex::new(build_jev_client()?));
        let budget = Arc::new(Mutex::new(Budget::new(cap)));
        Some((api, budget, cap))
    } else {
        None
    };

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

    let mut teacher_logs: [Option<TeacherLog<File>>; 2] = [None, None];
    if args.teacher_log {
        for (side, slot) in teacher_logs.iter_mut().enumerate() {
            if pilot_kinds[side] == PilotKind::Jev {
                let path = teacher_log_path(&log_path, side as u8);
                let file =
                    File::create(&path).with_context(|| format!("creating {}", path.display()))?;
                *slot = Some(TeacherLog::start(file, args.seed));
            }
        }
    }

    let make_pilot = |side: usize| -> Box<dyn Pilot + '_> {
        match pilot_kinds[side] {
            PilotKind::Greedy => Box::new(GreedyPilot::new(&db)),
            PilotKind::Jev => {
                let (api, budget, _) = jev_state.as_ref().expect("jev state");
                let budgeted = BudgetedJev::new(SharedJev(Arc::clone(api)), Arc::clone(budget));
                let side_seed = args.seed ^ 0x9E37_79B9u64.wrapping_mul((side as u64) + 1);
                let mut pilot = JevPilot::new(budgeted, &db, profile.clone(), side_seed);
                if let Some(log) = &teacher_logs[side] {
                    pilot = pilot.with_teacher_sink(log.sink());
                }
                Box::new(pilot)
            }
        }
    };
    let mut p0 = make_pilot(0);
    let mut p1 = make_pilot(1);
    let pilot_names = [p0.name().to_string(), p1.name().to_string()];

    let run_meta = RunMeta {
        first: args.first,
        second: args.second,
        seed: args.seed,
        pilots: pilot_names.clone(),
        profile: (jev_sides > 0).then(|| profile.name.clone()),
        model: (jev_sides > 0).then(|| MODEL.to_string()),
        cap_usd: jev_state.as_ref().map(|(_, _, cap)| *cap),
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
    let (result, _) = play_duel_with_engine(engine, &db, known, [&mut *p0, &mut *p1], record)?;
    for log in teacher_logs.into_iter().flatten() {
        log.finish(&result)?;
    }

    let spend = jev_state.as_ref().map(|(_, budget, cap)| {
        let spent = budget.lock().unwrap_or_else(|e| e.into_inner()).spent_usd();
        (spent, *cap)
    });
    print_result(&result, &log_path, spend);

    Ok(match result.outcome {
        DuelOutcome::Aborted { .. } => 2,
        _ => 0,
    })
}

fn print_result(result: &DuelResult, log_path: &Path, spend: Option<(f64, f64)>) {
    let outcome = match &result.outcome {
        DuelOutcome::Win { winner, .. } => format!("winner player {winner}"),
        DuelOutcome::Draw => "draw".to_string(),
        DuelOutcome::Aborted { reason } => format!("aborted ({reason})"),
    };
    if let Some((spent, cap)) = spend {
        println!("spent: ${spent:.4} of ${} cap", format_usd_cap(cap));
        println!(
            "result: {outcome}; turns {}; decisions {}; spent_usd {spent:.6}; log {}",
            result.turns,
            result.decisions,
            log_path.display()
        );
    } else {
        println!(
            "result: {outcome}; turns {}; decisions {}; log {}",
            result.turns,
            result.decisions,
            log_path.display()
        );
    }
}
