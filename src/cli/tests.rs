use clap::CommandFactory as _;

use super::*;

#[test]
fn the_definitions_fit_together() {
    Cli::command().debug_assert();
}
