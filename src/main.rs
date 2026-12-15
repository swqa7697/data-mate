mod autostart;
mod command_help;
mod commands;
mod db_mutation;
mod diagnostics;
mod distribute;
mod lifecycle;
mod management;
mod service_client;
mod terminal;

use std::{
    env,
    io::{self, Write},
    process,
};

fn main() {
    std::panic::set_hook(Box::new(|_| {
        let _ = writeln!(io::stderr().lock(), "internal application error");
    }));
    // Set the file creation mask before opening installation state.
    unsafe { libc::umask(0o077) };
    let args: Vec<_> = env::args_os().skip(1).collect();
    if let Err(error) = command_help::run(&args) {
        if !error.message.is_empty() {
            let _ = writeln!(io::stderr().lock(), "{}", error.message);
        }
        process::exit(error.code.into());
    }
}
