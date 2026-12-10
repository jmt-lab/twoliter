use std::process::ExitCode;

fn main() -> ExitCode {
    ukisys::run(std::env::args_os())
}
