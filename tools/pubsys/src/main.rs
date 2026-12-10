use std::process::ExitCode;

fn main() -> ExitCode {
    pubsys::run(std::env::args_os())
}
