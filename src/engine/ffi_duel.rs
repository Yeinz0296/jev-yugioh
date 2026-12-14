//! The only place in the crate that calls ocgcore. Every `unsafe` block states
//! the invariant it relies on.
#![allow(unsafe_code)]

use super::board::Board;
use super::decision::decision_message_name;
use super::{split_messages, DuelEngine, DuelSetup, EngineError, RawMessage};
use crate::data::cards::{CardDb, CardId};
use crate::data::deck::ScriptDir;
use anyhow::{bail, Context, Result};
use ocg_sys as sys;
use rand_chacha::rand_core::{RngCore, SeedableRng};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

const STARTING_LP: u32 = 8000;
const STARTING_DRAW: u32 = 5;
const DRAW_PER_TURN: u32 = 1;
const BASE_SCRIPTS: [&str; 2] = ["constant.lua", "utility.lua"];

/// Per-duel state the engine callbacks reach through their payload pointer.
/// Boxed by `EngineDuel` so its address is stable for the duel's whole life.
struct Ctx<'a> {
    db: &'a CardDb,
    scripts: &'a ScriptDir,
    /// 0-terminated setcode arrays handed to the engine, keyed by card code,
    /// freed in `card_reader_done`.
    setcodes: RefCell<HashMap<u32, Box<[u16]>>>,
    logs: RefCell<Vec<String>>,
}

impl Ctx<'_> {
    fn fill(&self, code: u32, data: &mut sys::OCG_CardData) {
        let Some(card) = self.db.get(CardId(code)) else {
            return;
        };
        data.code = code;
        data.alias = card.alias.map_or(0, |a| a.0);
        data.type_ = card.kind;
        data.level = card.level;
        data.attribute = card.attribute;
        data.race = card.race;
        data.attack = card.attack;
        data.defense = card.defense;
        data.lscale = card.lscale;
        data.rscale = card.rscale;
        data.link_marker = card.link_marker;
        if !card.setcodes.is_empty() {
            let mut codes: Box<[u16]> = card.setcodes.iter().copied().chain([0]).collect();
            data.setcodes = codes.as_mut_ptr();
            self.setcodes.borrow_mut().insert(code, codes);
        }
    }

    fn done(&self, data: &sys::OCG_CardData) {
        self.setcodes.borrow_mut().remove(&data.code);
    }

    fn log(&self, text: String) {
        self.logs.borrow_mut().push(text);
    }
}

/// Owns a heap `Ctx` through a raw pointer, so the payload pointers the
/// engine holds are never invalidated by moving or reborrowing a `Box`.
struct CtxHandle<'a>(NonNull<Ctx<'a>>);

impl<'a> CtxHandle<'a> {
    fn new(ctx: Ctx<'a>) -> CtxHandle<'a> {
        CtxHandle(NonNull::from(Box::leak(Box::new(ctx))))
    }

    fn payload(&self) -> *mut c_void {
        self.0.as_ptr() as *mut c_void
    }

    fn get(&self) -> &Ctx<'a> {
        // SAFETY: the pointer came from `Box::leak` and is freed only in
        // `Drop`; all access (here and in callbacks) is through shared refs.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for CtxHandle<'_> {
    fn drop(&mut self) {
        // SAFETY: the pointer came from `Box::leak` and is freed exactly once,
        // here. `EngineDuel` destroys the duel (the only other holder of the
        // pointer) before its fields drop.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

/// A live ocgcore Duel. Dropping it destroys the engine duel.
pub struct EngineDuel<'a> {
    duel: NonNull<c_void>,
    ctx: CtxHandle<'a>,
    ended: bool,
}

impl<'a> EngineDuel<'a> {
    /// Checks both Decks are playable, creates the duel, loads the base
    /// scripts, adds the cards and starts the duel.
    pub fn new(setup: DuelSetup<'a>) -> Result<EngineDuel<'a>> {
        for (i, deck) in setup.decks.iter().enumerate() {
            let problems = deck.check_playable(setup.db, setup.scripts);
            if !problems.is_empty() {
                bail!("deck {i} is not playable: {problems:?}");
            }
        }

        let ctx = CtxHandle::new(Ctx {
            db: setup.db,
            scripts: setup.scripts,
            setcodes: RefCell::new(HashMap::new()),
            logs: RefCell::new(Vec::new()),
        });
        let payload = ctx.payload();
        let mut rng = rand_chacha::ChaCha8Rng::seed_from_u64(setup.seed);
        let player = sys::OCG_Player {
            startingLP: STARTING_LP,
            startingDrawCount: STARTING_DRAW,
            drawCountPerTurn: DRAW_PER_TURN,
        };
        let options = sys::OCG_DuelOptions {
            seed: std::array::from_fn(|_| rng.next_u64()),
            flags: u64::from(sys::DUEL_MODE_MR5),
            team1: player,
            team2: player,
            cardReader: Some(card_reader),
            payload1: payload,
            scriptReader: Some(script_reader),
            payload2: payload,
            logHandler: Some(log_handler),
            payload3: payload,
            cardReaderDone: Some(card_reader_done),
            payload4: payload,
            enableUnsafeLibraries: 0,
        };

        let mut raw: sys::OCG_Duel = std::ptr::null_mut();
        // SAFETY: `raw` and `options` are valid for the call. The payloads point
        // into `ctx`, which `EngineDuel` keeps alive until after `OCG_DestroyDuel`.
        let status = unsafe { sys::OCG_CreateDuel(&mut raw, &options) };
        let duel = match NonNull::new(raw) {
            Some(d) if status == sys::OCG_DuelCreationStatus_OCG_DUEL_CREATION_SUCCESS as c_int => {
                d
            }
            _ => bail!("ocgcore could not create the duel (status {status})"),
        };
        // From here on `Drop` destroys the duel on every error path.
        let mut this = EngineDuel {
            duel,
            ctx,
            ended: false,
        };

        for name in BASE_SCRIPTS {
            let bytes = this
                .ctx
                .get()
                .scripts
                .read(name)
                .with_context(|| format!("missing base script {name}"))?;
            if !load_script(this.duel.as_ptr(), name, &bytes) {
                bail!("ocgcore failed to load {name}: {:?}", this.logs());
            }
        }

        for (team, deck) in setup.decks.iter().enumerate() {
            let piles = [
                (&deck.main, sys::LOCATION_DECK),
                (&deck.extra, sys::LOCATION_EXTRA),
            ];
            for (ids, loc) in piles {
                for id in ids.iter() {
                    this.add_card(team as u8, id.0, loc);
                }
            }
        }
        // SAFETY: `this.duel` is a live duel created above.
        unsafe { sys::OCG_StartDuel(this.duel.as_ptr()) };
        Ok(this)
    }

    fn add_card(&mut self, team: u8, code: u32, loc: u32) {
        let info = sys::OCG_NewCardInfo {
            team,
            duelist: 0,
            code,
            con: team,
            loc,
            seq: 0,
            pos: sys::POS_FACEDOWN_DEFENSE,
        };
        // SAFETY: `self.duel` is live and `info` is valid for the call; the
        // engine copies it.
        unsafe { sys::OCG_DuelNewCard(self.duel.as_ptr(), &info) };
    }

    /// Runs the engine until it awaits a response or the duel ends and
    /// returns every message produced on the way.
    pub fn process(&mut self) -> Result<Vec<RawMessage>> {
        if self.ended {
            bail!("the duel has ended");
        }
        let mut out = Vec::new();
        loop {
            // SAFETY: `self.duel` is live; `&mut self` rules out concurrent calls.
            let status = unsafe { sys::OCG_DuelProcess(self.duel.as_ptr()) } as sys::OCG_DuelStatus;
            let msgs = split_messages(&self.message_buffer())?;
            capture(&msgs);
            out.extend(msgs);
            match status {
                sys::OCG_DuelStatus_OCG_DUEL_STATUS_CONTINUE => continue,
                sys::OCG_DuelStatus_OCG_DUEL_STATUS_AWAITING => break,
                sys::OCG_DuelStatus_OCG_DUEL_STATUS_END => {
                    self.ended = true;
                    break;
                }
                other => bail!("unknown ocgcore duel status {other}"),
            }
        }
        Ok(out)
    }

    fn message_buffer(&mut self) -> Vec<u8> {
        let mut len: u32 = 0;
        // SAFETY: `self.duel` is live and `len` is a valid out-pointer.
        let ptr = unsafe { sys::OCG_DuelGetMessage(self.duel.as_ptr(), &mut len) };
        if ptr.is_null() || len == 0 {
            return Vec::new();
        }
        // SAFETY: the engine returns its internal buffer of `len` bytes, valid
        // until the next call into the duel; we copy it out before any such call.
        unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }.to_vec()
    }

    /// Sends the response to the engine's last decision request.
    pub fn respond(&mut self, bytes: &[u8]) {
        // SAFETY: `self.duel` is live and `bytes` is valid for `len` bytes; the
        // engine copies them (and reads nothing when `len` is 0).
        unsafe {
            sys::OCG_DuelSetResponse(
                self.duel.as_ptr(),
                bytes.as_ptr() as *const c_void,
                bytes.len() as u32,
            )
        };
    }

    /// Returns the raw query buffer for `(player, location, flags)` from
    /// `OCG_DuelQueryLocation`, copied out before returning.
    pub fn query_location(&self, player: u8, location: u32, flags: u32) -> Vec<u8> {
        let info = sys::OCG_QueryInfo {
            flags,
            con: player,
            loc: location,
            seq: 0,
            overlay_seq: 0,
        };
        let mut len: u32 = 0;
        // SAFETY: `self.duel` is live and `EngineDuel` is `!Sync`, so no
        // concurrent call mutates ocgcore's internal query buffer; we copy
        // `len` bytes out into an owned `Vec<u8>` before returning.
        let ptr = unsafe { sys::OCG_DuelQueryLocation(self.duel.as_ptr(), &mut len, &info) };
        if ptr.is_null() || len == 0 {
            return Vec::new();
        }
        // SAFETY: ocgcore returns its internal buffer of `len` bytes, valid
        // until the next call into the duel.
        unsafe { std::slice::from_raw_parts(ptr as *const u8, len as usize) }.to_vec()
    }

    pub fn is_ended(&self) -> bool {
        self.ended
    }

    /// Log lines the engine produced so far (script errors and debug output).
    pub fn logs(&self) -> Vec<String> {
        self.ctx.get().logs.borrow().clone()
    }
}

impl DuelEngine for EngineDuel<'_> {
    fn process(&mut self) -> std::result::Result<Vec<RawMessage>, EngineError> {
        EngineDuel::process(self).map_err(EngineError::Other)
    }

    fn respond(&mut self, bytes: &[u8]) {
        EngineDuel::respond(self, bytes);
    }

    fn is_ended(&self) -> bool {
        EngineDuel::is_ended(self)
    }

    fn board(&mut self) -> std::result::Result<Board, EngineError> {
        Board::read(self).map_err(EngineError::Other)
    }
}

impl Drop for EngineDuel<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.duel` was created by `OCG_CreateDuel` and is destroyed
        // exactly once, here. `self.ctx` is freed only after this body, so
        // callbacks fired during destruction still see a live payload.
        unsafe { sys::OCG_DestroyDuel(self.duel.as_ptr()) };
    }
}

/// When `YGO_CAPTURE=dir` is set, writes every decision message (its id byte
/// then its body) to `dir/<name>_<n>.bin`, never overwriting a file. For
/// collecting test fixtures; does nothing when the variable is unset.
fn capture(msgs: &[RawMessage]) {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let Some(dir) = DIR.get_or_init(|| std::env::var_os("YGO_CAPTURE").map(PathBuf::from)) else {
        return;
    };
    for msg in msgs {
        let Some(name) = decision_message_name(msg.kind) else {
            continue;
        };
        let mut bytes = vec![msg.kind];
        bytes.extend_from_slice(&msg.body);
        loop {
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("{name}_{n}.bin"));
            let file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path);
            match file {
                Ok(mut f) => {
                    if let Err(e) = std::io::Write::write_all(&mut f, &bytes) {
                        eprintln!("YGO_CAPTURE: writing {}: {e}", path.display());
                    }
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    eprintln!("YGO_CAPTURE: creating {}: {e}", path.display());
                    break;
                }
            }
        }
    }
}

/// Loads a Lua script into the duel. Returns whether it loaded and ran.
fn load_script(duel: sys::OCG_Duel, name: &str, bytes: &[u8]) -> bool {
    let (Ok(cname), Ok(len)) = (CString::new(name), u32::try_from(bytes.len())) else {
        return false;
    };
    // SAFETY: `duel` is a live duel (the caller's handle, or the one ocgcore
    // passed to `script_reader`); `bytes` is valid for `len` bytes and `cname`
    // is NUL-terminated, both for the whole call.
    unsafe { sys::OCG_LoadScript(duel, bytes.as_ptr() as *const c_char, len, cname.as_ptr()) != 0 }
}

/// # Safety
/// `payload` must point to the live `Ctx` of the duel and `data` to a valid,
/// writable `OCG_CardData`, as ocgcore guarantees for `cardReader`.
unsafe extern "C" fn card_reader(payload: *mut c_void, code: u32, data: *mut sys::OCG_CardData) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: see the function's contract; `Ctx` is only read through `&`.
        let (ctx, data) = unsafe { (&*(payload as *const Ctx), &mut *data) };
        ctx.fill(code, data);
    }));
}

/// # Safety
/// `payload` must point to the live `Ctx` of the duel and `data` to the
/// `OCG_CardData` the reader filled.
unsafe extern "C" fn card_reader_done(payload: *mut c_void, data: *mut sys::OCG_CardData) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: see the function's contract.
        let (ctx, data) = unsafe { (&*(payload as *const Ctx), &*data) };
        ctx.done(data);
    }));
}

/// # Safety
/// `payload` must point to the live `Ctx` of the duel, `duel` must be that
/// duel and `name` a NUL-terminated string.
unsafe extern "C" fn script_reader(
    payload: *mut c_void,
    duel: sys::OCG_Duel,
    name: *const c_char,
) -> c_int {
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: see the function's contract.
        let (ctx, name) = unsafe { (&*(payload as *const Ctx), CStr::from_ptr(name)) };
        let Ok(name) = name.to_str() else { return 0 };
        // Script names are bare file names; never leave the script directory.
        if name.contains(['/', '\\']) || name.contains("..") {
            return 0;
        }
        match ctx.scripts.read(name) {
            Some(bytes) => c_int::from(load_script(duel, name, &bytes)),
            None => 0,
        }
    }))
    .unwrap_or(0)
}

/// # Safety
/// `payload` must point to the live `Ctx` of the duel and `text` be null or
/// a NUL-terminated string.
unsafe extern "C" fn log_handler(payload: *mut c_void, text: *const c_char, kind: c_int) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: see the function's contract.
        let ctx = unsafe { &*(payload as *const Ctx) };
        let text = if text.is_null() {
            String::new()
        } else {
            // SAFETY: non-null `text` is NUL-terminated per the contract.
            unsafe { CStr::from_ptr(text) }
                .to_string_lossy()
                .into_owned()
        };
        ctx.log(format!("[{kind}] {text}"));
    }));
}
