use clap::{Args, Parser, Subcommand, ValueEnum};
use memlink_core::DEFAULT_SLAB_BYTES;
use std::net::SocketAddr;
use std::path::PathBuf;

const DEFAULT_ADDRESS: &str = "127.0.0.1:8443";

#[derive(Parser, Debug)]
#[command(
    name = "memlink",
    author = "MemLink Systems Team <eng@memlink.dev>",
    version,
    about = "Run jobs on trusted Linux workers",
    color = clap::ColorChoice::Never,
    propagate_version = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Custom configuration file (not implemented)
    #[arg(short = 'c', long = "config", global = true, env = "MEMLINK_CONFIG")]
    pub config: Option<PathBuf>,

    /// Verbose logging (not implemented)
    #[arg(short = 'v', long = "verbose", global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Suppress non-essential output
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Structured JSON output (not implemented)
    #[arg(long = "json", global = true, env = "MEMLINK_JSON")]
    pub json: bool,

    /// Request plain output
    #[arg(long = "no-color", global = true)]
    pub no_color: bool,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Serve a bounded memory slab to one client on 127.0.0.1
    Host(HostArgs),
    /// Check the protocol version, measure heartbeat RTT, and verify a write/read
    Join(JoinArgs),
    /// Show mesh status (not implemented)
    Status(StatusArgs),
    /// Open a dashboard (not implemented)
    Top(TopArgs),
    /// Inspect the resources visible to a Linux worker
    Worker(WorkerTarget),
    /// Run a native Linux command on a trusted workstation
    Run(RunArgs),
    /// Check a trusted workstation or run a bounded Docker job over SSH
    Docker(DockerArgs),
    /// Distribute a build (not implemented)
    Build(BuildArgs),
    /// Manage remote swap (not implemented)
    Swap(SwapArgs),
    /// Benchmark a link (not implemented)
    Benchmark(BenchmarkArgs),
    /// Disconnect from the mesh (not implemented)
    Disconnect(DisconnectArgs),
}

#[derive(Args, Debug)]
pub struct HostArgs {
    /// Listen address. Only 127.0.0.1 is allowed. Port 0 picks a free port.
    #[arg(long, default_value = DEFAULT_ADDRESS)]
    pub bind: SocketAddr,
    /// Slab capacity in bytes
    #[arg(long, default_value_t = DEFAULT_SLAB_BYTES)]
    pub slab_bytes: usize,
}

#[derive(Args, Debug)]
pub struct JoinArgs {
    /// Host address printed by the host command
    #[arg(default_value = DEFAULT_ADDRESS)]
    pub target: SocketAddr,
}

#[derive(Args, Debug)]
pub struct StatusArgs {
    #[arg(short = 'w', long = "watch")]
    pub watch: bool,
}

#[derive(Args, Debug)]
pub struct TopArgs {
    #[arg(long = "tick-rate", default_value_t = 250)]
    pub tick_rate_ms: u64,
}

#[derive(Args, Debug)]
pub struct WorkerTarget {
    /// Existing OpenSSH alias or user@host. Repeat to try workers in order.
    #[arg(long, required_unless_present = "local", conflicts_with = "local")]
    pub on: Vec<String>,
    /// Run on this machine, using --wsl on Windows
    #[arg(long)]
    pub local: bool,
    /// Use this Linux distribution for the Windows worker(s)
    #[arg(long)]
    pub wsl: Option<String>,
}

#[derive(Args, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Requirements {
    /// Require at least this much CPU capacity, in logical CPUs
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub min_cpus: Option<u32>,
    /// Require at least this many MiB of estimated available RAM
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..))]
    pub min_ram_mib: Option<u64>,
    /// Select an NVIDIA GPU, or require an AMD ROCm or Intel Level Zero GPU
    #[arg(long, value_name = "auto|GPU-UUID|amd|intel")]
    pub gpu: Option<String>,
    /// Require at least this many MiB of free VRAM on the selected NVIDIA GPU
    #[arg(long, requires = "gpu", value_parser = clap::value_parser!(u64).range(1..))]
    pub min_vram_mib: Option<u64>,
}

#[derive(Args, Debug)]
pub struct RunArgs {
    #[command(flatten)]
    pub target: WorkerTarget,
    #[command(flatten)]
    pub requirements: Requirements,
    /// Send the current contents of tracked files from this Git workspace root
    #[arg(long)]
    pub workspace: Option<PathBuf>,
    /// Stage this additional workspace-relative regular file (repeatable)
    #[arg(long)]
    pub input: Vec<String>,
    /// Return this workspace-relative regular file on success (repeatable)
    #[arg(long, requires = "out_dir")]
    pub output: Vec<String>,
    /// New local directory for returned files. Its parent must already exist.
    #[arg(long, requires = "output")]
    pub out_dir: Option<PathBuf>,
    /// Reuse verified input bytes from a bounded private worker cache
    #[arg(long)]
    pub cache: bool,
    /// Run the command this many times in one job, stopping on the first failure
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..))]
    pub repeat: u32,
    /// Maximum total command runtime on the worker, across all repeats
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..=3600))]
    pub timeout_secs: u32,
    /// Program and arguments to run on the worker
    #[arg(last = true, required = true, num_args = 1..)]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct DockerArgs {
    #[command(subcommand)]
    pub action: Option<DockerAction>,
}

#[derive(Subcommand, Debug)]
pub enum DockerAction {
    /// Check SSH and the remote Docker server
    Check(DockerTarget),
    /// Run a job using an image already present on the remote Docker server
    Run(DockerRunArgs),
    /// Switch the local Docker target (not implemented)
    On,
    /// Restore the local Docker target (not implemented)
    Off,
    /// Show persistent offload status (not implemented)
    Status,
}

#[derive(Args, Debug)]
pub struct DockerTarget {
    /// Existing OpenSSH host alias or user@host
    #[arg(long)]
    pub ssh: String,
    /// Use a named WSL distribution on a Windows SSH host
    #[arg(long)]
    pub wsl: Option<String>,
    /// Use existing noninteractive sudo access to the rootful Docker daemon
    #[arg(long)]
    pub sudo_docker: bool,
}

#[derive(Args, Debug)]
pub struct DockerRunArgs {
    #[command(flatten)]
    pub target: DockerTarget,
    /// CPU limit on the workstation
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u32).range(1..=8))]
    pub cpus: u32,
    /// Memory limit in MiB on the workstation
    #[arg(long, default_value_t = 512, value_parser = clap::value_parser!(u32).range(64..=8192))]
    pub memory_mib: u32,
    /// Maximum job runtime in seconds before cleanup begins
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..=3600))]
    pub timeout_secs: u32,
    /// Local image name, tag, or digest on the workstation
    pub image: String,
    /// Command and arguments executed inside the container
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub command: Vec<String>,
}

#[derive(Args, Debug)]
pub struct BuildArgs {
    #[arg(value_enum, default_value_t = BuildTool::Cargo)]
    pub tool: BuildTool,
    #[arg(trailing_var_arg = true)]
    pub args: Vec<String>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildTool {
    Cargo,
    Make,
    Cmake,
}

#[derive(Args, Debug)]
pub struct SwapArgs {
    #[arg(value_enum)]
    pub action: Option<SwapAction>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwapAction {
    On,
    Off,
    Status,
}

#[derive(Args, Debug)]
pub struct BenchmarkArgs {
    #[arg(long = "duration", default_value_t = 5)]
    pub duration_secs: u64,
}

#[derive(Args, Debug)]
pub struct DisconnectArgs {
    #[arg(short = 'f', long = "force")]
    pub force: bool,
}
