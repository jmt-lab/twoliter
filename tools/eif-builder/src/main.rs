// SPDX-License-Identifier: Apache-2.0 OR MIT

use std::process::ExitCode;

fn main() -> ExitCode {
    eif_builder::run(std::env::args_os())
}
