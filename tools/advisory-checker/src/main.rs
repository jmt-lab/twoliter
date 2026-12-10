use std::process::ExitCode;

fn main() -> ExitCode {
    advisory_checker::run(std::env::args_os())
}
