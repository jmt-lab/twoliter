//! The `pint` command line.

use clap::{Parser, Subcommand};
use std::ffi::OsString;
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "pint", version, about = "Bottlerocket build tool", long_about = None)]
pub struct Args {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run a multicall tool, as if invoked through a `<name> -> pint` symlink.
    #[command(hide = true)]
    Tool(Tool),
}

#[derive(Parser, Debug)]
#[command(disable_help_flag = true)]
pub struct Tool {
    /// The tool to run.
    pub name: String,
    /// Arguments passed to the tool.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<OsString>,
}

/// Runs the pint CLI. `args` includes argv0.
pub fn run<I, T>(args: I) -> ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = match Args::try_parse_from(args) {
        Ok(args) => args,
        Err(err) => err.exit(),
    };
    match args.command {
        Command::Tool(tool) => run_tool(tool),
    }
}

fn run_tool(tool: Tool) -> ExitCode {
    match crate::tools::lookup(tool.name.as_ref()) {
        Some(t) => t.run(std::iter::once(OsString::from(t.name)).chain(tool.args)),
        None => {
            let known: Vec<&str> = crate::tools::all().iter().map(|t| t.name).collect();
            eprintln!(
                "Error: unknown tool '{}'; expected one of: {}",
                tool.name,
                known.join(", ")
            );
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn parses_tool_with_hyphen_args() {
        let args = Args::try_parse_from(["pint", "tool", "ukisys", "--help", "-x"]).unwrap();
        let Command::Tool(tool) = args.command;
        assert_eq!(tool.name, "ukisys");
        assert_eq!(
            tool.args,
            vec![OsString::from("--help"), OsString::from("-x")]
        );
    }
}
