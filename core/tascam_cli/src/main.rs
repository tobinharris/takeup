//! `tascam` — a thin CLI over `tascam_core`. It dogfoods the same engine the
//! GUI will use, and is a drop-in successor to the original Python script.

use std::process::ExitCode;

use clap::{Parser, Subcommand};
use tascam_core::command::{Command as _, CommandStack, RenameSong};
use tascam_core::fs::{basename, RealFs};
use tascam_core::model::SongStatus;
use tascam_core::scan::scan_root;

const DEFAULT_ROOT: &str = "/Volumes/TASCAM_M/MTR";

#[derive(Parser)]
#[command(name = "tascam", about = "Manage TASCAM Model song files safely")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show each song folder and whether its tracks match the folder name.
    Scan {
        #[arg(default_value = DEFAULT_ROOT)]
        root: String,
    },
    /// Rename each song's tracks to match its folder (dry-run unless --apply).
    Fix {
        #[arg(default_value = DEFAULT_ROOT)]
        root: String,
        /// Actually make changes (writes a journal for undo).
        #[arg(long)]
        apply: bool,
        /// Where to write the undo journal on --apply.
        #[arg(long, default_value = "tascam_journal.json")]
        journal: String,
        /// Leave renamed files unlocked instead of re-locking them.
        #[arg(long)]
        no_relock: bool,
    },
    /// Reverse everything recorded in a journal written by `fix --apply`.
    Undo {
        #[arg(default_value = "tascam_journal.json")]
        journal: String,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> tascam_core::Result<()> {
    let cli = Cli::parse();
    let fs = RealFs;
    match cli.cmd {
        Cmd::Scan { root } => {
            // Device-aware: detect from the mount (the songs root's parent),
            // falling back to the Tascam profile for unrecognised layouts.
            let profile = tascam_core::device::detect_profile(&fs, tascam_core::fs::parent(&root));
            let songs = match profile {
                Some(p) => {
                    eprintln!("device: {} ({})", p.display().name, p.id());
                    tascam_core::scan::scan_root_with(&fs, &root, p)?
                }
                None => {
                    eprintln!("device: (unrecognised — assuming TASCAM)");
                    scan_root(&fs, &root)?
                }
            };
            for s in songs {
                let tag = match &s.status {
                    SongStatus::Ok => "OK     ".to_string(),
                    SongStatus::NeedsRename { from } => format!("RENAME ({from})"),
                    SongStatus::Dual { from } => format!("DUAL   ({from})"),
                    SongStatus::Empty => "EMPTY  ".to_string(),
                    SongStatus::Ambiguous { middles } => format!("SKIP   {middles:?}"),
                };
                println!("[{tag}] {}", s.name);
            }
        }
        Cmd::Fix {
            root,
            apply,
            journal,
            no_relock,
        } => {
            let songs = scan_root(&fs, &root)?;
            let mut stack = CommandStack::new();
            let mut changed = 0usize;

            for s in &songs {
                if !s.needs_change() {
                    continue;
                }
                let mut cmd = RenameSong::new(&s.folder, &s.name);
                cmd.relock = !no_relock;

                let plan = cmd.preview(&fs)?;
                println!("\n{} — {}", s.name, plan.summary);
                for (from, _) in &plan.moves {
                    println!("    move   {from}  ->  _rename_backup/");
                }
                for (from, to) in &plan.renames {
                    println!("    rename {from}  ->  {to}");
                }

                if apply {
                    stack.apply(&fs, &cmd)?;
                    changed += 1;
                }
            }

            if apply {
                std::fs::write(&journal, stack.to_json()?)
                    .map_err(|e| tascam_core::CoreError::io(&journal, e))?;
                println!("\nApplied changes to {changed} folder(s).");
                println!("Undo journal: {journal}");
                println!("Roll back with:  tascam undo {journal}");
            } else {
                let n = songs.iter().filter(|s| s.needs_change()).count();
                println!("\nDRY RUN — {n} folder(s) would change. Re-run with --apply.");
            }
        }
        Cmd::Undo { journal } => {
            let text = std::fs::read_to_string(&journal)
                .map_err(|e| tascam_core::CoreError::io(&journal, e))?;
            let mut stack = CommandStack::from_json(&text)?;
            let mut n = 0;
            while let Some(r) = stack.undo_last(&fs)? {
                println!("reverted: {}", basename(&r.folder));
                n += 1;
            }
            println!("Undo complete ({n} folder(s)).");
        }
    }
    Ok(())
}
