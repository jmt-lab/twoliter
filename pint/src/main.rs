use std::path::Path;
use std::process::ExitCode;

/// Runs a multicall tool when invoked under its name (`ukisys -> pint`), else the pint CLI.
fn main() -> ExitCode {
    let argv0 = std::env::args_os().next();
    let name = argv0.as_deref().map(Path::new).and_then(Path::file_name);
    match name.and_then(pint::tools::lookup) {
        Some(tool) => tool.run(std::env::args_os()),
        None => pint::cli::run(std::env::args_os()),
    }
}
