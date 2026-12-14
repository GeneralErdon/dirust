use clap::Parser;

/// Organize and clean directories safely.
#[derive(Parser, Debug)]
#[command(name = "dirust", version, about)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}
