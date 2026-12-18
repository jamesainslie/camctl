use clap::CommandFactory as _;

use super::*;

#[test]
fn the_command_line_definition_is_valid() {
    Cli::command().debug_assert();
}
