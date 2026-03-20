use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::config::{
    AliasConfig, PorticoConfigFile, ProfileConfig, ProxyPatternConfig, write_atomic_text,
};
use crate::layout::PorticoPaths;

const SSH_CONTROL_PERSIST: &str = "yes";

pub fn install_managed_ssh(
    paths: &PorticoPaths,
    config: &PorticoConfigFile,
    profile_name: &str,
    binary_path: &Path,
) -> Result<()> {
    paths.ensure_parent_dirs()?;
    let profile = config.profile(profile_name)?;
    let rendered = render_managed_ssh_config(paths, profile_name, profile, binary_path)?;
    write_atomic_text(&paths.managed_ssh_config_path, &rendered)?;
    ensure_include_line(paths)?;
    Ok(())
}

pub fn render_managed_ssh_config(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
    binary_path: &Path,
) -> Result<String> {
    let mut rendered = String::new();
    rendered.push_str(
        "# Managed by portico. Edit via `portico setup`, `portico ssh-alias`, or the config file.\n\n",
    );
    rendered.push_str(&render_jumphost_block(paths, profile_name, profile));
    rendered.push('\n');
    for (alias, cfg) in &profile.aliases {
        rendered.push_str(&render_alias_block(alias, cfg, profile, binary_path));
        rendered.push('\n');
    }
    for proxy_pattern in &profile.proxy_patterns {
        rendered.push_str(&render_proxy_pattern_block(
            proxy_pattern,
            profile,
            binary_path,
        ));
        rendered.push('\n');
    }
    Ok(rendered)
}

pub fn effective_proxy_command(host: &str) -> Result<Option<String>> {
    let output = Command::new("ssh")
        .arg("-G")
        .arg(host)
        .output()
        .with_context(|| format!("probe effective SSH config for {host}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("proxycommand ") {
            if value != "none" {
                return Ok(Some(value.to_owned()));
            }
        }
    }
    Ok(None)
}

pub fn include_installed(paths: &PorticoPaths) -> Result<bool> {
    if !paths.ssh_config_path.exists() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(&paths.ssh_config_path)
        .with_context(|| format!("read {}", paths.ssh_config_path.display()))?;
    Ok(content.contains(&include_line(paths)))
}

pub fn probe_host_for_profile(profile: &ProfileConfig) -> Option<String> {
    profile.aliases.keys().next().cloned().or_else(|| {
        profile
            .proxy_patterns
            .iter()
            .find_map(|pattern| sample_host_for_pattern(&pattern.pattern))
    })
}

fn ensure_include_line(paths: &PorticoPaths) -> Result<()> {
    let include_line = include_line(paths);
    let content = if paths.ssh_config_path.exists() {
        std::fs::read_to_string(&paths.ssh_config_path)
            .with_context(|| format!("read {}", paths.ssh_config_path.display()))?
    } else {
        String::new()
    };
    if content.contains(&include_line) {
        return Ok(());
    }

    if let Some(parent) = paths.ssh_config_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }

    let updated = insert_include_line(&content, &include_line);
    write_atomic_text(&paths.ssh_config_path, &updated)
}

fn include_line(paths: &PorticoPaths) -> String {
    format!("Include {}", paths.managed_ssh_config_path.display())
}

fn insert_include_line(existing: &str, include_line: &str) -> String {
    if existing.trim().is_empty() {
        return format!("{include_line}\n");
    }

    let lines: Vec<&str> = existing.lines().collect();
    let mut output = Vec::with_capacity(lines.len() + 1);
    let mut inserted = false;
    for line in lines {
        let trimmed = line.trim_start();
        if !inserted && (trimmed.starts_with("Host ") || trimmed.starts_with("Match ")) {
            output.push(include_line.to_owned());
            inserted = true;
        }
        output.push(line.to_owned());
    }
    if !inserted {
        output.push(include_line.to_owned());
    }
    format!("{}\n", output.join("\n"))
}

fn render_jumphost_block(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
) -> String {
    let private_key = paths.profile_private_key_path(profile_name);
    let known_hosts = paths.profile_known_hosts_path(profile_name);
    format!(
        "Host {}\n  HostName 127.0.0.1\n  Port {}\n  User {}\n  IdentityFile {}\n  IdentitiesOnly yes\n  StrictHostKeyChecking yes\n  UserKnownHostsFile {}\n  ControlMaster auto\n  ControlPersist {SSH_CONTROL_PERSIST}\n  ControlPath {}/%n\n",
        profile.jump_host_alias,
        profile.local_jump_port,
        profile.outer_user,
        private_key.display(),
        known_hosts.display(),
        paths.ssh_control_dir().display(),
    )
}

fn render_alias_block(
    alias: &str,
    cfg: &AliasConfig,
    profile: &ProfileConfig,
    binary_path: &Path,
) -> String {
    let user = cfg.user.as_deref().unwrap_or(profile.host_user.as_str());
    let identity_file = cfg
        .identity_file
        .as_deref()
        .unwrap_or(profile.host_identity_file.as_str());
    format!(
        "Host {alias}\n  HostName {}\n  User {user}\n  ProxyCommand {} proxy stdio --target %h --port %p\n  IdentitiesOnly yes\n  IdentityFile {identity_file}\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  ControlMaster auto\n  ControlPersist {SSH_CONTROL_PERSIST}\n  ControlPath ~/.ssh/control/%n\n",
        cfg.host_name,
        binary_path.display(),
    )
}

fn render_proxy_pattern_block(
    proxy_pattern: &ProxyPatternConfig,
    profile: &ProfileConfig,
    binary_path: &Path,
) -> String {
    let user = proxy_pattern
        .user
        .as_deref()
        .unwrap_or(profile.host_user.as_str());
    let identity_file = proxy_pattern
        .identity_file
        .as_deref()
        .unwrap_or(profile.host_identity_file.as_str());
    format!(
        "Host {}\n  User {user}\n  ProxyCommand {} proxy stdio --target %h --port %p\n  IdentitiesOnly yes\n  IdentityFile {identity_file}\n  StrictHostKeyChecking no\n  UserKnownHostsFile /dev/null\n  ControlMaster auto\n  ControlPersist {SSH_CONTROL_PERSIST}\n  ControlPath ~/.ssh/control/%n\n",
        proxy_pattern.pattern,
        binary_path.display(),
    )
}

fn sample_host_for_pattern(pattern: &str) -> Option<String> {
    if pattern.is_empty() {
        return None;
    }
    let host = pattern.replace('*', "probe").replace('?', "p");
    if host.contains('[') || host.contains(']') {
        return None;
    }
    Some(host)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    use super::*;
    use crate::args::Args;
    use crate::config::{AliasConfig, PorticoConfigFile, ProfileConfig, ProxyPatternConfig};
    use clap::Parser;

    fn sample_paths() -> PorticoPaths {
        let args = Args::parse_from(["portico", "status"]);
        let mut paths = PorticoPaths::from_args(&args).expect("paths");
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.keep();
        paths.config_path = base.join("config.toml");
        paths.state_dir = base.join("state");
        paths.data_dir = base.join("data");
        paths.ssh_config_path = base.join("ssh").join("config");
        paths.managed_ssh_config_path = base.join("ssh").join("portico").join("config");
        paths.launchd_plist_path = base
            .join("LaunchAgents")
            .join("io.github.peterdelevoryas.portico.plist");
        paths
    }

    fn sample_profile() -> ProfileConfig {
        let mut aliases = BTreeMap::new();
        aliases.insert(
            "devbox".to_owned(),
            AliasConfig {
                host_name: "host.internal.example".to_owned(),
                user: None,
                identity_file: None,
            },
        );
        ProfileConfig {
            outer_host: "jump-host.example.com".to_owned(),
            outer_user: "pdel".to_owned(),
            outer_port: 22,
            jump_host_alias: "jumphost".to_owned(),
            remote_state_dir: ".portico-jumphost/default".to_owned(),
            local_jump_port: 57697,
            remote_sshd_port: 38555,
            host_user: "ubuntu".to_owned(),
            host_identity_file: "~/.ssh/id_ed25519".to_owned(),
            aliases,
            proxy_patterns: vec![ProxyPatternConfig {
                pattern: "*.internal.example".to_owned(),
                user: None,
                identity_file: None,
            }],
            tunnels: Vec::new(),
        }
    }

    #[test]
    fn insert_include_line_prepends_before_first_host_block() {
        let updated = insert_include_line(
            "# header\nHost foo\n  User bar\n",
            "Include /tmp/portico/config",
        );
        assert!(updated.starts_with("# header\nInclude /tmp/portico/config\nHost foo"));
    }

    #[test]
    fn render_managed_ssh_config_contains_jumphost_alias_and_pattern() {
        let paths = sample_paths();
        let rendered = render_managed_ssh_config(
            &paths,
            "default",
            &sample_profile(),
            PathBuf::from("/usr/local/bin/portico").as_path(),
        )
        .expect("render");

        assert!(rendered.contains("Host jumphost"));
        assert!(rendered.contains("Host devbox"));
        assert!(rendered.contains("Host *.internal.example"));
        assert!(rendered.contains("ControlPath ~/.ssh/control/%n"));
        assert!(rendered.contains("/usr/local/bin/portico proxy stdio --target %h --port %p"));
    }

    #[test]
    fn probe_host_for_profile_prefers_alias_then_pattern() {
        let profile = sample_profile();
        assert_eq!(probe_host_for_profile(&profile).as_deref(), Some("devbox"));

        let pattern_only = ProfileConfig {
            aliases: BTreeMap::new(),
            ..sample_profile()
        };
        assert_eq!(
            probe_host_for_profile(&pattern_only).as_deref(),
            Some("probe.internal.example")
        );
    }

    #[test]
    fn include_installed_detects_existing_line() {
        let paths = sample_paths();
        std::fs::create_dir_all(paths.ssh_config_path.parent().expect("parent")).expect("mkdir");
        std::fs::write(
            &paths.ssh_config_path,
            format!("{}\n", include_line(&paths)),
        )
        .expect("write ssh config");

        assert!(include_installed(&paths).expect("include detection"));
    }

    #[test]
    fn install_managed_ssh_writes_files() {
        let paths = sample_paths();
        let mut config = PorticoConfigFile::default();
        config
            .profiles
            .insert("default".to_owned(), sample_profile());

        install_managed_ssh(
            &paths,
            &config,
            "default",
            PathBuf::from("/usr/local/bin/portico").as_path(),
        )
        .expect("install managed ssh");

        assert!(paths.managed_ssh_config_path.exists());
        assert!(paths.ssh_config_path.exists());
    }
}
