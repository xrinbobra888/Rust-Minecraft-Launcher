//! Discord Rich Presence over the local IPC pipe (no external crates).
//!
//! Protocol: each frame is `[opcode u32 LE][length u32 LE][json]`
//! on `\\?\pipe\discord-ipc-N`. Handshake (opcode 0) sends the Discord
//! application Client ID; activity updates are opcode 1 `SET_ACTIVITY`.
//! The Client ID must belong to a Discord application the user created
//! at discord.com/developers - without one this module stays inactive.

use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Clone, Debug)]
pub struct DiscordActivity {
    pub details: String,
    pub state: String,
    pub start_ts: i64,
    pub large_image: String,
    pub large_text: String,
    pub small_image: String,
    pub small_text: String,
}

pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Start the RPC thread. Returns None when no Client ID is configured.
pub fn spawn(client_id: String) -> Option<Sender<DiscordActivity>> {
    let client_id = client_id.trim().to_string();
    if client_id.is_empty() {
        return None;
    }
    let (tx, rx) = channel::<DiscordActivity>();
    std::thread::spawn(move || {
        run(rx, client_id);
    });
    Some(tx)
}

fn nonce() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs().wrapping_mul(1_000_003))
        .unwrap_or(42);
    format!("{}", nanos)
}

fn write_frame<W: Write>(w: &mut W, opcode: u32, payload: &serde_json::Value) -> Result<(), String> {
    let bytes = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    w.write_all(&opcode.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&(bytes.len() as u32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    w.write_all(&bytes).map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())
}

fn read_frame<R: Read>(r: &mut R) -> Result<(), String> {
    let mut header = [0u8; 8];
    r.read_exact(&mut header).map_err(|e| e.to_string())?;
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    if len > 1024 * 1024 {
        return Err("frame too large".to_string());
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        r.read_exact(&mut payload).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(windows)]
fn connect_and_handshake(client_id: &str) -> Option<std::fs::File> {
    for i in 0..10 {
        let path = format!(r"\\?\pipe\discord-ipc-{}", i);
        let mut pipe = match std::fs::OpenOptions::new().read(true).write(true).open(&path) {
            Ok(pipe) => pipe,
            Err(_) => continue,
        };
        let handshake = serde_json::json!({
            "v": 1,
            "client_id": client_id,
        });
        if write_frame(&mut pipe, 0, &handshake).is_err() {
            continue;
        }
        // READY dispatch; ignore contents, failure just drops the pipe.
        let _ = read_frame(&mut pipe);
        return Some(pipe);
    }
    None
}

#[cfg(not(windows))]
fn connect_and_handshake(_client_id: &str) -> Option<std::fs::File> {
    None
}

fn send_activity(pipe: &mut std::fs::File, act: &DiscordActivity) -> Result<(), String> {
    let mut activity = serde_json::json!({
        "details": act.details,
        "state": act.state,
        "timestamps": { "start": act.start_ts },
    });
    if !act.large_image.is_empty() {
        activity["assets"] = serde_json::json!({
            "large_image": act.large_image,
            "large_text": act.large_text,
            "small_image": act.small_image,
            "small_text": act.small_text,
        });
    }
    let payload = serde_json::json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": std::process::id(),
            "activity": activity,
        },
        "nonce": nonce(),
    });
    write_frame(pipe, 1, &payload)?;
    // Discord replies with the activity; drain it so the pipe stays clean.
    let _ = read_frame(pipe);
    Ok(())
}

fn run(rx: Receiver<DiscordActivity>, client_id: String) {
    let mut pipe: Option<std::fs::File> = None;
    let mut pending: Option<DiscordActivity> = None;
    loop {
        if pipe.is_none() {
            // Wait for work before (re)connecting.
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(act) => pending = Some(act),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
            // Drain any newer updates so we send only the freshest.
            while let Ok(act) = rx.try_recv() {
                pending = Some(act);
            }
            pipe = connect_and_handshake(&client_id);
            if pipe.is_none() {
                std::thread::sleep(Duration::from_secs(3));
                continue;
            }
        }
        let act = match pending.take() {
            Some(act) => act,
            None => match rx.recv() {
                Ok(act) => act,
                Err(_) => break,
            },
        };
        let failed = match pipe.as_mut() {
            Some(p) => send_activity(p, &act).is_err(),
            None => false,
        };
        if failed {
            pipe = None;
            pending = Some(act);
        }
    }
}
