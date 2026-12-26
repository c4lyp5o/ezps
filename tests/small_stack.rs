//! Windows gives a program's main thread 1 MB of stack: the program must
//! start with that. Elsewhere it is given as little here.

use std::process::Command;

#[test]
fn the_program_starts_with_one_megabyte_of_stack() {
    let program = env!("CARGO_BIN_EXE_ezps");
    let out = if cfg!(windows) {
        Command::new(program).arg("--version").output()
    } else {
        Command::new("sh").args(["-c", "ulimit -s 1024 && exec \"$0\" --version", program]).output()
    }
    .unwrap();
    assert!(out.status.success(), "{}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    assert!(out.stdout.starts_with(b"ezps "));
}
