use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use nix::unistd::geteuid;

use crate::args::{Args, DEFAULT_LAUNCHD_LABEL};

#[derive(Debug, Clone)]
pub struct PorticoPaths {
    home_dir: PathBuf,
    pub config_path: PathBuf,
    pub state_dir: PathBuf,
    pub data_dir: PathBuf,
    pub ssh_config_path: PathBuf,
    pub managed_ssh_config_path: PathBuf,
    pub launchd_plist_path: PathBuf,
}

impl PorticoPaths {
    pub fn from_args(args: &Args) -> Result<Self> {
        let home_dir = dirs::home_dir().context("resolve local home directory")?;
        Ok(Self {
            home_dir,
            config_path: args.config_path.clone(),
            state_dir: args.state_dir.clone(),
            data_dir: args.data_dir.clone(),
            ssh_config_path: args.ssh_config_path.clone(),
            managed_ssh_config_path: args.managed_ssh_config_path.clone(),
            launchd_plist_path: args.launchd_plist_path.clone(),
        })
    }

    pub fn config_dir(&self) -> PathBuf {
        self.config_path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf()
    }

    pub fn managed_ssh_dir(&self) -> PathBuf {
        self.managed_ssh_config_path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf()
    }

    pub fn ssh_control_dir(&self) -> PathBuf {
        self.home_dir.join(".ssh").join("control")
    }

    pub fn launch_agents_dir(&self) -> PathBuf {
        self.launchd_plist_path
            .parent()
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf()
    }

    pub fn log_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn daemon_socket_path(&self) -> PathBuf {
        self.state_dir.join("daemon.sock")
    }

    pub fn launchd_stdout_path(&self) -> PathBuf {
        self.log_dir().join("daemon.stdout.log")
    }

    pub fn launchd_stderr_path(&self) -> PathBuf {
        self.log_dir().join("daemon.stderr.log")
    }

    pub fn launchd_label(&self) -> &'static str {
        DEFAULT_LAUNCHD_LABEL
    }

    pub fn profile_data_dir(&self, profile: &str) -> PathBuf {
        self.data_dir.join("profiles").join(sanitize_name(profile))
    }

    pub fn profile_private_key_path(&self, profile: &str) -> PathBuf {
        self.profile_data_dir(profile).join("jumphost_ed25519")
    }

    pub fn profile_public_key_path(&self, profile: &str) -> PathBuf {
        self.profile_data_dir(profile).join("jumphost_ed25519.pub")
    }

    pub fn profile_known_hosts_path(&self, profile: &str) -> PathBuf {
        self.profile_data_dir(profile).join("known_hosts")
    }

    pub fn keygen_lock_path(&self, profile: &str) -> PathBuf {
        self.profile_data_dir(profile).join("keygen.lock")
    }

    pub fn control_socket_path(&self, profile: &str) -> PathBuf {
        let uid = geteuid().as_raw();
        PathBuf::from(format!(
            "/tmp/portico-cm-{uid}-{}.sock",
            sanitize_name(profile)
        ))
    }

    pub fn ensure_parent_dirs(&self) -> Result<()> {
        std::fs::create_dir_all(self.config_dir())
            .with_context(|| format!("create config dir {}", self.config_dir().display()))?;
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("create state dir {}", self.state_dir.display()))?;
        std::fs::create_dir_all(&self.data_dir)
            .with_context(|| format!("create data dir {}", self.data_dir.display()))?;
        std::fs::create_dir_all(self.managed_ssh_dir()).with_context(|| {
            format!(
                "create managed ssh dir {}",
                self.managed_ssh_dir().display()
            )
        })?;
        std::fs::create_dir_all(self.ssh_control_dir()).with_context(|| {
            format!(
                "create ssh control dir {}",
                self.ssh_control_dir().display()
            )
        })?;
        std::fs::create_dir_all(self.launch_agents_dir()).with_context(|| {
            format!(
                "create launch agents dir {}",
                self.launch_agents_dir().display()
            )
        })?;
        std::fs::create_dir_all(self.log_dir())
            .with_context(|| format!("create log dir {}", self.log_dir().display()))?;
        Ok(())
    }
}

fn sanitize_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}
