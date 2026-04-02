use clap::Parser;
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(name = "ayciam", about = "Automatic asset discovery for Cisco IOS devices")]
struct Args {
    /// ayurl source for aycallhome unknown devices list (required for loop mode)
    #[arg(long)]
    unknown_url: Option<String>,

    /// Discover a single device: provide serial number and IPv4/IPv6 address
    #[arg(long, num_args = 2, value_names = ["SERIAL", "IP"])]
    add_device: Option<Vec<String>>,

    /// Path to shared JSONL asset inventory file
    #[arg(long)]
    inventory_file: PathBuf,

    /// Path to local serial whitelist file
    #[arg(long)]
    serial_file: PathBuf,

    /// Polling interval in seconds (loop mode only)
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

    if let Some(ref add_device) = args.add_device {
        let serial = &add_device[0];
        let ip = &add_device[1];
        let records = ayciam::run_single_device(
            serial,
            ip,
            &args.inventory_file,
            &args.serial_file,
            &args.owner,
            &username,
            &password,
        )
        .await?;
        for rec in &records {
            println!(
                "Registered: {} (tag: {}, serial: {})",
                rec.sku, rec.asset_tag, rec.serial_number
            );
        }
        Ok(())
    } else if let Some(ref url) = args.unknown_url {
        let config = ayciam::RunConfig {
            unknown_url: url.clone(),
            inventory_path: args.inventory_file,
            serial_file: args.serial_file,
            poll_interval: std::time::Duration::from_secs(args.poll_interval),
            owner: args.owner,
            username,
            password,
        };
        ayciam::run(config).await
    } else {
        anyhow::bail!("Either --unknown-url or --add-device must be provided")
    }
}
