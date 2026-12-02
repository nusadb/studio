//! SSH tunnels: a server behind a bastion is reached through `ssh -L`, run by the system's
//! OpenSSH client (on Windows 10 and later, macOS and Linux it is already installed). Studio
//! connects to the local end of the tunnel. A tunnel is shared by every session to the same
//! server and closed when Studio exits.

use std::collections::HashMap;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::model::SshTunnel;

/// Open tunnels by what they forward to: the child process and its local port.
static TUNNELS: Mutex<Option<HashMap<String, (Child, u16)>>> = Mutex::new(None);

/// The environment variable that makes Studio answer as `SSH_ASKPASS` with a password.
pub const ASKPASS_ENV: &str = "NUSADB_STUDIO_SSH_PASSWORD";

/// The local port that forwards to `host:port` through `ssh`, opening the tunnel if it is
/// not open yet. Waits until the tunnel accepts connections.
///
/// # Errors
///
/// The reason the tunnel could not be opened, in the words of `ssh` when it said why.
pub fn local_port(ssh: &SshTunnel, host: &str, port: u16) -> Result<u16, String> {
    let key = format!("{}@{}:{}>{host}:{port}", ssh.user, ssh.host, ssh.port);
    let mut guard = TUNNELS.lock().unwrap_or_else(PoisonError::into_inner);
    let tunnels = guard.get_or_insert_with(HashMap::new);
    if let Some((child, local)) = tunnels.get_mut(&key) {
        if matches!(child.try_wait(), Ok(None)) {
            return Ok(*local);
        }
        tunnels.remove(&key);
    }
    let local = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_err(|e| format!("No free local port for the SSH tunnel: {e}"))?
        .port();
    let mut command = Command::new("ssh");
    command
        .arg("-N")
        .arg("-L")
        .arg(format!("127.0.0.1:{local}:{host}:{port}"))
        .arg("-p")
        .arg(ssh.port.to_string())
        .args(["-o", "ExitOnForwardFailure=yes"])
        .args(["-o", "StrictHostKeyChecking=accept-new"])
        .args(["-o", "ServerAliveInterval=30"])
        .args(["-o", "ConnectTimeout=10"]);
    if !ssh.key_path.is_empty() {
        command.arg("-i").arg(&ssh.key_path);
    }
    if ssh.password.is_empty() {
        command.args(["-o", "BatchMode=yes"]);
    } else {
        // OpenSSH asks this program for the password; Studio answers with it and exits.
        if let Ok(me) = std::env::current_exe() {
            command
                .env("SSH_ASKPASS", me)
                .env("SSH_ASKPASS_REQUIRE", "force")
                .env(ASKPASS_ENV, &ssh.password)
                .env(
                    "DISPLAY",
                    std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into()),
                );
        }
        command.args(["-o", "NumberOfPasswordPrompts=1"]);
    }
    command
        .arg(format!("{}@{}", ssh.user, ssh.host))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up for the ssh process.
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start ssh ({e}). Install the OpenSSH client."))?;
    let started = Instant::now();
    loop {
        if TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], local)),
            Duration::from_millis(200),
        )
        .is_ok()
        {
            tunnels.insert(key, (child, local));
            return Ok(local);
        }
        if let Ok(Some(_)) = child.try_wait() {
            let mut said = String::new();
            if let Some(mut err) = child.stderr.take() {
                let _ = err.read_to_string(&mut said);
            }
            // ssh's notes about known hosts are not the reason it stopped.
            let said: Vec<&str> = said
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("Warning: Permanently added"))
                .collect();
            let said = said.join(" ");
            return Err(if said.is_empty() {
                "The SSH tunnel closed before it was ready.".to_owned()
            } else {
                format!("SSH: {said}")
            });
        }
        if started.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            return Err("The SSH tunnel did not open within 15 seconds.".to_owned());
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

/// Close every tunnel (Studio is exiting).
pub fn close_all() {
    let mut guard = TUNNELS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(tunnels) = guard.as_mut() {
        for (_, (mut child, _)) in tunnels.drain() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
