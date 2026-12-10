use std::process::ExitCode;

fn main() -> ExitCode {
    pubsys_setup::run(std::env::args_os())
}
