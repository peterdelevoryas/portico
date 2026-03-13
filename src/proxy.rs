use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

pub fn run_ssh_proxy(
    ssh_binary: &str,
    proxy_jump: &str,
    target_host: &str,
    port: u16,
) -> Result<()> {
    let target = ssh_proxy_target(target_host, port);
    let status = Command::new(ssh_binary)
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-o")
        .arg("ServerAliveInterval=30")
        .arg("-o")
        .arg("ServerAliveCountMax=3")
        .arg("-W")
        .arg(&target)
        .arg(proxy_jump)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("launch {ssh_binary} -W {target} {proxy_jump}"))?;

    match status.code() {
        Some(0) => Ok(()),
        Some(code) => bail!("ssh proxy command exited with status {code}"),
        None => bail!("ssh proxy command exited without a status code"),
    }
}

pub fn ssh_proxy_target(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_proxy_target_keeps_hostnames_plain() {
        assert_eq!(
            ssh_proxy_target("host.internal.example", 22),
            "host.internal.example:22"
        );
    }

    #[test]
    fn ssh_proxy_target_wraps_ipv6_hosts() {
        assert_eq!(ssh_proxy_target("fd00::1234", 22), "[fd00::1234]:22");
    }
}
