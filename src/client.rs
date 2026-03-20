use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use nix::unistd::geteuid;
use serde::Serialize;

use crate::args::{
    Args, Command as PorticoCommand, DEFAULT_LOCAL_JUMP_PORT, DEFAULT_REMOTE_SSHD_PORT,
    DaemonCommand, DoctorArgs, EnvArgs, EnvCommand, EnvTunnelArgs, ProfileArgs, ProxyCommand,
    ProxyStdioArgs, SetupArgs, SshAliasAddArgs, SshAliasCommand, SshAliasListArgs,
    SshAliasRemoveArgs, StatusArgs, TunnelAddArgs, TunnelArgs, TunnelCommand, TunnelListArgs,
    TunnelNameArgs,
};
use crate::config::{
    AliasConfig, PorticoConfigFile, ProfileConfig, TunnelConfig, assigned_remote_sshd_port,
    write_atomic_text,
};
use crate::daemon;
use crate::launchd::{LaunchdService, render_plist};
use crate::layout::PorticoPaths;
use crate::managed_ssh::{
    effective_proxy_command, include_installed, install_managed_ssh, probe_host_for_profile,
};
use crate::progress::{ProgressReporter, StepStyle};
use crate::proxy::run_ssh_proxy;
use crate::ssh::{
    bootstrap_remote_jumphost, choose_available_local_port, control_master_running,
    ensure_control_master, ensure_local_keypair, ensure_tunnel_forward, jumphost_probe,
    seed_known_hosts, shutdown_control_master, stop_tunnel_forward,
};

pub async fn run(args: Args) -> Result<()> {
    let paths = PorticoPaths::from_args(&args)?;
    match &args.command {
        PorticoCommand::Setup(command) => handle_setup(&args, &paths, command).await,
        PorticoCommand::Up(command) => handle_up(&paths, command).await,
        PorticoCommand::Down(command) => handle_down(&paths, command).await,
        PorticoCommand::Status(command) => handle_status(&paths, command).await,
        PorticoCommand::Doctor(command) => handle_doctor(&args, &paths, command).await,
        PorticoCommand::Env(command) => handle_env(&paths, command),
        PorticoCommand::Tunnel(command) => handle_tunnel(&paths, command).await,
        PorticoCommand::SshAlias(command) => handle_ssh_alias(&args, &paths, command).await,
        PorticoCommand::Proxy(command) => match &command.command {
            ProxyCommand::Stdio(stdio) => handle_proxy_stdio(&paths, stdio).await,
        },
        PorticoCommand::Daemon(command) => match &command.command {
            DaemonCommand::Run => daemon::run(&paths).await,
        },
    }
}

async fn handle_setup(args: &Args, paths: &PorticoPaths, command: &SetupArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load_or_default(paths)?;
    let mut effective = command.normalized();
    let existing_profile = config.profiles.get(&command.profile);
    let preferred_local_jump_port = match existing_profile {
        Some(profile) if command.local_jump_port == DEFAULT_LOCAL_JUMP_PORT => {
            profile.local_jump_port
        }
        _ => command.local_jump_port,
    };
    effective.local_jump_port = match existing_profile {
        Some(profile)
            if preferred_local_jump_port == profile.local_jump_port
                && crate::ssh::is_listener_reachable("127.0.0.1", profile.local_jump_port)
                && jumphost_probe(paths, &command.profile, profile) =>
        {
            profile.local_jump_port
        }
        _ => choose_available_local_port(preferred_local_jump_port)?,
    };
    effective.remote_state_dir =
        crate::config::normalize_remote_state_dir(&command.profile, &command.remote_state_dir);
    effective.remote_sshd_port =
        selected_remote_sshd_port(command, existing_profile, &effective.remote_state_dir);
    config.ensure_profile(&command.profile, &effective);
    config.save(paths)?;

    let mut progress = ProgressReporter::new(setup_step_count(config.profile(&command.profile)?));
    repair_profile(
        args,
        paths,
        &config,
        &command.profile,
        true,
        Some(&mut progress),
    )
    .await?;

    let status = build_status(paths, &config, &command.profile).await?;
    println!(
        "configured profile {} via {}@{} (jump_alias={}, local_port={}, auto_start_tunnels={})",
        command.profile,
        effective.outer_user,
        effective.resolved_jump_host(),
        status.jumphost.alias,
        status.jumphost.local_port,
        status
            .tunnels
            .iter()
            .filter(|tunnel| tunnel.auto_start)
            .count(),
    );
    Ok(())
}

async fn handle_up(paths: &PorticoPaths, command: &ProfileArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    migrate_legacy_remote_sshd_port(paths, &mut config, &command.profile)?;
    let mut progress = ProgressReporter::new(repair_step_count(config.profile(&command.profile)?));
    repair_profile_for_profile_only(paths, &config, &command.profile, true, Some(&mut progress))
        .await?;
    println!("profile {} is ready", command.profile);
    Ok(())
}

async fn handle_down(paths: &PorticoPaths, command: &ProfileArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile)?;
    shutdown_control_master(paths, &command.profile, profile)?;
    println!("profile {} stopped", command.profile);
    Ok(())
}

async fn handle_status(paths: &PorticoPaths, command: &StatusArgs) -> Result<()> {
    let Some(config) = PorticoConfigFile::load_optional(paths)? else {
        let output = StatusOutput::stopped(command.profile.profile.clone());
        return print_output(&output, command.json);
    };
    let output = build_status(paths, &config, &command.profile.profile).await?;
    print_output(&output, command.json)
}

async fn handle_doctor(args: &Args, paths: &PorticoPaths, command: &DoctorArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    if command.fix {
        migrate_legacy_remote_sshd_port(paths, &mut config, &command.profile.profile)?;
        repair_profile(args, paths, &config, &command.profile.profile, true, None).await?;
        config = PorticoConfigFile::load(paths)?;
    }
    let output = build_doctor(paths, &config, &command.profile.profile).await?;
    print_output(&output, command.json)
}

fn handle_env(paths: &PorticoPaths, command: &EnvArgs) -> Result<()> {
    match &command.command {
        EnvCommand::Tunnel(tunnel) => handle_env_tunnel(paths, tunnel),
    }
}

fn handle_env_tunnel(paths: &PorticoPaths, command: &EnvTunnelArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile.profile)?;
    let tunnel = profile.tunnel(&command.name)?;
    let output = EnvOutput {
        profile: command.profile.profile.clone(),
        tunnel: TunnelOutput::from_config(tunnel),
        env: tunnel.rendered_env(),
    };
    if command.json {
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }
    for (key, value) in &output.env {
        println!("export {key}={}", shell_quote(value));
    }
    Ok(())
}

async fn handle_tunnel(paths: &PorticoPaths, command: &TunnelArgs) -> Result<()> {
    match &command.command {
        TunnelCommand::Ls(list) => handle_tunnel_ls(paths, list),
        TunnelCommand::Add(add) => handle_tunnel_add(paths, add),
        TunnelCommand::Rm(remove) => handle_tunnel_remove(paths, remove),
        TunnelCommand::Start(start) => handle_tunnel_start(paths, start).await,
        TunnelCommand::Stop(stop) => handle_tunnel_stop(paths, stop),
    }
}

fn handle_tunnel_ls(paths: &PorticoPaths, command: &TunnelListArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile.profile)?;
    let output = TunnelListOutput {
        profile: command.profile.profile.clone(),
        tunnels: profile
            .tunnels
            .iter()
            .map(TunnelOutput::from_config)
            .collect(),
    };
    print_output(&output, command.json)
}

fn handle_tunnel_add(paths: &PorticoPaths, command: &TunnelAddArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    let profile = config.profile_mut(&command.profile.profile)?;
    if profile
        .tunnels
        .iter()
        .any(|tunnel| tunnel.name == command.name)
    {
        bail!("tunnel '{}' already exists", command.name);
    }
    profile.tunnels.push(TunnelConfig {
        name: command.name.clone(),
        bind_addr: command.bind_addr.clone(),
        local_port: command.local_port,
        remote_host: command.remote_host.clone(),
        remote_port: command.remote_port,
        auto_start: command.auto_start,
        description: command.description.clone(),
        env: BTreeMap::new(),
    });
    config.save(paths)?;
    println!("added tunnel {}", command.name);
    Ok(())
}

fn handle_tunnel_remove(paths: &PorticoPaths, command: &TunnelNameArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    let profile = config.profile_mut(&command.profile.profile)?;
    let before = profile.tunnels.len();
    profile.tunnels.retain(|tunnel| tunnel.name != command.name);
    if before == profile.tunnels.len() {
        bail!("tunnel '{}' not found", command.name);
    }
    config.save(paths)?;
    println!("removed tunnel {}", command.name);
    Ok(())
}

async fn handle_tunnel_start(paths: &PorticoPaths, command: &TunnelNameArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile.profile)?;
    ensure_local_keypair(paths, &command.profile.profile)?;
    ensure_control_master(paths, &command.profile.profile, profile, true)?;
    let tunnel = profile.tunnel(&command.name)?;
    ensure_tunnel_forward(paths, &command.profile.profile, profile, tunnel)?;
    println!("started tunnel {}", command.name);
    Ok(())
}

fn handle_tunnel_stop(paths: &PorticoPaths, command: &TunnelNameArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile.profile)?;
    let tunnel = profile.tunnel(&command.name)?;
    stop_tunnel_forward(paths, &command.profile.profile, profile, tunnel)?;
    println!("stopped tunnel {}", command.name);
    Ok(())
}

async fn handle_ssh_alias(
    args: &Args,
    paths: &PorticoPaths,
    command: &crate::args::SshAliasArgs,
) -> Result<()> {
    match &command.command {
        SshAliasCommand::Ls(list) => handle_ssh_alias_ls(paths, list),
        SshAliasCommand::Add(add) => handle_ssh_alias_add(args, paths, add),
        SshAliasCommand::Rm(remove) => handle_ssh_alias_remove(args, paths, remove),
    }
}

fn handle_ssh_alias_ls(paths: &PorticoPaths, command: &SshAliasListArgs) -> Result<()> {
    let config = PorticoConfigFile::load(paths)?;
    let profile = config.profile(&command.profile.profile)?;
    let output = AliasListOutput {
        profile: command.profile.profile.clone(),
        aliases: profile.aliases.clone(),
    };
    print_output(&output, command.json)
}

fn handle_ssh_alias_add(
    args: &Args,
    paths: &PorticoPaths,
    command: &SshAliasAddArgs,
) -> Result<()> {
    let host_name = normalize_target_host(&command.target)?;
    let mut config = PorticoConfigFile::load(paths)?;
    {
        let profile = config.profile_mut(&command.profile.profile)?;
        profile.aliases.insert(
            command.alias.clone(),
            AliasConfig {
                host_name,
                user: command.user.clone(),
                identity_file: command.identity_file.clone(),
            },
        );
    }
    config.save(paths)?;
    install_managed_ssh(
        paths,
        &config,
        &command.profile.profile,
        &std::env::current_exe()?,
    )?;
    install_launchd(paths, args)?;
    println!("added ssh alias {}", command.alias);
    Ok(())
}

fn handle_ssh_alias_remove(
    args: &Args,
    paths: &PorticoPaths,
    command: &SshAliasRemoveArgs,
) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    {
        let profile = config.profile_mut(&command.profile.profile)?;
        if profile.aliases.remove(&command.alias).is_none() {
            bail!("ssh alias '{}' not found", command.alias);
        }
    }
    config.save(paths)?;
    install_managed_ssh(
        paths,
        &config,
        &command.profile.profile,
        &std::env::current_exe()?,
    )?;
    install_launchd(paths, args)?;
    println!("removed ssh alias {}", command.alias);
    Ok(())
}

async fn handle_proxy_stdio(paths: &PorticoPaths, command: &ProxyStdioArgs) -> Result<()> {
    let mut config = PorticoConfigFile::load(paths)?;
    migrate_legacy_remote_sshd_port(paths, &mut config, &command.profile)?;
    repair_profile_for_profile_only(paths, &config, &command.profile, true, None).await?;
    let profile = config.profile(&command.profile)?;
    run_ssh_proxy(
        "ssh",
        profile.jump_host_alias.as_str(),
        &command.target,
        command.port,
    )
}

async fn repair_profile(
    args: &Args,
    paths: &PorticoPaths,
    config: &PorticoConfigFile,
    profile_name: &str,
    interactive: bool,
    progress: Option<&mut ProgressReporter>,
) -> Result<()> {
    let current_exe = std::env::current_exe()?;
    match progress {
        Some(progress) => {
            progress.run_step("Installing managed SSH include", StepStyle::Spinner, || {
                install_managed_ssh(paths, config, profile_name, &current_exe)
            })?;
            progress.run_step("Installing launchd agent", StepStyle::Spinner, || {
                install_launchd(paths, args)
            })?;
            progress
                .run_async_step(
                    "Waiting for local daemon socket",
                    StepStyle::Spinner,
                    ensure_daemon_running(paths),
                )
                .await?;
            repair_profile_for_profile_only(
                paths,
                config,
                profile_name,
                interactive,
                Some(progress),
            )
            .await
        }
        None => {
            install_managed_ssh(paths, config, profile_name, &current_exe)?;
            install_launchd(paths, args)?;
            ensure_daemon_running(paths).await?;
            repair_profile_for_profile_only(paths, config, profile_name, interactive, None).await
        }
    }
}

async fn repair_profile_for_profile_only(
    paths: &PorticoPaths,
    config: &PorticoConfigFile,
    profile_name: &str,
    interactive: bool,
    progress: Option<&mut ProgressReporter>,
) -> Result<()> {
    let profile = config.profile(profile_name)?;
    match progress {
        Some(progress) => {
            progress.run_step("Ensuring local jump key", StepStyle::Spinner, || {
                ensure_local_keypair(paths, profile_name)
            })?;
            let control_master_ready = control_master_running(paths, profile_name, profile);
            let (auth_message, auth_style) = if control_master_ready {
                (
                    format!(
                        "Reusing jump host SSH connection to {}@{}",
                        profile.outer_user, profile.outer_host
                    ),
                    StepStyle::Spinner,
                )
            } else if interactive {
                (
                    format!(
                        "Waiting for jump host authentication for {}@{}",
                        profile.outer_user, profile.outer_host
                    ),
                    StepStyle::Interactive,
                )
            } else {
                (
                    format!(
                        "Establishing jump host SSH connection to {}@{}",
                        profile.outer_user, profile.outer_host
                    ),
                    StepStyle::Spinner,
                )
            };
            progress.run_step(auth_message, auth_style, || {
                ensure_control_master(paths, profile_name, profile, interactive)
            })?;
            let jump_tunnel = jumphost_tunnel(profile);
            progress.run_step(
                format!(
                    "Ensuring local {} forward on 127.0.0.1:{}",
                    profile.jump_host_alias, profile.local_jump_port
                ),
                StepStyle::Spinner,
                || ensure_tunnel_forward(paths, profile_name, profile, &jump_tunnel),
            )?;
            progress.run_step(
                "Bootstrapping remote sshd service",
                StepStyle::Spinner,
                || bootstrap_remote_jumphost(paths, profile_name, profile),
            )?;
            progress.run_step(
                format!("Recording host key for {}", profile.jump_host_alias),
                StepStyle::Spinner,
                || seed_known_hosts(paths, profile_name, profile),
            )?;
            for tunnel in &profile.tunnels {
                if tunnel.auto_start {
                    progress.run_step(
                        format!(
                            "Starting tunnel {} ({}:{} -> {}:{})",
                            tunnel.name,
                            tunnel.bind_addr,
                            tunnel.local_port,
                            tunnel.remote_host,
                            tunnel.remote_port
                        ),
                        StepStyle::Spinner,
                        || ensure_tunnel_forward(paths, profile_name, profile, tunnel),
                    )?;
                }
            }
            Ok(())
        }
        None => {
            ensure_local_keypair(paths, profile_name)?;
            ensure_control_master(paths, profile_name, profile, interactive)?;
            let jump_tunnel = jumphost_tunnel(profile);
            ensure_tunnel_forward(paths, profile_name, profile, &jump_tunnel)?;
            bootstrap_remote_jumphost(paths, profile_name, profile)?;
            seed_known_hosts(paths, profile_name, profile)?;
            for tunnel in &profile.tunnels {
                if tunnel.auto_start {
                    ensure_tunnel_forward(paths, profile_name, profile, tunnel)?;
                }
            }
            Ok(())
        }
    }
}

async fn build_status(
    paths: &PorticoPaths,
    config: &PorticoConfigFile,
    profile_name: &str,
) -> Result<StatusOutput> {
    let profile = config.profile(profile_name)?;
    let daemon_running = daemon::ping(paths).await;
    let ssh_include_present = include_installed(paths)?;
    let proxy_probe_host = probe_host_for_profile(profile);
    let proxy_command = match &proxy_probe_host {
        Some(host) => effective_proxy_command(host)?,
        None => None,
    };
    let proxy_ready = proxy_probe_host.is_none()
        || proxy_command
            .as_deref()
            .map(|value| value.contains("proxy stdio"))
            .unwrap_or(false);
    let control_master = control_master_running(paths, profile_name, profile);
    let jumphost_listener = crate::ssh::is_listener_reachable("127.0.0.1", profile.local_jump_port);
    let jumphost_ready = control_master && jumphost_probe(paths, profile_name, profile);

    let tunnels: Vec<TunnelOutput> = profile
        .tunnels
        .iter()
        .map(TunnelOutput::from_config)
        .collect();

    let state = if !control_master {
        "needs_auth"
    } else if ssh_include_present
        && proxy_ready
        && jumphost_ready
        && tunnels
            .iter()
            .filter(|tunnel| tunnel.auto_start)
            .all(|tunnel| tunnel.listening)
    {
        "ready"
    } else {
        "degraded"
    };

    Ok(StatusOutput {
        state: state.to_owned(),
        active_profile: config.active_profile.clone(),
        profile: profile_name.to_owned(),
        daemon: DaemonStatus {
            running: daemon_running,
            socket: paths.daemon_socket_path().display().to_string(),
        },
        outer: OuterStatus {
            host: profile.outer_host.clone(),
            user: profile.outer_user.clone(),
            port: profile.outer_port,
            control_master,
            control_socket: paths
                .control_socket_path(profile_name)
                .display()
                .to_string(),
        },
        jumphost: JumpHostStatus {
            alias: profile.jump_host_alias.clone(),
            local_port: profile.local_jump_port,
            remote_port: profile.remote_sshd_port,
            listener_ready: jumphost_listener,
            ssh_ready: jumphost_ready,
            private_key: paths
                .profile_private_key_path(profile_name)
                .display()
                .to_string(),
            known_hosts: paths
                .profile_known_hosts_path(profile_name)
                .display()
                .to_string(),
        },
        ssh: SshStatus {
            include_installed: ssh_include_present,
            managed_config: paths.managed_ssh_config_path.display().to_string(),
            proxy_probe_host,
            proxy_command,
        },
        tunnels,
        last_error: None,
    })
}

async fn build_doctor(
    paths: &PorticoPaths,
    config: &PorticoConfigFile,
    profile_name: &str,
) -> Result<DoctorOutput> {
    let profile = config.profile(profile_name)?;
    let status = build_status(paths, config, profile_name).await?;
    let mut checks = Vec::new();
    checks.push(doctor_check(
        "config_exists",
        paths.config_path.exists(),
        true,
        format!("config file {}", paths.config_path.display()),
    ));
    checks.push(doctor_check(
        "host_identity_exists",
        expand_home(&profile.host_identity_file).exists(),
        false,
        format!("host identity {}", profile.host_identity_file),
    ));
    checks.push(doctor_check(
        "launchd_plist_exists",
        paths.launchd_plist_path.exists(),
        true,
        format!("launchd plist {}", paths.launchd_plist_path.display()),
    ));
    checks.push(doctor_check(
        "daemon_running",
        status.daemon.running,
        true,
        format!("daemon socket {}", status.daemon.socket),
    ));
    checks.push(doctor_check(
        "ssh_include_installed",
        status.ssh.include_installed,
        true,
        format!("ssh include {}", paths.managed_ssh_config_path.display()),
    ));
    checks.push(doctor_check(
        "proxy_command_active",
        status.ssh.proxy_probe_host.is_none()
            || status
                .ssh
                .proxy_command
                .as_deref()
                .map(|value| value.contains("proxy stdio"))
                .unwrap_or(false),
        true,
        match &status.ssh.proxy_probe_host {
            Some(host) => format!("effective ProxyCommand for {host}"),
            None => "no proxy host patterns or aliases configured".to_owned(),
        },
    ));
    checks.push(doctor_check(
        "control_master_running",
        status.outer.control_master,
        true,
        format!("control socket {}", status.outer.control_socket),
    ));
    checks.push(doctor_check(
        "jumphost_listener",
        status.jumphost.listener_ready,
        true,
        format!(
            "127.0.0.1:{} -> 127.0.0.1:{}",
            status.jumphost.local_port, status.jumphost.remote_port
        ),
    ));
    checks.push(doctor_check(
        "jumphost_ssh",
        status.jumphost.ssh_ready,
        true,
        format!(
            "{} known_hosts {}",
            status.jumphost.alias, status.jumphost.known_hosts
        ),
    ));
    for tunnel in &status.tunnels {
        checks.push(doctor_check(
            format!("tunnel_{}", tunnel.name),
            !tunnel.auto_start || tunnel.listening,
            tunnel.auto_start,
            format!(
                "{}:{} -> {}:{}",
                tunnel.bind_addr, tunnel.local_port, tunnel.remote_host, tunnel.remote_port
            ),
        ));
    }

    Ok(DoctorOutput {
        profile: profile_name.to_owned(),
        checks,
    })
}

fn doctor_check(id: impl Into<String>, ok: bool, fixable: bool, message: String) -> DoctorCheck {
    DoctorCheck {
        id: id.into(),
        severity: if ok { "ok" } else { "error" }.to_owned(),
        fixable,
        message,
    }
}

fn install_launchd(paths: &PorticoPaths, args: &Args) -> Result<()> {
    let current_exe = std::env::current_exe().context("resolve current portico executable")?;
    let plist = render_plist(&LaunchdService {
        label: paths.launchd_label().to_owned(),
        program: current_exe.display().to_string(),
        arguments: vec![
            "--config-path".to_owned(),
            paths.config_path.display().to_string(),
            "--state-dir".to_owned(),
            paths.state_dir.display().to_string(),
            "--data-dir".to_owned(),
            paths.data_dir.display().to_string(),
            "--ssh-config-path".to_owned(),
            paths.ssh_config_path.display().to_string(),
            "--managed-ssh-config-path".to_owned(),
            paths.managed_ssh_config_path.display().to_string(),
            "--launchd-plist-path".to_owned(),
            paths.launchd_plist_path.display().to_string(),
            "daemon".to_owned(),
            "run".to_owned(),
        ],
        run_at_load: true,
        keep_alive: true,
        stdout_path: Some(paths.launchd_stdout_path()),
        stderr_path: Some(paths.launchd_stderr_path()),
    });
    let _ = args;
    write_atomic_text(&paths.launchd_plist_path, &plist)?;

    let domain = format!("gui/{}", geteuid().as_raw());
    let label = format!("{domain}/{}", paths.launchd_label());
    let _ = Command::new("launchctl")
        .arg("bootout")
        .arg(&domain)
        .arg(&paths.launchd_plist_path)
        .output();
    let bootstrap = Command::new("launchctl")
        .arg("bootstrap")
        .arg(&domain)
        .arg(&paths.launchd_plist_path)
        .output()
        .context("launchctl bootstrap")?;
    if !bootstrap.status.success() {
        bail!(
            "launchctl bootstrap failed: {}",
            String::from_utf8_lossy(&bootstrap.stderr).trim()
        );
    }
    let _ = Command::new("launchctl")
        .arg("kickstart")
        .arg("-k")
        .arg(label)
        .output();
    Ok(())
}

async fn ensure_daemon_running(paths: &PorticoPaths) -> Result<()> {
    for _ in 0..10 {
        if daemon::ping(paths).await {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("portico daemon did not start");
}

fn jumphost_tunnel(profile: &ProfileConfig) -> TunnelConfig {
    TunnelConfig {
        name: "jumphost".to_owned(),
        bind_addr: "127.0.0.1".to_owned(),
        local_port: profile.local_jump_port,
        remote_host: "127.0.0.1".to_owned(),
        remote_port: profile.remote_sshd_port,
        auto_start: true,
        description: Some("Inner SSHD forward".to_owned()),
        env: BTreeMap::new(),
    }
}

fn selected_remote_sshd_port(
    command: &SetupArgs,
    existing_profile: Option<&ProfileConfig>,
    remote_state_dir: &str,
) -> u16 {
    if command.remote_sshd_port != DEFAULT_REMOTE_SSHD_PORT {
        return command.remote_sshd_port;
    }
    match existing_profile {
        Some(profile) if profile.remote_sshd_port != DEFAULT_REMOTE_SSHD_PORT => {
            profile.remote_sshd_port
        }
        _ => assigned_remote_sshd_port(remote_state_dir),
    }
}

fn migrate_legacy_remote_sshd_port(
    paths: &PorticoPaths,
    config: &mut PorticoConfigFile,
    profile_name: &str,
) -> Result<()> {
    let Some(profile) = config.profiles.get_mut(profile_name) else {
        return Ok(());
    };
    if profile.remote_sshd_port != DEFAULT_REMOTE_SSHD_PORT {
        return Ok(());
    }
    profile.remote_sshd_port = assigned_remote_sshd_port(&profile.remote_state_dir);
    config.save(paths)
}

fn repair_step_count(profile: &ProfileConfig) -> usize {
    5 + profile
        .tunnels
        .iter()
        .filter(|tunnel| tunnel.auto_start)
        .count()
}

fn setup_step_count(profile: &ProfileConfig) -> usize {
    3 + repair_step_count(profile)
}

fn normalize_target_host(value: &str) -> Result<String> {
    let normalized = value.trim().trim_end_matches('.').to_owned();
    if normalized.is_empty() {
        bail!("target must not be empty");
    }
    Ok(normalized)
}

fn expand_home(path: &str) -> PathBuf {
    if let Some(rel) = path.strip_prefix("~/") {
        return dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("/"))
            .join(rel);
    }
    PathBuf::from(path)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn print_output<T: Serialize>(value: &T, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(value)?);
        return Ok(());
    }
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

#[derive(Debug, Serialize)]
struct EnvOutput {
    profile: String,
    tunnel: TunnelOutput,
    env: BTreeMap<String, String>,
}

#[derive(Debug, Serialize)]
struct StatusOutput {
    state: String,
    active_profile: String,
    profile: String,
    daemon: DaemonStatus,
    outer: OuterStatus,
    jumphost: JumpHostStatus,
    ssh: SshStatus,
    tunnels: Vec<TunnelOutput>,
    last_error: Option<String>,
}

impl StatusOutput {
    fn stopped(profile: String) -> Self {
        Self {
            state: "stopped".to_owned(),
            active_profile: profile.clone(),
            profile,
            daemon: DaemonStatus {
                running: false,
                socket: String::new(),
            },
            outer: OuterStatus {
                host: String::new(),
                user: String::new(),
                port: 0,
                control_master: false,
                control_socket: String::new(),
            },
            jumphost: JumpHostStatus {
                alias: String::new(),
                local_port: 0,
                remote_port: 0,
                listener_ready: false,
                ssh_ready: false,
                private_key: String::new(),
                known_hosts: String::new(),
            },
            ssh: SshStatus {
                include_installed: false,
                managed_config: String::new(),
                proxy_probe_host: None,
                proxy_command: None,
            },
            tunnels: Vec::new(),
            last_error: Some("portico config not initialized".to_owned()),
        }
    }
}

#[derive(Debug, Serialize)]
struct DaemonStatus {
    running: bool,
    socket: String,
}

#[derive(Debug, Serialize)]
struct OuterStatus {
    host: String,
    user: String,
    port: u16,
    control_master: bool,
    control_socket: String,
}

#[derive(Debug, Serialize)]
struct JumpHostStatus {
    alias: String,
    local_port: u16,
    remote_port: u16,
    listener_ready: bool,
    ssh_ready: bool,
    private_key: String,
    known_hosts: String,
}

#[derive(Debug, Serialize)]
struct SshStatus {
    include_installed: bool,
    managed_config: String,
    proxy_probe_host: Option<String>,
    proxy_command: Option<String>,
}

#[derive(Debug, Serialize)]
struct TunnelOutput {
    name: String,
    bind_addr: String,
    local_port: u16,
    remote_host: String,
    remote_port: u16,
    auto_start: bool,
    listening: bool,
}

impl TunnelOutput {
    fn from_config(tunnel: &TunnelConfig) -> Self {
        Self {
            name: tunnel.name.clone(),
            bind_addr: tunnel.bind_addr.clone(),
            local_port: tunnel.local_port,
            remote_host: tunnel.remote_host.clone(),
            remote_port: tunnel.remote_port,
            auto_start: tunnel.auto_start,
            listening: crate::ssh::is_listener_reachable(&tunnel.bind_addr, tunnel.local_port),
        }
    }
}

#[derive(Debug, Serialize)]
struct TunnelListOutput {
    profile: String,
    tunnels: Vec<TunnelOutput>,
}

#[derive(Debug, Serialize)]
struct AliasListOutput {
    profile: String,
    aliases: BTreeMap<String, AliasConfig>,
}

#[derive(Debug, Serialize)]
struct DoctorOutput {
    profile: String,
    checks: Vec<DoctorCheck>,
}

#[derive(Debug, Serialize)]
struct DoctorCheck {
    id: String,
    severity: String,
    fixable: bool,
    message: String,
}
