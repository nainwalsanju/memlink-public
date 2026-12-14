use clap::Parser;
use memlink_core::protocol::MEMLINK_VERSION;
use memlink_core::{Client, Host};
use std::error::Error;
use std::io;
use std::process::ExitCode;
use std::time::Duration;

mod cli;
mod native;
mod offload;
mod ssh;

const IO_DEADLINE: Duration = Duration::from_secs(3);
const PROBE_PAYLOAD: &[u8] = b"MemLink loopback proof\0\xff";

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run(cli::Cli::parse()).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("memlink: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(args: cli::Cli) -> Result<ExitCode, Box<dyn Error>> {
    if args.config.is_some() {
        return Err(unavailable("--config").into());
    }
    if args.json {
        return Err(unavailable("--json").into());
    }
    if args.verbose != 0 {
        return Err(unavailable("--verbose").into());
    }
    match args.command {
        cli::Commands::Host(options) => {
            let host = Host::bind(options.bind, options.slab_bytes, IO_DEADLINE).await?;
            if !args.quiet {
                println!(
                    "Listening on {} with {} slab bytes (one client, loopback prototype).",
                    host.local_addr()?,
                    options.slab_bytes
                );
            }
            tokio::select! {
                result = host.serve() => result?,
                signal = tokio::signal::ctrl_c() => signal?,
            }
            if !args.quiet {
                println!("Loopback host stopped cleanly.");
            }
        }
        cli::Commands::Join(options) => {
            let mut client = Client::connect(options.target, IO_DEADLINE).await?;
            let rtt = client.heartbeat().await?;
            client.verify_round_trip(0, PROBE_PAYLOAD).await?;
            if !args.quiet {
                println!(
                    "Protocol v{MEMLINK_VERSION} handshake with {} passed.",
                    options.target
                );
                println!(
                    "Heartbeat RTT {:.3} us (one loopback sample).",
                    rtt.as_secs_f64() * 1e6
                );
                println!(
                    "Verified {} bytes after write and read.",
                    PROBE_PAYLOAD.len()
                );
            }
        }
        cli::Commands::Status(_) => return Err(unavailable("status").into()),
        cli::Commands::Top(_) => return Err(unavailable("top").into()),
        cli::Commands::Worker(options) => native::inspect(options).await?,
        cli::Commands::Run(options) => return Ok(native::run(options, args.quiet).await?),
        cli::Commands::Docker(options) => match options.action {
            Some(cli::DockerAction::Check(target)) => return Ok(offload::check(target).await?),
            Some(cli::DockerAction::Run(job)) => return Ok(offload::run(job).await?),
            Some(cli::DockerAction::On) => return Err(unavailable("docker on").into()),
            Some(cli::DockerAction::Off) => return Err(unavailable("docker off").into()),
            Some(cli::DockerAction::Status) => return Err(unavailable("docker status").into()),
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "choose docker check or docker run",
                )
                .into())
            }
        },
        cli::Commands::Build(_) => return Err(unavailable("build").into()),
        cli::Commands::Swap(_) => return Err(unavailable("swap").into()),
        cli::Commands::Benchmark(_) => return Err(unavailable("benchmark").into()),
        cli::Commands::Disconnect(_) => return Err(unavailable("disconnect").into()),
    }
    Ok(ExitCode::SUCCESS)
}

fn unavailable(name: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        format!("{name} is not implemented"),
    )
}
