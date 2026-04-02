use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "ayciam", about = "Automatic asset discovery for Cisco IOS devices")]
struct Args {
    /// ayurl source for aycallhome unknown devices list
    #[arg(long)]
    unknown_url: String,

    /// Path to shared JSONL asset inventory file
    #[arg(long)]
    inventory_file: PathBuf,

    /// Path to local serial whitelist file
    #[arg(long)]
    serial_file: PathBuf,

    /// Polling interval in seconds
    #[arg(long, default_value = "5")]
    poll_interval: u64,

    /// Owner for new assets
    #[arg(long, default_value = "Default owner")]
    owner: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    let username = std::env::var("IOS_USERNAME")
        .map_err(|_| anyhow::anyhow!("IOS_USERNAME environment variable not set"))?;
    let password = std::env::var("IOS_PASSWORD")
        .map_err(|_| anyhow::anyhow!("IOS_PASSWORD environment variable not set"))?;

    let config = ayciam::RunConfig {
        unknown_url: args.unknown_url,
        inventory_path: args.inventory_file,
        serial_file: args.serial_file,
        poll_interval: std::time::Duration::from_secs(args.poll_interval),
        owner: args.owner,
        username,
        password,
    };

    ayciam::run(config).await
}
