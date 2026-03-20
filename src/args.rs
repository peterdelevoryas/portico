use std::env;
use std::path::PathBuf;

use clap::{Args as ClapArgs, Parser, Subcommand};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 22;
pub const DEFAULT_PROFILE_NAME: &str = "default";
pub const DEFAULT_LOCAL_JUMP_PORT: u16 = 57697;
pub const DEFAULT_REMOTE_SSHD_PORT: u16 = 38555;
pub const DEFAULT_JUMP_HOST_ALIAS: &str = "jumphost";
pub const DEFAULT_HOST_USER: &str = "root";
pub const DEFAULT_HOST_IDENTITY_FILE: &str = "~/.ssh/id_ed25519";
pub const DEFAULT_LAUNCHD_LABEL: &str = "io.github.peterdelevoryas.portico";

#[derive(Debug, Parser, Serialize, Deserialize)]
#[command(
    name = "portico",
    about = "Manage a generic SSH bridge, named tunnels, and managed SSH proxy config.",
    disable_help_subcommand = true
)]
pub struct Args {
    /// Persistent config path for the managed Portico profile file.
    #[arg(long, hide = true, default_value_os_t = default_config_path())]
    pub config_path: PathBuf,

    /// State directory for sockets, logs, and runtime files.
    #[arg(long, hide = true, default_value_os_t = default_state_dir())]
    pub state_dir: PathBuf,

    /// Data directory for generated keys and other durable data.
    #[arg(long, hide = true, default_value_os_t = default_data_dir())]
    pub data_dir: PathBuf,

    /// Main SSH config file to edit when installing the managed include.
    #[arg(long, hide = true, default_value_os_t = default_ssh_config_path())]
    pub ssh_config_path: PathBuf,

    /// Managed SSH include file rendered by portico setup.
    #[arg(
        long,
        hide = true,
        default_value_os_t = default_managed_ssh_config_path()
    )]
    pub managed_ssh_config_path: PathBuf,

    /// LaunchAgent plist path for the background daemon.
    #[arg(long, hide = true, default_value_os_t = default_launchd_plist_path())]
    pub launchd_plist_path: PathBuf,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand, Serialize, Deserialize)]
pub enum Command {
    /// Bootstrap the local bridge, install the managed SSH include, and start the daemon.
    Setup(SetupArgs),
    /// Establish or refresh the jump host SSH ControlMaster and required forwards.
    Up(ProfileArgs),
    /// Close the managed jump host SSH ControlMaster and its forwards.
    Down(ProfileArgs),
    /// Show the current bridge health and configuration status.
    Status(StatusArgs),
    /// Run diagnostics over config, SSH wiring, and local listeners.
    Doctor(DoctorArgs),
    /// Print environment exports for configured named tunnels.
    Env(EnvArgs),
    /// Manage named local forwards on top of the jump host ControlMaster.
    Tunnel(TunnelArgs),
    /// Manage explicit SSH aliases in the managed include file.
    #[command(name = "ssh-alias")]
    SshAlias(SshAliasArgs),
    #[command(hide = true)]
    Proxy(ProxyArgs),
    #[command(hide = true)]
    Daemon(DaemonArgs),
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct ProfileArgs {
    /// Named profile to use.
    #[arg(long, default_value = DEFAULT_PROFILE_NAME)]
    pub profile: String,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct SetupArgs {
    /// Profile name to create or refresh.
    #[arg(long, default_value = DEFAULT_PROFILE_NAME)]
    pub profile: String,

    /// SSH host alias or hostname for the jump host.
    #[arg(
        value_name = "JUMP_HOST",
        required_unless_present = "jump_host_flag",
        conflicts_with = "jump_host_flag"
    )]
    pub jump_host: Option<String>,

    #[arg(
        long = "jump-host",
        alias = "outer-host",
        value_name = "JUMP_HOST",
        hide = true,
        conflicts_with = "jump_host"
    )]
    pub jump_host_flag: Option<String>,

    /// SSH user for the jump host.
    #[arg(long = "jump-user", alias = "outer-user", alias = "jump-host-user", value_name = "JUMP_USER", default_value_t = default_outer_user())]
    pub outer_user: String,

    /// SSH port for the jump host.
    #[arg(
        long = "jump-port",
        alias = "outer-port",
        alias = "jump-host-port",
        value_name = "JUMP_PORT",
        default_value_t = 22
    )]
    pub outer_port: u16,

    /// Preferred local jumphost listener port.
    #[arg(long, default_value_t = DEFAULT_LOCAL_JUMP_PORT)]
    pub local_jump_port: u16,

    /// Preferred remote sshd listener port.
    #[arg(long, default_value_t = DEFAULT_REMOTE_SSHD_PORT)]
    pub remote_sshd_port: u16,

    /// SSH host alias to render for the managed local jump connection.
    #[arg(long, default_value = DEFAULT_JUMP_HOST_ALIAS)]
    pub jump_host_alias: String,

    /// Remote-state directory, relative to the jump host user's home directory.
    #[arg(long, default_value_t = default_remote_state_dir(DEFAULT_PROFILE_NAME))]
    pub remote_state_dir: String,

    /// Default SSH user for proxied hosts rendered into managed SSH config.
    #[arg(long = "host-user", default_value = DEFAULT_HOST_USER)]
    pub host_user: String,

    /// Default SSH identity file for proxied hosts rendered into managed SSH config.
    #[arg(long = "host-identity-file", default_value = DEFAULT_HOST_IDENTITY_FILE)]
    pub host_identity_file: String,
}

impl SetupArgs {
    pub fn normalized(&self) -> Self {
        let mut normalized = self.clone();
        normalized.jump_host = Some(self.resolved_jump_host().to_owned());
        normalized.jump_host_flag = None;
        normalized
    }

    pub fn resolved_jump_host(&self) -> &str {
        self.jump_host
            .as_deref()
            .or(self.jump_host_flag.as_deref())
            .expect("clap enforces required jump host input")
    }
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct StatusArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Emit JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct DoctorArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Attempt automatic repair of fixable issues.
    #[arg(long)]
    pub fix: bool,

    /// Emit JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum EnvCommand {
    /// Print shell exports for a named tunnel.
    Tunnel(EnvTunnelArgs),
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct EnvArgs {
    #[command(subcommand)]
    pub command: EnvCommand,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct EnvTunnelArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Tunnel name to render as shell exports.
    pub name: String,

    /// Emit JSON instead of shell export lines.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum TunnelCommand {
    /// List configured tunnels for the selected profile.
    Ls(TunnelListArgs),
    /// Add a new managed tunnel to the selected profile.
    Add(TunnelAddArgs),
    /// Remove a managed tunnel from the selected profile.
    Rm(TunnelNameArgs),
    /// Start a managed tunnel using the current ControlMaster.
    Start(TunnelNameArgs),
    /// Stop a managed tunnel using the current ControlMaster.
    Stop(TunnelNameArgs),
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct TunnelArgs {
    #[command(subcommand)]
    pub command: TunnelCommand,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct TunnelListArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Emit JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct TunnelAddArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Stable tunnel name.
    #[arg(long)]
    pub name: String,

    /// Local bind address for the forward.
    #[arg(long, default_value = "127.0.0.1")]
    pub bind_addr: String,

    /// Local listen port for the forward.
    #[arg(long)]
    pub local_port: u16,

    /// Remote host to connect to from the jump host.
    #[arg(long)]
    pub remote_host: String,

    /// Remote port to connect to from the jump host.
    #[arg(long)]
    pub remote_port: u16,

    /// Start this tunnel automatically on `portico up`.
    #[arg(long, default_value_t = false)]
    pub auto_start: bool,

    /// Optional human-readable description.
    #[arg(long)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct TunnelNameArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Stable tunnel name.
    pub name: String,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum SshAliasCommand {
    /// List managed SSH aliases for the selected profile.
    Ls(SshAliasListArgs),
    /// Add or replace a managed SSH alias.
    Add(SshAliasAddArgs),
    /// Remove a managed SSH alias.
    Rm(SshAliasRemoveArgs),
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct SshAliasArgs {
    #[command(subcommand)]
    pub command: SshAliasCommand,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct SshAliasListArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Emit JSON instead of human-readable text.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct SshAliasAddArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Alias to install in the managed SSH include.
    #[arg(long)]
    pub alias: String,

    /// Hostname or IP address to route through the managed proxy bridge.
    #[arg(long)]
    pub target: String,

    /// Optional SSH user override for this alias.
    #[arg(long)]
    pub user: Option<String>,

    /// Optional identity-file override for this alias.
    #[arg(long)]
    pub identity_file: Option<String>,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct SshAliasRemoveArgs {
    #[command(flatten)]
    pub profile: ProfileArgs,

    /// Alias to remove from the managed SSH include.
    pub alias: String,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct ProxyArgs {
    #[command(subcommand)]
    pub command: ProxyCommand,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum ProxyCommand {
    /// Hidden stdio bridge used by the managed SSH ProxyCommand.
    Stdio(ProxyStdioArgs),
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct ProxyStdioArgs {
    /// SSH target hostname provided by ssh_config.
    #[arg(long)]
    pub target: String,

    /// Remote SSH port requested by the SSH client.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    pub port: u16,

    /// Profile to use for the bridge.
    #[arg(long, default_value = DEFAULT_PROFILE_NAME)]
    pub profile: String,
}

#[derive(Debug, Clone, ClapArgs, Serialize, Deserialize)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonCommand,
}

#[derive(Debug, Subcommand, Clone, Serialize, Deserialize)]
pub enum DaemonCommand {
    /// Run the local daemon on a Unix socket.
    Run,
}

fn default_config_path() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config")
        .join("portico")
        .join("config.toml")
}

fn default_state_dir() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state").join("portico")
}

fn default_data_dir() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share").join("portico")
}

fn default_ssh_config_path() -> PathBuf {
    expand_home(".ssh/config")
}

fn default_managed_ssh_config_path() -> PathBuf {
    expand_home(".ssh/portico/config")
}

fn default_launchd_plist_path() -> PathBuf {
    expand_home(&format!(
        "Library/LaunchAgents/{}.plist",
        DEFAULT_LAUNCHD_LABEL
    ))
}

fn default_outer_user() -> String {
    env::var("USER")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned())
}

fn default_remote_state_dir(profile: &str) -> String {
    format!(".portico-jumphost/{profile}")
}

fn xdg_dir(env_key: &str, fallback_rel: &str) -> PathBuf {
    env::var_os(env_key)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| expand_home(fallback_rel))
}

fn expand_home(rel: &str) -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("/"))
        .join(rel)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    #[test]
    fn config_path_defaults_to_portico_dir() {
        let args = Args::parse_from(["portico", "status"]);
        assert!(
            args.config_path
                .ends_with(Path::new(".config/portico/config.toml"))
        );
    }

    #[test]
    fn ssh_alias_add_parses_generic_target() {
        let args = Args::parse_from([
            "portico",
            "ssh-alias",
            "add",
            "--alias",
            "devbox",
            "--target",
            "host.internal.example",
        ]);

        match args.command {
            Command::SshAlias(SshAliasArgs {
                command: SshAliasCommand::Add(add),
            }) => {
                assert_eq!(add.alias, "devbox");
                assert_eq!(add.target, "host.internal.example");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn setup_parses_positional_jump_host() {
        let args = Args::parse_from([
            "portico",
            "setup",
            "jump.example.com",
            "--jump-user",
            "pdel",
            "--jump-port",
            "2222",
        ]);

        match args.command {
            Command::Setup(setup) => {
                assert_eq!(setup.resolved_jump_host(), "jump.example.com");
                assert_eq!(setup.outer_user, "pdel");
                assert_eq!(setup.outer_port, 2222);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn setup_parses_jump_host_flags() {
        let args = Args::parse_from([
            "portico",
            "setup",
            "--jump-host",
            "jump.example.com",
            "--jump-user",
            "pdel",
            "--jump-port",
            "2222",
        ]);

        match args.command {
            Command::Setup(setup) => {
                assert_eq!(setup.resolved_jump_host(), "jump.example.com");
                assert_eq!(setup.outer_user, "pdel");
                assert_eq!(setup.outer_port, 2222);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn setup_accepts_outer_flag_aliases() {
        let args = Args::parse_from([
            "portico",
            "setup",
            "--outer-host",
            "legacy.example.com",
            "--outer-user",
            "legacy",
            "--outer-port",
            "2200",
        ]);

        match args.command {
            Command::Setup(setup) => {
                assert_eq!(setup.resolved_jump_host(), "legacy.example.com");
                assert_eq!(setup.outer_user, "legacy");
                assert_eq!(setup.outer_port, 2200);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn proxy_stdio_parses_target_and_port() {
        let args = Args::parse_from([
            "portico",
            "proxy",
            "stdio",
            "--target",
            "host.internal.example",
            "--port",
            "2222",
        ]);

        match args.command {
            Command::Proxy(ProxyArgs {
                command: ProxyCommand::Stdio(stdio),
            }) => {
                assert_eq!(stdio.target, "host.internal.example");
                assert_eq!(stdio.port, 2222);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }
}
