use std::process::ExitCode;

fn main() -> ExitCode {
    reprosys::run(std::env::args_os())
}
