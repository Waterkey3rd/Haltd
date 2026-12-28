//! `haltd dap`: connects an editor's stdio to the daemon, starting it if
//! needed. Messages pass through unchanged.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::thread;

use crate::launch::{
    ensure_channel_daemon, LaunchEntry, LaunchPolicy, LaunchProfile, ResolvedExecutable,
};

fn pump(mut from: impl Read, mut to: impl Write) -> io::Result<()> {
    let mut buffer = [0u8; 16 * 1024];
    loop {
        let count = from.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        to.write_all(&buffer[..count])?;
        to.flush()?;
    }
}

/// Both channels verify the HTTP identity before opening a DAP connection.
pub fn run(profile: &LaunchProfile, executable: &ResolvedExecutable) -> Result<(), String> {
    let outcome = ensure_channel_daemon(
        LaunchEntry::Dap,
        profile,
        executable,
        LaunchPolicy::default(),
    );
    if !outcome.is_ready() {
        return Err(serde_json::json!(outcome).to_string());
    }
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, profile.dap_port)).map_err(|err| {
        format!(
            "failed connecting DAP on 127.0.0.1:{}: {err}",
            profile.dap_port
        )
    })?;
    bridge_stream(stream).map_err(|err| err.to_string())
}

fn bridge_stream(stream: TcpStream) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let inbound = stream.try_clone()?;
    let closer = stream.try_clone()?;
    thread::spawn(move || {
        let _ = pump(io::stdin().lock(), inbound);
        let _ = closer.shutdown(Shutdown::Write);
    });
    pump(stream, io::stdout().lock())
}
