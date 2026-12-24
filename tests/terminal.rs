//! The interactive interface in a real pseudo-terminal.
#![cfg(target_os = "linux")]

mod common;

use std::fs::File;
use std::io::Read;
use std::process::Stdio;
use std::thread::sleep;
use std::time::{Duration, Instant};

use common::Sandbox;
use rustix::pty::{OpenptFlags, grantpt, ioctl_tiocgptpeer, openpt, unlockpt};
use rustix::termios::{Winsize, tcsetwinsize};

/// The interface once kept reading a closed terminal forever, using a whole CPU core and ignoring
/// SIGTERM. The terminal here is not the controlling one, so no SIGHUP helps it to stop.
#[test]
fn closing_the_terminal_ends_the_interface() {
    let sandbox = Sandbox::new();
    let flags = OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC;
    let master = openpt(flags).unwrap();
    grantpt(&master).unwrap();
    unlockpt(&master).unwrap();
    let size = Winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    tcsetwinsize(&master, size).unwrap();
    let terminal = File::from(ioctl_tiocgptpeer(&master, flags).unwrap());

    let mut command = sandbox.command(&[]);
    command
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(terminal.try_clone().unwrap()))
        .stdout(Stdio::from(terminal.try_clone().unwrap()))
        .stderr(Stdio::from(terminal));
    let mut child = command.spawn().unwrap();
    drop(command); // closes this process's copies of the terminal

    // Drawing hides the cursor. After that the interface waits for keys.
    let mut master = File::from(master);
    let mut screen = Vec::new();
    let mut buffer = [0; 4096];
    while !screen.windows(6).any(|bytes| bytes == b"\x1b[?25l") {
        let count = master.read(&mut buffer).unwrap();
        screen.extend_from_slice(&buffer[..count]);
    }
    sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none());
    drop(master);

    let closed = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if closed.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("still running after its terminal closed");
        }
        sleep(Duration::from_millis(20));
    };
    // An ordinary error, not a panic (101).
    assert_eq!(status.code(), Some(1), "{status}");
}
