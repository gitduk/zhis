//! zhis is a plain-text shell history store for zsh with per-entry directory,
//! exit status, and duration. Entries are appended as JSON lines and fzf
//! provides the interactive picker via `zhis init`.

mod cli;
mod import;
mod inflight;
mod render;
mod store;

use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::exit;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Parser;

use cli::{die_err, die_usage, Cli, Commands, Shell};
use import::{import_history, import_jsonl};
use render::{format_row, format_running_row, preview_lines, zsh_layout_vars};
use store::{Entry, Query, Store, StoreError};

// The zsh integration is emitted by `zhis init`; see zsh/init.zsh.
const ZSH_INIT: &str = include_str!("../zsh/init.zsh");
const ZSH_ARROW_BINDS: &str = include_str!("../zsh/arrows.zsh");

fn data_path() -> PathBuf {
    if let Ok(p) = std::env::var("ZHIS_FILE") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => PathBuf::from(home).join(".local/share/zhis/history.jsonl"),
        _ => die_usage("$HOME is not set; set $ZHIS_FILE instead"),
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// The piped command text; `None` for a blank or whitespace-only read.
fn read_piped_cmd() -> Option<String> {
    let mut raw = Vec::new();
    let _ = io::stdin().lock().read_to_end(&mut raw);
    let cmd = String::from_utf8_lossy(&raw)
        .trim_end_matches('\n')
        .to_string();
    (!cmd.trim().is_empty()).then_some(cmd)
}

fn ts_or_now(ts: Option<i64>) -> i64 {
    ts.filter(|&t| t != 0).unwrap_or_else(unix_now)
}

/// Converts the caller's shell pid (`$$`) for `add`, warning and returning
/// `None` if out of range: `history.jsonl` is the system of record, so `add`
/// must not lose an entry over the in-flight bookkeeping flag.
fn usable_pid(raw: Option<i64>) -> Option<i32> {
    let raw = raw?;
    if let Some(pid) = i32::try_from(raw).ok().filter(|&p| p > 0) {
        return Some(pid);
    }
    eprintln!("zhis: ignoring --pid: not a usable process id");
    None
}

fn cmd_add(
    dir: String,
    exit_status: Option<i64>,
    ms: Option<i64>,
    ts: Option<i64>,
    pid: Option<i64>,
) {
    let Some(cmd) = read_piped_cmd() else {
        return;
    };
    let entry = Entry {
        t: ts_or_now(ts),
        d: dir,
        x: exit_status.unwrap_or(-1),
        c: cmd,
        m: ms.unwrap_or(0).max(0),
    };
    let path = data_path();
    // Clear first: the command has finished either way, and a store error must
    // not strand a record that would then show as still running.
    if let Some(pid) = usable_pid(pid) {
        inflight::end(&path, pid);
    }
    if let Err(e) = Store::new(path).append(&[entry]) {
        die_err(&e);
    }
}

/// Records a command as started. Paired with `--pid` on `add`, which clears
/// it again; see the preexec hook in `zsh/init.zsh`.
fn cmd_begin(pid: i32, dir: String, ts: Option<i64>) {
    let Some(cmd) = read_piped_cmd() else {
        return;
    };
    inflight::begin(&data_path(), pid, dir, cmd, ts_or_now(ts));
}

fn cmd_list(dir: Option<String>, limit: Option<usize>, uniq: bool) {
    let query = Query {
        dir: dir.filter(|d| !d.is_empty()),
        // `0` means unrestricted so callers can pass `--limit 0` unconditionally.
        limit: limit.filter(|&n| n > 0),
        uniq,
    };
    let path = data_path();
    // Deliberately outside `--limit`: what is running now is what the user most
    // wants to see, and there are only ever as many as there are live shells.
    let running = inflight::rows(&path, query.dir.as_deref());
    let rows = match Store::new(path).query(&query) {
        Ok(r) => r,
        Err(e) => die_err(&e),
    };
    let now = unix_now();

    let stdout = io::stdout();
    let mut w = BufWriter::new(stdout.lock());
    for row in &running {
        writeln!(w, "{}", format_running_row(row, now)).ok();
    }
    for row in &rows {
        writeln!(w, "{}", format_row(row, now)).ok();
    }
    let _ = w.flush();
}

/// The command an id names, whether it is a finished entry or a live one.
/// `None` for an id the store no longer holds; callers exit 1 on it, which is
/// how the picker learns a row went away under it.
fn command_for_id(path: PathBuf, id: &str) -> Option<String> {
    if inflight::parse_id(id).is_some() {
        return inflight::get(&path, id);
    }
    match Store::new(path).get(id) {
        Ok(entry) => Some(entry.c),
        Err(StoreError::EntryNotFound) => None,
        Err(e) => die_err(&e),
    }
}

fn cmd_get(id: &str) {
    match command_for_id(data_path(), id) {
        Some(cmd) => println!("{cmd}"),
        None => exit(1),
    }
}

/// How tall a preview the picker must open for a row, asked on every focus;
/// see the fit transform in `zsh/init.zsh`. Exit 1 means "show no preview".
/// `--count` is the folded row's `" ×N"` field; the picker passes `{5}`, which
/// fzf hands over with ANSI stripped and the space trimmed.
fn cmd_fit(id: &str, cols: Option<&str>, count: Option<&str>) {
    let cols = cols.and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let count = count
        .and_then(|v| {
            let v = v.trim();
            v.strip_prefix('×').unwrap_or(v).parse::<usize>().ok()
        })
        .unwrap_or(0);
    match command_for_id(data_path(), id).and_then(|cmd| preview_lines(&cmd, cols, count)) {
        Some(n) => println!("{n}"),
        None => exit(1),
    }
}

fn cmd_delete(id: &str, all: bool) {
    // A running command is not the picker's to delete: the record clears itself
    // when the command ends, and removing it would not stop the process.
    if inflight::parse_id(id).is_some() {
        return;
    }
    if let Err(e) = Store::new(data_path()).delete(id, all) {
        die_err(&e);
    }
}

fn cmd_import(file: &Path) {
    let n = match import_history(file, &Store::new(data_path())) {
        Ok(n) => n,
        Err(e) => die_err(&e),
    };
    println!("imported {n} entries");
}

fn cmd_import_jsonl(file: Option<&Path>) {
    let store = Store::new(data_path());
    let result = match file {
        Some(path) => File::open(path)
            .map_err(StoreError::from)
            .and_then(|f| import_jsonl(io::BufReader::new(f), &store)),
        None => import_jsonl(io::BufReader::new(io::stdin().lock()), &store),
    };
    match result {
        Ok(n) => println!("imported {n} entries"),
        Err(e) => die_err(&e),
    }
}

fn cmd_init(shell: Shell, no_arrow_binds: bool) {
    match shell {
        Shell::Zsh => {
            print!("{}", zsh_layout_vars());
            print!("{ZSH_INIT}");
            if !no_arrow_binds {
                print!("{ZSH_ARROW_BINDS}");
            }
        }
    }
}

fn main() {
    let cli = Cli::parse();
    match cli.command {
        Commands::Init {
            shell,
            no_arrow_binds,
        } => cmd_init(shell, no_arrow_binds),
        Commands::List { dir, limit, uniq } => cmd_list(dir, limit, uniq),
        Commands::Import { file } => cmd_import(&file),
        Commands::ImportJsonl { file } => cmd_import_jsonl(file.as_deref()),
        Commands::Begin { pid, dir, ts } => cmd_begin(pid, dir, ts),
        Commands::Add {
            dir,
            exit,
            ms,
            ts,
            pid,
        } => cmd_add(dir, exit, ms, ts, pid),
        Commands::Get { id } => cmd_get(&id),
        Commands::Fit { id, cols, count } => cmd_fit(&id, cols.as_deref(), count.as_deref()),
        Commands::Delete { id, all } => cmd_delete(&id, all),
    }
}
