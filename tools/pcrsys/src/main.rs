use std::process::ExitCode;

fn main() -> ExitCode {
    pcrsys::run(std::env::args_os())
}
