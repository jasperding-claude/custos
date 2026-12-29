use std::{env, process::ExitCode};

fn main() -> ExitCode {
    if env::args_os().skip(1).eq(["--version"]) {
        println!("custosd {}", env!("CARGO_PKG_VERSION"));
        ExitCode::SUCCESS
    } else {
        eprintln!("Usage: custosd --version");
        ExitCode::FAILURE
    }
}
