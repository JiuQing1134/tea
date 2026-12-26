use clap::Parser;

#[derive(Parser)]
#[command(name = "tessera-eval", version, about = "Tessera scenario evaluation harness (mock scenarios + report)")]
struct Cli {
    /// Print the report as JSON instead of Markdown
    #[arg(long)]
    json: bool,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let report = tessera_eval::run_all().await;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into()));
    } else {
        print!("{}", report.to_markdown());
    }
    std::process::exit(if report.all_passed() { 0 } else { 1 });
}
