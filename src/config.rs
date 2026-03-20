use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::args::{
    DEFAULT_HOST_IDENTITY_FILE, DEFAULT_HOST_USER, DEFAULT_JUMP_HOST_ALIAS, DEFAULT_PROFILE_NAME,
    DEFAULT_REMOTE_SSHD_PORT, SetupArgs,
};
use crate::layout::PorticoPaths;

const CONFIG_VERSION: u32 = 1;
const ASSIGNED_REMOTE_SSHD_PORT_WINDOW: u16 = 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PorticoConfigFile {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default = "default_active_profile")]
    pub active_profile: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, ProfileConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileConfig {
    pub outer_host: String,
    pub outer_user: String,
    #[serde(default = "default_outer_port")]
    pub outer_port: u16,
    #[serde(default = "default_jump_host_alias")]
    pub jump_host_alias: String,
    pub remote_state_dir: String,
    pub local_jump_port: u16,
    #[serde(default = "default_remote_sshd_port")]
    pub remote_sshd_port: u16,
    #[serde(default = "default_host_user")]
    pub host_user: String,
    #[serde(default = "default_host_identity_file")]
    pub host_identity_file: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub aliases: BTreeMap<String, AliasConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_patterns: Vec<ProxyPatternConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tunnels: Vec<TunnelConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelConfig {
    pub name: String,
    pub bind_addr: String,
    pub local_port: u16,
    pub remote_host: String,
    pub remote_port: u16,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AliasConfig {
    pub host_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyPatternConfig {
    pub pattern: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
}

impl Default for PorticoConfigFile {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            active_profile: DEFAULT_PROFILE_NAME.to_owned(),
            profiles: BTreeMap::new(),
        }
    }
}

impl PorticoConfigFile {
    pub fn load(paths: &PorticoPaths) -> Result<Self> {
        let raw = std::fs::read_to_string(&paths.config_path)
            .with_context(|| format!("read {}", paths.config_path.display()))?;
        let parsed: Self = toml::from_str(&raw)
            .with_context(|| format!("parse {}", paths.config_path.display()))?;
        if parsed.version != CONFIG_VERSION {
            bail!(
                "unsupported portico config version {} in {}",
                parsed.version,
                paths.config_path.display()
            );
        }
        Ok(parsed)
    }

    pub fn load_optional(paths: &PorticoPaths) -> Result<Option<Self>> {
        if !paths.config_path.exists() {
            return Ok(None);
        }
        Self::load(paths).map(Some)
    }

    pub fn load_or_default(paths: &PorticoPaths) -> Result<Self> {
        Self::load_optional(paths).map(|config| config.unwrap_or_default())
    }

    pub fn save(&self, paths: &PorticoPaths) -> Result<()> {
        paths.ensure_parent_dirs()?;
        let toml = toml::to_string_pretty(self).context("serialize portico config")?;
        write_atomic_text(&paths.config_path, &format!("{toml}\n"))
    }

    pub fn ensure_profile<'a>(
        &'a mut self,
        profile_name: &str,
        setup: &SetupArgs,
    ) -> &'a mut ProfileConfig {
        self.active_profile = profile_name.to_owned();
        self.profiles
            .entry(profile_name.to_owned())
            .and_modify(|profile| {
                profile.outer_host = setup.resolved_jump_host().trim().to_owned();
                profile.outer_user = setup.outer_user.trim().to_owned();
                profile.outer_port = setup.outer_port;
                profile.jump_host_alias = normalize_jump_host_alias(&setup.jump_host_alias);
                profile.remote_state_dir =
                    normalize_remote_state_dir(profile_name, &setup.remote_state_dir);
                profile.local_jump_port = setup.local_jump_port;
                profile.remote_sshd_port = setup.remote_sshd_port;
                profile.host_user = setup.host_user.trim().to_owned();
                profile.host_identity_file = setup.host_identity_file.trim().to_owned();
            })
            .or_insert_with(|| ProfileConfig {
                outer_host: setup.resolved_jump_host().trim().to_owned(),
                outer_user: setup.outer_user.trim().to_owned(),
                outer_port: setup.outer_port,
                jump_host_alias: normalize_jump_host_alias(&setup.jump_host_alias),
                remote_state_dir: normalize_remote_state_dir(profile_name, &setup.remote_state_dir),
                local_jump_port: setup.local_jump_port,
                remote_sshd_port: setup.remote_sshd_port,
                host_user: setup.host_user.trim().to_owned(),
                host_identity_file: setup.host_identity_file.trim().to_owned(),
                aliases: BTreeMap::new(),
                proxy_patterns: Vec::new(),
                tunnels: Vec::new(),
            })
    }

    pub fn profile(&self, name: &str) -> Result<&ProfileConfig> {
        self.profiles.get(name).with_context(|| {
            format!(
                "profile '{name}' not found in {}",
                self.active_profile.as_str()
            )
        })
    }

    pub fn profile_mut(&mut self, name: &str) -> Result<&mut ProfileConfig> {
        self.profiles.get_mut(name).with_context(|| {
            format!(
                "profile '{name}' not found in {}",
                self.active_profile.as_str()
            )
        })
    }
}

impl ProfileConfig {
    pub fn tunnel(&self, name: &str) -> Result<&TunnelConfig> {
        self.tunnels
            .iter()
            .find(|tunnel| tunnel.name == name)
            .with_context(|| format!("tunnel '{name}' not found"))
    }
}

impl TunnelConfig {
    pub fn rendered_env(&self) -> BTreeMap<String, String> {
        let mut rendered = BTreeMap::new();
        rendered.insert("PORTICO_TUNNEL_NAME".to_owned(), self.name.clone());
        rendered.insert(
            "PORTICO_TUNNEL_BIND_ADDR".to_owned(),
            self.bind_addr.clone(),
        );
        rendered.insert(
            "PORTICO_TUNNEL_LOCAL_PORT".to_owned(),
            self.local_port.to_string(),
        );
        rendered.insert(
            "PORTICO_TUNNEL_REMOTE_HOST".to_owned(),
            self.remote_host.clone(),
        );
        rendered.insert(
            "PORTICO_TUNNEL_REMOTE_PORT".to_owned(),
            self.remote_port.to_string(),
        );
        for (key, value) in &self.env {
            rendered.insert(key.clone(), render_template(value, self));
        }
        rendered
    }
}

pub fn write_atomic_text(path: &Path, contents: &str) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("/"));
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create parent dir {}", parent.display()))?;
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&temp, contents).with_context(|| format!("write {}", temp.display()))?;
    std::fs::rename(&temp, path)
        .with_context(|| format!("rename {} to {}", temp.display(), path.display()))?;
    Ok(())
}

pub fn normalize_remote_state_dir(profile_name: &str, value: &str) -> String {
    let normalized = value.trim();
    if normalized.is_empty() || normalized == ".portico-jumphost/default" {
        return format!(".portico-jumphost/{profile_name}");
    }
    normalized
        .trim_start_matches("~/")
        .trim_start_matches('/')
        .to_owned()
}

pub fn normalize_jump_host_alias(value: &str) -> String {
    let normalized = value.trim();
    if normalized.is_empty() {
        return DEFAULT_JUMP_HOST_ALIAS.to_owned();
    }
    normalized.to_owned()
}

pub fn assigned_remote_sshd_port(remote_state_dir: &str) -> u16 {
    let identity = format!("portico:{}", remote_state_dir.trim());
    let offset = (stable_hash64(&identity) % u64::from(ASSIGNED_REMOTE_SSHD_PORT_WINDOW)) as u16;
    // Preserve the legacy shared default port as an unmigrated sentinel.
    DEFAULT_REMOTE_SSHD_PORT + offset.max(1)
}

fn render_template(template: &str, tunnel: &TunnelConfig) -> String {
    template
        .replace("{name}", &tunnel.name)
        .replace("{bind_addr}", &tunnel.bind_addr)
        .replace("{local_port}", &tunnel.local_port.to_string())
        .replace("{remote_host}", &tunnel.remote_host)
        .replace("{remote_port}", &tunnel.remote_port.to_string())
}

fn default_config_version() -> u32 {
    CONFIG_VERSION
}

fn default_active_profile() -> String {
    DEFAULT_PROFILE_NAME.to_owned()
}

fn default_outer_port() -> u16 {
    22
}

fn default_remote_sshd_port() -> u16 {
    DEFAULT_REMOTE_SSHD_PORT
}

fn stable_hash64(value: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325_u64;
    for byte in value.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn default_jump_host_alias() -> String {
    DEFAULT_JUMP_HOST_ALIAS.to_owned()
}

fn default_host_user() -> String {
    DEFAULT_HOST_USER.to_owned()
}

fn default_host_identity_file() -> String {
    DEFAULT_HOST_IDENTITY_FILE.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_remote_state_dir_rewrites_default_template() {
        assert_eq!(
            normalize_remote_state_dir("example", ".portico-jumphost/default"),
            ".portico-jumphost/example"
        );
    }

    #[test]
    fn tunnel_renders_env_templates() {
        let tunnel = TunnelConfig {
            name: "http-proxy".to_owned(),
            bind_addr: "127.0.0.1".to_owned(),
            local_port: 18080,
            remote_host: "proxy.internal".to_owned(),
            remote_port: 8080,
            auto_start: true,
            description: None,
            env: BTreeMap::from([
                (
                    "HTTPS_PROXY".to_owned(),
                    "http://{bind_addr}:{local_port}".to_owned(),
                ),
                (
                    "REMOTE".to_owned(),
                    "{remote_host}:{remote_port}".to_owned(),
                ),
            ]),
        };

        let env = tunnel.rendered_env();
        assert_eq!(
            env.get("HTTPS_PROXY").expect("HTTPS_PROXY"),
            "http://127.0.0.1:18080"
        );
        assert_eq!(env.get("REMOTE").expect("REMOTE"), "proxy.internal:8080");
        assert_eq!(env.get("PORTICO_TUNNEL_NAME").expect("name"), "http-proxy");
    }

    #[test]
    fn normalize_jump_host_alias_uses_default_for_blank_values() {
        assert_eq!(normalize_jump_host_alias(""), DEFAULT_JUMP_HOST_ALIAS);
        assert_eq!(normalize_jump_host_alias("  "), DEFAULT_JUMP_HOST_ALIAS);
        assert_eq!(normalize_jump_host_alias("manual-jump"), "manual-jump");
    }

    #[test]
    fn assigned_remote_sshd_port_is_stable_and_non_legacy() {
        let assigned = assigned_remote_sshd_port(".portico-jumphost/devvm");
        assert_ne!(assigned, DEFAULT_REMOTE_SSHD_PORT);
        assert_eq!(
            assigned,
            assigned_remote_sshd_port(".portico-jumphost/devvm")
        );
    }

    #[test]
    fn ensure_profile_preserves_existing_tunnels() {
        let mut config = PorticoConfigFile::default();
        config.profiles.insert(
            "default".to_owned(),
            ProfileConfig {
                outer_host: "old-host".to_owned(),
                outer_user: "old-user".to_owned(),
                outer_port: 22,
                jump_host_alias: "old-jump".to_owned(),
                remote_state_dir: ".portico-jumphost/default".to_owned(),
                local_jump_port: 57697,
                remote_sshd_port: DEFAULT_REMOTE_SSHD_PORT,
                host_user: "root".to_owned(),
                host_identity_file: "~/.ssh/id_ed25519".to_owned(),
                aliases: BTreeMap::new(),
                proxy_patterns: vec![ProxyPatternConfig {
                    pattern: "*.internal.example".to_owned(),
                    user: None,
                    identity_file: None,
                }],
                tunnels: vec![TunnelConfig {
                    name: "svc".to_owned(),
                    bind_addr: "127.0.0.1".to_owned(),
                    local_port: 9000,
                    remote_host: "svc.internal".to_owned(),
                    remote_port: 9000,
                    auto_start: true,
                    description: None,
                    env: BTreeMap::new(),
                }],
            },
        );
        let setup = SetupArgs {
            profile: "default".to_owned(),
            jump_host: Some("new-host".to_owned()),
            jump_host_flag: None,
            outer_user: "new-user".to_owned(),
            outer_port: 2222,
            jump_host_alias: "new-jump".to_owned(),
            local_jump_port: 60000,
            remote_sshd_port: 40000,
            remote_state_dir: ".portico-jumphost/default".to_owned(),
            host_user: "ubuntu".to_owned(),
            host_identity_file: "~/.ssh/portico".to_owned(),
        };

        let profile = config.ensure_profile("default", &setup);
        assert_eq!(profile.outer_host, "new-host");
        assert_eq!(profile.jump_host_alias, "new-jump");
        assert_eq!(profile.tunnels.len(), 1);
        assert_eq!(profile.proxy_patterns.len(), 1);
    }

    #[test]
    fn serialize_omits_empty_collection_keys() {
        let mut config = PorticoConfigFile::default();
        config.profiles.insert(
            "default".to_owned(),
            ProfileConfig {
                outer_host: "jump-host.example.com".to_owned(),
                outer_user: "pdel".to_owned(),
                outer_port: 22,
                jump_host_alias: "jumphost".to_owned(),
                remote_state_dir: ".portico-jumphost/default".to_owned(),
                local_jump_port: 57697,
                remote_sshd_port: DEFAULT_REMOTE_SSHD_PORT,
                host_user: "root".to_owned(),
                host_identity_file: "~/.ssh/id_ed25519".to_owned(),
                aliases: BTreeMap::new(),
                proxy_patterns: Vec::new(),
                tunnels: Vec::new(),
            },
        );

        let serialized = toml::to_string_pretty(&config).expect("serialize");
        assert!(!serialized.contains("aliases = {}"));
        assert!(!serialized.contains("proxy_patterns = []"));
        assert!(!serialized.contains("tunnels = []"));
    }
}
