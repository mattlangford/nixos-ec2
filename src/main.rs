use clap::Parser;

fn main() {
    let cli = ec2::cli::Cli::parse();
    if let Err(e) = ec2::run(cli) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
