//! `hustler pc-program <the game's exe> <the PC program> [<the version's name>]`: makes the game's program into one Windows starts
//! (`hustler_pc::system::program`, docs/PC_SYSTEM.md). `hustler move-in` and `move-back`: a player of the version before moves in (`hustler_pc::move_in`).
//! The new file belongs beside `hustler_game.dll`, in which it begins, and stays on this computer: it is the player's own game.
use std::path::Path;
use std::process::ExitCode;

use hustler_pc::move_in::{self, No};
use hustler_pc::system::program;
use hustler_pc::title;

const USAGE: &str = "hustler pc-program <the game's exe> <the PC program> [<the version's name>]
hustler move-in <the folder of the version before> <the folder of this one> <its data folder> [replace]
hustler move-back <the folder of this version> <its data folder>";

fn main() -> ExitCode {
    let arguments: Vec<_> = std::env::args_os().skip(1).collect();
    let [what, rest @ ..] = &arguments[..] else { return usage() };
    match (what.to_str(), rest) {
        (Some("pc-program"), [exe, out]) => said(make(exe.as_ref(), out.as_ref(), "")),
        (Some("pc-program"), [exe, out, name]) => said(make(exe.as_ref(), out.as_ref(), &name.to_string_lossy())),
        (Some("move-in"), [old, program, data]) => moved(move_in::from(old.as_ref(), program.as_ref(), data.as_ref(), false)),
        (Some("move-in"), [old, program, data, replace]) if replace == "replace" => moved(move_in::from(old.as_ref(), program.as_ref(), data.as_ref(), true)),
        (Some("move-back"), [program, data]) => moved(move_in::back(program.as_ref(), data.as_ref())),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn said(done: Result<(), String>) -> ExitCode {
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}

/// (`MOVE.cmd` asks the player when 3 comes back, and comes again with `replace`.)
fn moved(done: Result<Vec<String>, No>) -> ExitCode {
    match done {
        Ok(lines) => {
            lines.iter().for_each(|line| println!("{line}"));
            ExitCode::SUCCESS
        }
        Err(No::Ask(what)) => {
            println!("{what}");
            ExitCode::from(3)
        }
        Err(No::Because(why)) => said(Err(why)),
    }
}

/// Writes the program, unless it is there already.
fn make(exe: &Path, out: &Path, name: &str) -> Result<(), String> {
    let of = |path: &Path, e: std::io::Error| format!("{}: {e}", path.display());
    let bytes = std::fs::read(exe).map_err(|e| of(exe, e))?;
    let hash = blake3::hash(&bytes);
    if hash.to_hex().as_str() != title::BUILD {
        return Err(format!("{} is not the build of the game this is for (its BLAKE3 is {hash}, not {})", exe.display(), title::BUILD));
    }
    let made = program::make(&bytes, *hash.as_bytes(), name, &program::windows_has)?;
    println!("asks Windows for {} functions, us for {}", made.from_windows, made.from_us);
    if std::fs::read(out).is_ok_and(|there| there == made.bytes) {
        println!("{} is up to date", out.display());
        return Ok(());
    }
    // (Whole or not at all.)
    let new = out.with_extension("new");
    std::fs::write(&new, &made.bytes).map_err(|e| of(&new, e))?;
    std::fs::rename(&new, out).map_err(|e| of(out, e))?;
    println!("wrote {} ({} bytes)", out.display(), made.bytes.len());
    Ok(())
}
