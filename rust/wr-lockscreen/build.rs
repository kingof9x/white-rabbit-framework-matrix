//! Build script for WhiteRabbitLock.exe (Show Lock's lock screen, bloated download only): the same icon
//! and file details as White Rabbit's other exes (see `rust/windows_resources.rs`).
include!("../windows_resources.rs");

fn main() {
    windows_resources("WhiteRabbitLock");
}
