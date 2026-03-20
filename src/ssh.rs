use std::fs::OpenOptions;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use nix::fcntl::{Flock, FlockArg};

use crate::config::{ProfileConfig, TunnelConfig};
use crate::layout::PorticoPaths;

const SSH_BINARY: &str = "ssh";
const SSH_KEYGEN_BINARY: &str = "ssh-keygen";
const SSH_KEYSCAN_BINARY: &str = "ssh-keyscan";
const SSH_CONTROL_PERSIST: &str = "yes";

pub fn ensure_local_keypair(paths: &PorticoPaths, profile_name: &str) -> Result<()> {
    let private_key = paths.profile_private_key_path(profile_name);
    let public_key = paths.profile_public_key_path(profile_name);
    if private_key.is_file() && public_key.is_file() {
        return Ok(());
    }

    std::fs::create_dir_all(paths.profile_data_dir(profile_name)).with_context(|| {
        format!(
            "create profile data dir {}",
            paths.profile_data_dir(profile_name).display()
        )
    })?;

    let lock_path = paths.keygen_lock_path(profile_name);
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .mode(0o600)
        .open(&lock_path)
        .with_context(|| format!("open {}", lock_path.display()))?;
    let _lock = Flock::lock(lock, FlockArg::LockExclusive)
        .map_err(|(_, err)| anyhow!("lock {}: {err}", lock_path.display()))?;
    if private_key.is_file() && public_key.is_file() {
        return Ok(());
    }

    let output = Command::new(SSH_KEYGEN_BINARY)
        .args(["-q", "-t", "ed25519", "-N", ""])
        .arg("-f")
        .arg(&private_key)
        .output()
        .context("run ssh-keygen")?;
    ensure_success(output, "ssh-keygen")?;
    Ok(())
}

pub fn choose_available_local_port(preferred_port: u16) -> Result<u16> {
    if is_local_port_available(preferred_port) {
        return Ok(preferred_port);
    }
    let listener = TcpListener::bind(("127.0.0.1", 0)).context("bind ephemeral local port")?;
    let port = listener.local_addr().context("read local port")?.port();
    drop(listener);
    Ok(port)
}

pub fn is_listener_reachable(bind_addr: &str, port: u16) -> bool {
    let timeout = Duration::from_millis(500);
    TcpStream::connect_timeout(
        &format!("{bind_addr}:{port}")
            .parse()
            .unwrap_or_else(|_| ([127, 0, 0, 1], port).into()),
        timeout,
    )
    .is_ok()
}

pub fn control_master_running(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
) -> bool {
    let socket_path = paths.control_socket_path(profile_name);
    if !socket_path.exists() {
        return false;
    }
    let output = Command::new(SSH_BINARY)
        .arg("-S")
        .arg(&socket_path)
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg("-O")
        .arg("check")
        .arg(outer_target(profile))
        .output();
    match output {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

pub fn ensure_control_master(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
    interactive: bool,
) -> Result<()> {
    if control_master_running(paths, profile_name, profile) {
        return Ok(());
    }

    let socket_path = paths.control_socket_path(profile_name);
    if socket_path.exists() {
        let _ = std::fs::remove_file(&socket_path);
    }

    let mut command = Command::new(SSH_BINARY);
    command
        .arg("-f")
        .arg("-N")
        .arg("-M")
        .arg("-S")
        .arg(&socket_path)
        .arg("-o")
        .arg(format!("ControlPersist={SSH_CONTROL_PERSIST}"))
        .arg("-o")
        .arg("ServerAliveInterval=30")
        .arg("-o")
        .arg("ServerAliveCountMax=3")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg(outer_target(profile));
    if interactive {
        command.arg("-q");
    }
    if !interactive {
        command.arg("-o").arg("BatchMode=yes");
    }
    command.stdin(Stdio::inherit());
    command.stdout(Stdio::null());
    command.stderr(Stdio::inherit());
    let status = command.status().context("start SSH ControlMaster")?;
    if !status.success() {
        bail!("failed to establish jump host SSH ControlMaster");
    }
    Ok(())
}

pub fn shutdown_control_master(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
) -> Result<()> {
    let socket_path = paths.control_socket_path(profile_name);
    if !socket_path.exists() {
        return Ok(());
    }
    let output = Command::new(SSH_BINARY)
        .arg("-S")
        .arg(&socket_path)
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg("-O")
        .arg("exit")
        .arg(outer_target(profile))
        .output()
        .context("stop SSH ControlMaster")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("Control socket connect") {
            bail!("failed to stop SSH ControlMaster: {}", stderr.trim());
        }
    }
    let _ = std::fs::remove_file(&socket_path);
    Ok(())
}

pub fn ensure_tunnel_forward(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
    tunnel: &TunnelConfig,
) -> Result<()> {
    if is_listener_reachable(&tunnel.bind_addr, tunnel.local_port) {
        return Ok(());
    }
    let output = Command::new(SSH_BINARY)
        .arg("-S")
        .arg(paths.control_socket_path(profile_name))
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg("-O")
        .arg("forward")
        .arg("-L")
        .arg(forward_spec(tunnel))
        .arg(outer_target(profile))
        .output()
        .with_context(|| format!("open tunnel {}", tunnel.name))?;
    if output.status.success() || is_listener_reachable(&tunnel.bind_addr, tunnel.local_port) {
        return Ok(());
    }
    bail!(
        "failed to open tunnel {}: {}",
        tunnel.name,
        String::from_utf8_lossy(&output.stderr).trim()
    )
}

pub fn stop_tunnel_forward(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
    tunnel: &TunnelConfig,
) -> Result<()> {
    if !paths.control_socket_path(profile_name).exists() {
        return Ok(());
    }
    let output = Command::new(SSH_BINARY)
        .arg("-S")
        .arg(paths.control_socket_path(profile_name))
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg("-O")
        .arg("cancel")
        .arg("-L")
        .arg(forward_spec(tunnel))
        .arg(outer_target(profile))
        .output()
        .with_context(|| format!("stop tunnel {}", tunnel.name))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("forward not found") || stderr.contains("No such file or directory") {
        return Ok(());
    }
    bail!("failed to stop tunnel {}: {}", tunnel.name, stderr.trim());
}

pub fn bootstrap_remote_jumphost(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
) -> Result<()> {
    let public_key = std::fs::read_to_string(paths.profile_public_key_path(profile_name))
        .with_context(|| {
            format!(
                "read {}",
                paths.profile_public_key_path(profile_name).display()
            )
        })?;
    let script = render_remote_bootstrap_script(profile, public_key.trim());
    run_remote_script(paths, profile_name, profile, &script)
}

pub fn seed_known_hosts(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
) -> Result<()> {
    let known_hosts_path = paths.profile_known_hosts_path(profile_name);
    let parent = known_hosts_path.parent().unwrap_or_else(|| Path::new("/"));
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;

    let mut last_err = None;
    for _ in 0..10 {
        let output = Command::new(SSH_KEYSCAN_BINARY)
            .arg("-p")
            .arg(profile.local_jump_port.to_string())
            .arg("127.0.0.1")
            .output()
            .context("run ssh-keyscan")?;
        if output.status.success() && !output.stdout.is_empty() {
            std::fs::write(&known_hosts_path, output.stdout)
                .with_context(|| format!("write {}", known_hosts_path.display()))?;
            return Ok(());
        }
        last_err = Some(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        std::thread::sleep(Duration::from_millis(200));
    }

    bail!(
        "failed to seed known_hosts for jumphost: {}",
        last_err.unwrap_or_else(|| "ssh-keyscan did not return any keys".to_owned())
    )
}

pub fn jumphost_probe(paths: &PorticoPaths, profile_name: &str, profile: &ProfileConfig) -> bool {
    let output = Command::new(SSH_BINARY)
        .arg("-p")
        .arg(profile.local_jump_port.to_string())
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=5")
        .arg("-o")
        .arg("StrictHostKeyChecking=yes")
        .arg("-o")
        .arg(format!(
            "UserKnownHostsFile={}",
            paths.profile_known_hosts_path(profile_name).display()
        ))
        .arg("-o")
        .arg("IdentitiesOnly=yes")
        .arg("-i")
        .arg(paths.profile_private_key_path(profile_name))
        .arg(format!("{}@127.0.0.1", profile.outer_user))
        .arg("true")
        .output();
    match output {
        Ok(output) => output.status.success(),
        Err(_) => false,
    }
}

fn run_remote_script(
    paths: &PorticoPaths,
    profile_name: &str,
    profile: &ProfileConfig,
    script: &str,
) -> Result<()> {
    let mut child = Command::new(SSH_BINARY)
        .arg("-S")
        .arg(paths.control_socket_path(profile_name))
        .arg("-p")
        .arg(profile.outer_port.to_string())
        .arg("-o")
        .arg("BatchMode=yes")
        .arg(outer_target(profile))
        .arg("sh")
        .arg("-s")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn remote bootstrap command")?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(script.as_bytes())
            .context("write remote bootstrap script")?;
    }
    let output = child
        .wait_with_output()
        .context("wait for remote bootstrap command")?;
    ensure_success(output, "remote bootstrap")
}

fn render_remote_bootstrap_script(profile: &ProfileConfig, public_key: &str) -> String {
    let state_dir = if profile.remote_state_dir.starts_with('/') {
        shell_quote(profile.remote_state_dir.as_str())
    } else {
        format!(
            "\"${{HOME}}/{}\"",
            profile
                .remote_state_dir
                .trim_start_matches("~/")
                .trim_start_matches('/')
        )
    };
    format!(
        concat!(
            "set -eu\n",
            "STATE_DIR={state_dir}\n",
            "PORT={remote_port}\n",
            "HOSTKEY=\"$STATE_DIR/hostkey_ed25519\"\n",
            "AUTH_KEYS=\"$STATE_DIR/authorized_keys\"\n",
            "CONFIG=\"$STATE_DIR/sshd_config\"\n",
            "PIDFILE=\"$STATE_DIR/sshd.pid\"\n",
            "LOGFILE=\"$STATE_DIR/sshd.log\"\n",
            "mkdir -p \"$STATE_DIR\"\n",
            "chmod 700 \"$STATE_DIR\"\n",
            "SSHD_BIN=\"$(command -v sshd || true)\"\n",
            "if [ -z \"$SSHD_BIN\" ]; then\n",
            "  SSHD_BIN=/usr/sbin/sshd\n",
            "fi\n",
            "if [ ! -x \"$SSHD_BIN\" ]; then\n",
            "  echo \"missing sshd binary\" >&2\n",
            "  exit 1\n",
            "fi\n",
            "find_listener_pid() {{\n",
            "  if command -v lsof >/dev/null 2>&1; then\n",
            "    lsof -tiTCP:\"$PORT\" -sTCP:LISTEN -n -P 2>/dev/null | head -n 1\n",
            "    return 0\n",
            "  fi\n",
            "  if command -v ss >/dev/null 2>&1; then\n",
            "    python3 - \"$PORT\" <<'PY'\n",
            "import re\n",
            "import subprocess\n",
            "import sys\n",
            "port = sys.argv[1]\n",
            "result = subprocess.run([\"ss\", \"-ltnp\"], capture_output=True, text=True, check=False)\n",
            "needle = f\"127.0.0.1:{{port}}\"\n",
            "for line in result.stdout.splitlines():\n",
            "    if needle not in line:\n",
            "        continue\n",
            "    match = re.search(r\"pid=(\\\\d+)\", line)\n",
            "    if match:\n",
            "        print(match.group(1))\n",
            "        break\n",
            "PY\n",
            "    return 0\n",
            "  fi\n",
            "}}\n",
            "describe_pid() {{\n",
            "  ps -o pid=,user=,comm=,args= -p \"$1\" 2>/dev/null || true\n",
            "}}\n",
            "cleanup_listener() {{\n",
            "  listener_pid=\"$(find_listener_pid || true)\"\n",
            "  if [ -z \"$listener_pid\" ]; then\n",
            "    return 0\n",
            "  fi\n",
            "  listener_comm=\"$(ps -o comm= -p \"$listener_pid\" 2>/dev/null | tr -d ' ' || true)\"\n",
            "  listener_args=\"$(ps -o args= -p \"$listener_pid\" 2>/dev/null || true)\"\n",
            "  if [ \"$listener_comm\" != \"sshd\" ]; then\n",
            "    echo \"port $PORT already in use by: $(describe_pid \\\"$listener_pid\\\")\" >&2\n",
            "    exit 1\n",
            "  fi\n",
            "  case \"$listener_args\" in\n",
            "    *\"$CONFIG\"*|*\"$STATE_DIR\"* )\n",
            "      kill \"$listener_pid\" 2>/dev/null || true\n",
            "      sleep 1\n",
            "      ;;\n",
            "    *)\n",
            "      echo \"port $PORT already in use by another managed sshd: $(describe_pid \\\"$listener_pid\\\")\" >&2\n",
            "      exit 1\n",
            "      ;;\n",
            "  esac\n",
            "  listener_pid=\"$(find_listener_pid || true)\"\n",
            "  if [ -n \"$listener_pid\" ]; then\n",
            "    kill -9 \"$listener_pid\" 2>/dev/null || true\n",
            "    sleep 1\n",
            "  fi\n",
            "  listener_pid=\"$(find_listener_pid || true)\"\n",
            "  if [ -n \"$listener_pid\" ]; then\n",
            "    echo \"port $PORT still in use after cleanup: $(describe_pid \\\"$listener_pid\\\")\" >&2\n",
            "    exit 1\n",
            "  fi\n",
            "}}\n",
            "if [ ! -f \"$HOSTKEY\" ]; then\n",
            "  ssh-keygen -q -t ed25519 -N '' -f \"$HOSTKEY\"\n",
            "fi\n",
            "cat > \"$AUTH_KEYS\" <<'EOF'\n",
            "from=\"127.0.0.1\" {public_key}\n",
            "EOF\n",
            "chmod 600 \"$AUTH_KEYS\"\n",
            "cat > \"$CONFIG\" <<EOF\n",
            "Port $PORT\n",
            "ListenAddress 127.0.0.1\n",
            "HostKey $HOSTKEY\n",
            "AuthorizedKeysFile $AUTH_KEYS\n",
            "PasswordAuthentication no\n",
            "KbdInteractiveAuthentication no\n",
            "ChallengeResponseAuthentication no\n",
            "PubkeyAuthentication yes\n",
            "PermitRootLogin no\n",
            "PermitUserEnvironment no\n",
            "X11Forwarding no\n",
            "AllowAgentForwarding no\n",
            "AllowTcpForwarding yes\n",
            "PermitTunnel no\n",
            "UsePAM no\n",
            "PrintMotd no\n",
            "PrintLastLog no\n",
            "PidFile $PIDFILE\n",
            "Subsystem sftp internal-sftp\n",
            "EOF\n",
            "chmod 600 \"$CONFIG\"\n",
            "\"$SSHD_BIN\" -t -f \"$CONFIG\"\n",
            "if [ -f \"$PIDFILE\" ]; then\n",
            "  old_pid=\"$(cat \"$PIDFILE\" 2>/dev/null || true)\"\n",
            "  if [ -n \"$old_pid\" ]; then\n",
            "    kill \"$old_pid\" 2>/dev/null || true\n",
            "    sleep 1\n",
            "  fi\n",
            "fi\n",
            "cleanup_listener\n",
            "rm -f \"$PIDFILE\"\n",
            "nohup \"$SSHD_BIN\" -D -f \"$CONFIG\" -E \"$LOGFILE\" >/dev/null 2>&1 &\n",
            "new_pid=$!\n",
            "echo \"$new_pid\" > \"$PIDFILE\"\n",
            "chmod 600 \"$PIDFILE\"\n",
            "for _ in 1 2 3 4 5; do\n",
            "  if ! kill -0 \"$new_pid\" 2>/dev/null; then\n",
            "    echo \"sshd exited during bootstrap\" >&2\n",
            "    tail -n 50 \"$LOGFILE\" >&2 || true\n",
            "    exit 1\n",
            "  fi\n",
            "  sleep 1\n",
            "done\n"
        ),
        state_dir = state_dir,
        remote_port = profile.remote_sshd_port,
        public_key = public_key,
    )
}

fn outer_target(profile: &ProfileConfig) -> String {
    format!("{}@{}", profile.outer_user, profile.outer_host)
}

fn forward_spec(tunnel: &TunnelConfig) -> String {
    format!(
        "{}:{}:{}:{}",
        tunnel.bind_addr, tunnel.local_port, tunnel.remote_host, tunnel.remote_port
    )
}

fn ensure_success(output: Output, what: &str) -> Result<()> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    bail!("{what} failed: {detail}")
}

fn is_local_port_available(port: u16) -> bool {
    TcpListener::bind(("127.0.0.1", port)).is_ok()
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_profile() -> ProfileConfig {
        ProfileConfig {
            outer_host: "jump-host.example.com".to_owned(),
            outer_user: "pdel".to_owned(),
            outer_port: 22,
            jump_host_alias: "jumphost".to_owned(),
            remote_state_dir: ".portico-jumphost/default".to_owned(),
            local_jump_port: 57697,
            remote_sshd_port: 38555,
            host_user: "root".to_owned(),
            host_identity_file: "~/.ssh/id_ed25519".to_owned(),
            aliases: Default::default(),
            proxy_patterns: Vec::new(),
            tunnels: Vec::new(),
        }
    }

    #[test]
    fn remote_bootstrap_script_manages_pidfile_explicitly() {
        let script = render_remote_bootstrap_script(&sample_profile(), "ssh-ed25519 AAAATEST");
        assert!(
            script.contains(
                "nohup \"$SSHD_BIN\" -D -f \"$CONFIG\" -E \"$LOGFILE\" >/dev/null 2>&1 &"
            )
        );
        assert!(script.contains("echo \"$new_pid\" > \"$PIDFILE\""));
        assert!(script.contains("cleanup_listener"));
        assert!(script.contains("UsePAM no"));
        assert!(script.contains("PrintLastLog no"));
        assert!(script.contains("PidFile $PIDFILE"));
        assert!(script.contains("another managed sshd"));
    }
}
