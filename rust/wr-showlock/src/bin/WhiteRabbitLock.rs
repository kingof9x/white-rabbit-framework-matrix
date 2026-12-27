//! WhiteRabbitLock.exe: Show Lock's lock screen and walk-away camera watcher, started by White Rabbit
//! (WhiteRabbit.exe) as separate processes so a crash in either can't take White Rabbit down.
//!
//! - `--overlay <White Rabbit pid>`: the lock screen.
//! - `--away <White Rabbit pid> <window>`: the walk-away lock's camera watcher.
//! - `--preview`: the lock screen in a normal window, nothing blocked (for trying it out).

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "--preview" => wr_showlock::preview::run(),
        #[cfg(windows)]
        "--overlay" => wr_showlock::win::overlay::run(),
        #[cfg(windows)]
        "--away" => wr_showlock::win::away::run(),
        _ => {
            eprintln!("WhiteRabbitLock.exe is started by White Rabbit. Try --preview to see the lock screen.");
            std::process::exit(1);
        }
    }
}
