use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::error::{KyoError, KyoResult};

const ENC_RAW: i32 = 0;
const ENC_COPY_RECT: i32 = 1;
const ENC_DESKTOP_SIZE: i32 = -223;

/// USB HID-safe pacing for QEMU `usb-kbd` (~8ms poll interval, small event queue)
/// so macOS never drops key-up edges or gets stuck auto-repeating characters.
const KEY_HOLD_MS: u64 = 22;
const KEY_GAP_MS: u64 = 22;
const SHIFT_SETTLE_MS: u64 = 25;
const MOD_KEYS: [u32; 4] = [0xffe1, 0xffe3, 0xffe9, 0xffeb];

#[derive(Debug, Clone)]
pub enum VncEvent {
    Connecting { endpoint: String },
    Connected { width: u16, height: u16, name: String },
    Frame { width: u16, height: u16, bgra: Vec<u8> },
    Typing { active: bool },
    Disconnected { reason: String },
}

#[derive(Debug, Clone)]
pub enum VncInput {
    Pointer { x: u16, y: u16, button_mask: u8 },
    Key { keysym: u32, down: bool },
    TypeText(String),
    ReleaseAll,
    Refresh,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QueuedKey {
    keysym: u32,
    down: bool,
    delay_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RfbVersion {
    pub major: u8,
    pub minor: u8,
}

pub fn parse_rfb_version(banner: &[u8]) -> Option<RfbVersion> {
    if banner.len() < 12 || !banner.starts_with(b"RFB ") || banner[7] != b'.' {
        return None;
    }
    let major = std::str::from_utf8(&banner[4..7]).ok()?.parse::<u8>().ok()?;
    let minor = std::str::from_utf8(&banner[8..11]).ok()?.parse::<u8>().ok()?;
    Some(RfbVersion { major, minor })
}

/// Copies a 32-bpp BGRA `Raw` rectangle directly into `fb` (forcing alpha to 0xFF).
#[allow(clippy::too_many_arguments)]
pub fn apply_raw_rect_bgra(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    rx: usize,
    ry: usize,
    rw: usize,
    rh: usize,
    src: &[u8],
) {
    for row in 0..rh {
        let dy = ry + row;
        if dy >= fb_h {
            break;
        }
        let max_cols = rw.min(fb_w.saturating_sub(rx));
        let src_off = row * rw * 4;
        let dst_off = (dy * fb_w + rx) * 4;
        for col in 0..max_cols {
            let si = src_off + col * 4;
            let di = dst_off + col * 4;
            if si + 4 <= src.len() && di + 4 <= fb.len() {
                fb[di] = src[si];
                fb[di + 1] = src[si + 1];
                fb[di + 2] = src[si + 2];
                fb[di + 3] = 255;
            }
        }
    }
}

/// Copies a rectangle within `fb` safely even when source and destination overlap.
#[allow(clippy::too_many_arguments)]
pub fn apply_copy_rect_bgra(
    fb: &mut [u8],
    fb_w: usize,
    fb_h: usize,
    src_x: usize,
    src_y: usize,
    dst_x: usize,
    dst_y: usize,
    rw: usize,
    rh: usize,
) {
    if src_x >= fb_w || src_y >= fb_h || dst_x >= fb_w || dst_y >= fb_h {
        return;
    }
    let cols = rw.min(fb_w - src_x).min(fb_w - dst_x);
    let rows = rh.min(fb_h - src_y).min(fb_h - dst_y);
    let mut row_buf = vec![0u8; cols * 4];

    if dst_y > src_y {
        for row in (0..rows).rev() {
            let s = ((src_y + row) * fb_w + src_x) * 4;
            let d = ((dst_y + row) * fb_w + dst_x) * 4;
            row_buf.copy_from_slice(&fb[s..s + cols * 4]);
            fb[d..d + cols * 4].copy_from_slice(&row_buf);
        }
    } else {
        for row in 0..rows {
            let s = ((src_y + row) * fb_w + src_x) * 4;
            let d = ((dst_y + row) * fb_w + dst_x) * 4;
            row_buf.copy_from_slice(&fb[s..s + cols * 4]);
            fb[d..d + cols * 4].copy_from_slice(&row_buf);
        }
    }
}

pub fn shift_us_symbol(ch: char) -> Option<char> {
    Some(match ch {
        '1' => '!',
        '2' => '@',
        '3' => '#',
        '4' => '$',
        '5' => '%',
        '6' => '^',
        '7' => '&',
        '8' => '*',
        '9' => '(',
        '0' => ')',
        '-' => '_',
        '=' => '+',
        '[' => '{',
        ']' => '}',
        '\\' => '|',
        ';' => ':',
        '\'' => '"',
        ',' => '<',
        '.' => '>',
        '/' => '?',
        '`' => '~',
        _ => return None,
    })
}

pub fn char_needs_shift(ch: char) -> bool {
    ch.is_ascii_uppercase()
        || matches!(
            ch,
            '!' | '@' | '#' | '$' | '%' | '^' | '&' | '*' | '(' | ')' | '_' | '+' | '{' | '}'
                | '|' | ':' | '"' | '<' | '>' | '?' | '~'
        )
}

/// Maps a GPUI key name (plus optional `key_char` and `shift` state) to an X11 keysym.
pub fn map_key_to_keysym(key: &str, key_char: Option<&str>, shift: bool) -> Option<u32> {
    match key {
        "enter" => return Some(0xff0d),
        "backspace" => return Some(0xff08),
        "tab" => return Some(0xff09),
        "escape" => return Some(0xff1b),
        "space" => return Some(0x0020),
        "delete" => return Some(0xffff),
        "home" => return Some(0xff50),
        "left" => return Some(0xff51),
        "up" => return Some(0xff52),
        "right" => return Some(0xff53),
        "down" => return Some(0xff54),
        "pageup" => return Some(0xff55),
        "pagedown" => return Some(0xff56),
        "end" => return Some(0xff57),
        "insert" => return Some(0xff63),
        "shift" => return Some(0xffe1),
        "control" => return Some(0xffe3),
        "alt" => return Some(0xffe9),
        "platform" | "super" => return Some(0xffeb),
        "capslock" => return Some(0xffe5),
        "f1" => return Some(0xffbe),
        "f2" => return Some(0xffbf),
        "f3" => return Some(0xffc0),
        "f4" => return Some(0xffc1),
        "f5" => return Some(0xffc2),
        "f6" => return Some(0xffc3),
        "f7" => return Some(0xffc4),
        "f8" => return Some(0xffc5),
        "f9" => return Some(0xffc6),
        "f10" => return Some(0xffc7),
        "f11" => return Some(0xffc8),
        "f12" => return Some(0xffc9),
        _ => {}
    }

    if let Some(mut ch) = key_char.and_then(|s| s.chars().next()) {
        if shift {
            if ch.is_ascii_lowercase() {
                ch = ch.to_ascii_uppercase();
            } else if let Some(sym) = shift_us_symbol(ch) {
                ch = sym;
            }
        }
        let code = ch as u32;
        if (0x20..=0x7e).contains(&code) || (0xa0..=0xff).contains(&code) {
            return Some(code);
        }
        return Some(0x0100_0000 | code);
    }

    if key.chars().count() == 1
        && let Some(mut ch) = key.chars().next()
    {
        if shift {
            if ch.is_ascii_lowercase() {
                ch = ch.to_ascii_uppercase();
            } else if let Some(sym) = shift_us_symbol(ch) {
                ch = sym;
            }
        }
        let code = ch as u32;
        if (0x20..=0x7e).contains(&code) {
            return Some(code);
        }
    }
    None
}

async fn send_key_event(stream: &mut TcpStream, keysym: u32, down: bool) -> KyoResult<()> {
    let mut pkt = [0u8; 8];
    pkt[0] = 4;
    pkt[1] = u8::from(down);
    pkt[4..8].copy_from_slice(&keysym.to_be_bytes());
    stream.write_all(&pkt).await?;
    stream.flush().await?;
    Ok(())
}

/// Compiles `text` into a non-blocking queue of paced RFB key transitions.
/// Coalesces `Shift_L` across runs of shifted characters and enforces >= 22ms
/// hold/gap intervals so QEMU `usb-kbd` never drops a key-up edge.
fn build_typing_queue(text: &str) -> VecDeque<QueuedKey> {
    let mut queue = VecDeque::new();
    for (idx, m) in MOD_KEYS.iter().enumerate() {
        let delay = if idx + 1 == MOD_KEYS.len() {
            SHIFT_SETTLE_MS
        } else {
            4
        };
        queue.push_back(QueuedKey {
            keysym: *m,
            down: false,
            delay_ms: delay,
        });
    }

    let mut shift_down = false;
    for ch in text.chars() {
        match ch {
            '\r' => continue,
            '\n' => {
                if shift_down {
                    queue.push_back(QueuedKey {
                        keysym: 0xffe1,
                        down: false,
                        delay_ms: SHIFT_SETTLE_MS,
                    });
                    shift_down = false;
                }
                queue.push_back(QueuedKey {
                    keysym: 0xff0d,
                    down: true,
                    delay_ms: KEY_HOLD_MS,
                });
                queue.push_back(QueuedKey {
                    keysym: 0xff0d,
                    down: false,
                    delay_ms: KEY_GAP_MS,
                });
            }
            '\t' => {
                if shift_down {
                    queue.push_back(QueuedKey {
                        keysym: 0xffe1,
                        down: false,
                        delay_ms: SHIFT_SETTLE_MS,
                    });
                    shift_down = false;
                }
                queue.push_back(QueuedKey {
                    keysym: 0xff09,
                    down: true,
                    delay_ms: KEY_HOLD_MS,
                });
                queue.push_back(QueuedKey {
                    keysym: 0xff09,
                    down: false,
                    delay_ms: KEY_GAP_MS,
                });
            }
            c if c.is_ascii() && (0x20..=0x7e).contains(&(c as u32)) => {
                let want_shift = char_needs_shift(c);
                if want_shift != shift_down {
                    queue.push_back(QueuedKey {
                        keysym: 0xffe1,
                        down: want_shift,
                        delay_ms: SHIFT_SETTLE_MS,
                    });
                    shift_down = want_shift;
                }
                let ks = c as u32;
                queue.push_back(QueuedKey {
                    keysym: ks,
                    down: true,
                    delay_ms: KEY_HOLD_MS,
                });
                queue.push_back(QueuedKey {
                    keysym: ks,
                    down: false,
                    delay_ms: KEY_GAP_MS,
                });
            }
            c => {
                if shift_down {
                    queue.push_back(QueuedKey {
                        keysym: 0xffe1,
                        down: false,
                        delay_ms: SHIFT_SETTLE_MS,
                    });
                    shift_down = false;
                }
                let ks = 0x0100_0000 | (c as u32);
                queue.push_back(QueuedKey {
                    keysym: ks,
                    down: true,
                    delay_ms: KEY_HOLD_MS,
                });
                queue.push_back(QueuedKey {
                    keysym: ks,
                    down: false,
                    delay_ms: KEY_GAP_MS,
                });
            }
        }
    }

    if shift_down {
        queue.push_back(QueuedKey {
            keysym: 0xffe1,
            down: false,
            delay_ms: SHIFT_SETTLE_MS,
        });
    }
    queue
}

async fn release_held_keys(stream: &mut TcpStream, held: &mut HashSet<u32>) -> KyoResult<()> {
    let extras: Vec<u32> = held.drain().collect();
    for ks in extras {
        send_key_event(stream, ks, false).await?;
    }
    for m in MOD_KEYS {
        send_key_event(stream, m, false).await?;
    }
    Ok(())
}

/// Runs a pure-Rust RFB 003.008 VNC session loop on Tokio with automatic connect retry
/// while QEMU is spinning up its local VNC socket.
pub async fn run_vnc_session(
    host: String,
    port: u16,
    input_rx: flume::Receiver<VncInput>,
    event_tx: flume::Sender<VncEvent>,
    cancel: CancellationToken,
) {
    let endpoint = format!("{host}:{port}");
    let _ = event_tx
        .send_async(VncEvent::Connecting {
            endpoint: endpoint.clone(),
        })
        .await;

    // Retry briefly while QEMU initializes the VNC listener.
    let mut stream = None;
    for _ in 0..30 {
        if cancel.is_cancelled() {
            return;
        }
        match tokio::time::timeout(Duration::from_millis(800), TcpStream::connect(&endpoint)).await {
            Ok(Ok(s)) => {
                let _ = s.set_nodelay(true);
                stream = Some(s);
                break;
            }
            _ => {
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }

    let Some(stream) = stream else {
        let _ = event_tx
            .send_async(VncEvent::Disconnected {
                reason: format!("Could not connect to VNC at {endpoint}"),
            })
            .await;
        return;
    };

    if let Err(err) = serve_rfb(stream, &input_rx, &event_tx, &cancel).await
        && !err.is_cancelled()
    {
        let _ = event_tx
            .send_async(VncEvent::Disconnected {
                reason: err.to_string(),
            })
            .await;
    }
}

async fn serve_rfb(
    mut stream: TcpStream,
    input_rx: &flume::Receiver<VncInput>,
    event_tx: &flume::Sender<VncEvent>,
    cancel: &CancellationToken,
) -> KyoResult<()> {
    // 1. Version handshake
    let mut banner = [0u8; 12];
    stream.read_exact(&mut banner).await?;
    let ver = parse_rfb_version(&banner).ok_or_else(|| KyoError::Vm {
        code: "VNC_BAD_BANNER",
        message: format!("Invalid RFB banner: {}", String::from_utf8_lossy(&banner)),
    })?;
    let reply_ver = if ver.major == 3 && ver.minor >= 8 {
        b"RFB 003.008\n"
    } else if ver.major == 3 && ver.minor == 7 {
        b"RFB 003.007\n"
    } else {
        b"RFB 003.003\n"
    };
    stream.write_all(reply_ver).await?;

    // 2. Security handshake (None = 1)
    if ver.major == 3 && ver.minor >= 7 {
        let count = stream.read_u8().await? as usize;
        if count == 0 {
            let reason = read_rfb_string(&mut stream).await?;
            return Err(KyoError::Vm {
                code: "VNC_AUTH_FAILED",
                message: reason,
            });
        }
        let mut types = vec![0u8; count];
        stream.read_exact(&mut types).await?;
        if !types.contains(&1) {
            return Err(KyoError::Vm {
                code: "VNC_AUTH_UNSUPPORTED",
                message: format!("Server does not offer SecurityType::None (got {types:?})"),
            });
        }
        stream.write_all(&[1u8]).await?;
        if ver.minor >= 8 {
            let result = stream.read_u32().await?;
            if result != 0 {
                let reason = read_rfb_string(&mut stream).await.unwrap_or_default();
                return Err(KyoError::Vm {
                    code: "VNC_AUTH_FAILED",
                    message: reason,
                });
            }
        }
    } else {
        let sec_type = stream.read_u32().await?;
        if sec_type != 1 {
            return Err(KyoError::Vm {
                code: "VNC_AUTH_UNSUPPORTED",
                message: format!("Unsupported RFB 3.3 security type: {sec_type}"),
            });
        }
    }

    // 3. ClientInit (shared=1) + ServerInit
    stream.write_all(&[1u8]).await?;
    let mut fb_w = stream.read_u16().await? as usize;
    let mut fb_h = stream.read_u16().await? as usize;
    let mut _server_pf = [0u8; 16];
    stream.read_exact(&mut _server_pf).await?;
    let name = read_rfb_string(&mut stream).await?;

    // 4. Request native 32-bpp BGRA little-endian pixel format (matches GPUI RenderImage 1:1).
    let set_pf: [u8; 20] = [
        0, 0, 0, 0, // msg type 0 + padding
        32, 24, 0, 1, // bpp=32, depth=24, big_endian=0, true_color=1
        0, 255, 0, 255, 0, 255, // r_max, g_max, b_max = 255
        16, 8, 0, // r_shift=16, g_shift=8, b_shift=0 -> B,G,R,X in memory!
        0, 0, 0, // padding
    ];
    stream.write_all(&set_pf).await?;

    // 5. Encodings: CopyRect, Raw, DesktopSize
    let mut set_enc = Vec::with_capacity(4 + 3 * 4);
    set_enc.extend_from_slice(&[2, 0, 0, 3]);
    set_enc.extend_from_slice(&ENC_COPY_RECT.to_be_bytes());
    set_enc.extend_from_slice(&ENC_RAW.to_be_bytes());
    set_enc.extend_from_slice(&ENC_DESKTOP_SIZE.to_be_bytes());
    stream.write_all(&set_enc).await?;

    let _ = event_tx
        .send_async(VncEvent::Connected {
            width: fb_w as u16,
            height: fb_h as u16,
            name,
        })
        .await;

    let mut fb = vec![0u8; fb_w.saturating_mul(fb_h).saturating_mul(4)];
    send_fb_update_request(&mut stream, false, fb_w as u16, fb_h as u16).await?;

    let mut poll_tick = tokio::time::interval(Duration::from_millis(16));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut msg_type = [0u8; 1];
    let mut held_keys: HashSet<u32> = HashSet::new();
    let mut typing_queue: VecDeque<QueuedKey> = VecDeque::new();
    let mut next_type_at: Option<Instant> = None;

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                let _ = release_held_keys(&mut stream, &mut held_keys).await;
                return Err(KyoError::Cancelled);
            }
            _ = async {
                match next_type_at {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                if let Some(ev) = typing_queue.pop_front() {
                    if ev.down {
                        held_keys.insert(ev.keysym);
                    } else {
                        held_keys.remove(&ev.keysym);
                    }
                    send_key_event(&mut stream, ev.keysym, ev.down).await?;
                    if typing_queue.is_empty() {
                        next_type_at = None;
                        let _ = event_tx.try_send(VncEvent::Typing { active: false });
                    } else {
                        next_type_at = Some(Instant::now() + Duration::from_millis(ev.delay_ms));
                    }
                } else {
                    next_type_at = None;
                }
            }
            _ = poll_tick.tick() => {
                // Drain queued input events with zero blocking.
                while let Ok(inp) = input_rx.try_recv() {
                    match inp {
                        VncInput::Pointer { x, y, button_mask } => {
                            let mut pkt = [0u8; 6];
                            pkt[0] = 5;
                            pkt[1] = button_mask;
                            pkt[2..4].copy_from_slice(&x.to_be_bytes());
                            pkt[4..6].copy_from_slice(&y.to_be_bytes());
                            stream.write_all(&pkt).await?;
                        }
                        VncInput::Key { keysym, down } => {
                            // Avoid interleaving manual keys while automated paste typing runs.
                            if !typing_queue.is_empty() {
                                continue;
                            }
                            if down {
                                held_keys.insert(keysym);
                            } else {
                                held_keys.remove(&keysym);
                            }
                            send_key_event(&mut stream, keysym, down).await?;
                        }
                        VncInput::TypeText(text) => {
                            typing_queue.clear();
                            release_held_keys(&mut stream, &mut held_keys).await?;
                            typing_queue = build_typing_queue(&text);
                            if typing_queue.is_empty() {
                                next_type_at = None;
                                let _ = event_tx.try_send(VncEvent::Typing { active: false });
                            } else {
                                next_type_at = Some(Instant::now() + Duration::from_millis(SHIFT_SETTLE_MS));
                                let _ = event_tx.try_send(VncEvent::Typing { active: true });
                            }
                        }
                        VncInput::ReleaseAll => {
                            typing_queue.clear();
                            next_type_at = None;
                            release_held_keys(&mut stream, &mut held_keys).await?;
                            let _ = event_tx.try_send(VncEvent::Typing { active: false });
                        }
                        VncInput::Refresh => {
                            send_fb_update_request(&mut stream, false, fb_w as u16, fb_h as u16).await?;
                        }
                    }
                }
            }
            res = stream.read_exact(&mut msg_type) => {
                let _ = res?;
                match msg_type[0] {
                    0 => {
                        // FramebufferUpdate
                        let _pad = stream.read_u8().await?;
                        let num_rects = stream.read_u16().await? as usize;
                        let mut changed = false;

                        for _ in 0..num_rects {
                            let rx = stream.read_u16().await? as usize;
                            let ry = stream.read_u16().await? as usize;
                            let rw = stream.read_u16().await? as usize;
                            let rh = stream.read_u16().await? as usize;
                            let enc = stream.read_i32().await?;

                            match enc {
                                ENC_RAW => {
                                    let len = rw.saturating_mul(rh).saturating_mul(4);
                                    let mut raw = vec![0u8; len];
                                    stream.read_exact(&mut raw).await?;
                                    apply_raw_rect_bgra(&mut fb, fb_w, fb_h, rx, ry, rw, rh, &raw);
                                    changed = true;
                                }
                                ENC_COPY_RECT => {
                                    let sx = stream.read_u16().await? as usize;
                                    let sy = stream.read_u16().await? as usize;
                                    apply_copy_rect_bgra(&mut fb, fb_w, fb_h, sx, sy, rx, ry, rw, rh);
                                    changed = true;
                                }
                                ENC_DESKTOP_SIZE => {
                                    fb_w = rw.max(1);
                                    fb_h = rh.max(1);
                                    fb.resize(fb_w.saturating_mul(fb_h).saturating_mul(4), 0);
                                    fb.fill(0);
                                    let _ = event_tx
                                        .send_async(VncEvent::Connected {
                                            width: fb_w as u16,
                                            height: fb_h as u16,
                                            name: "Anathema".to_owned(),
                                        })
                                        .await;
                                }
                                other => {
                                    return Err(KyoError::Vm {
                                        code: "VNC_BAD_ENCODING",
                                        message: format!("Unexpected RFB encoding: {other}"),
                                    });
                                }
                            }
                        }

                        if changed {
                            // Drop oldest unconsumed frame if UI is temporarily busy.
                            if event_tx.is_full() {
                                // Keep channel moving without stalling the socket.
                            } else {
                                let _ = event_tx.try_send(VncEvent::Frame {
                                    width: fb_w as u16,
                                    height: fb_h as u16,
                                    bgra: fb.clone(),
                                });
                            }
                        }

                        send_fb_update_request(&mut stream, true, fb_w as u16, fb_h as u16).await?;
                    }
                    1 => {
                        // SetColourMapEntries (skip)
                        let _pad = stream.read_u8().await?;
                        let _first = stream.read_u16().await?;
                        let count = stream.read_u16().await? as usize;
                        let mut skip = vec![0u8; count * 6];
                        stream.read_exact(&mut skip).await?;
                    }
                    2 => {
                        // Bell (ignore)
                    }
                    3 => {
                        // ServerCutText (skip)
                        let mut pad = [0u8; 3];
                        stream.read_exact(&mut pad).await?;
                        let len = stream.read_u32().await? as usize;
                        let mut skip = vec![0u8; len.min(1024 * 1024)];
                        stream.read_exact(&mut skip).await?;
                    }
                    other => {
                        return Err(KyoError::Vm {
                            code: "VNC_BAD_MESSAGE",
                            message: format!("Unexpected RFB server message type: {other}"),
                        });
                    }
                }
            }
        }
    }
}

async fn send_fb_update_request(
    stream: &mut TcpStream,
    incremental: bool,
    w: u16,
    h: u16,
) -> KyoResult<()> {
    let mut pkt = [0u8; 10];
    pkt[0] = 3;
    pkt[1] = u8::from(incremental);
    pkt[6..8].copy_from_slice(&w.to_be_bytes());
    pkt[8..10].copy_from_slice(&h.to_be_bytes());
    stream.write_all(&pkt).await?;
    Ok(())
}

async fn read_rfb_string(stream: &mut TcpStream) -> KyoResult<String> {
    let len = stream.read_u32().await? as usize;
    let mut buf = vec![0u8; len.min(4096)];
    stream.read_exact(&mut buf).await?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfb_handshake_version() {
        assert_eq!(
            parse_rfb_version(b"RFB 003.008\n"),
            Some(RfbVersion { major: 3, minor: 8 })
        );
        assert!(parse_rfb_version(b"HTTP/1.1 200").is_none());
    }

    #[test]
    fn applies_raw_and_copy_rect_bgra() {
        let mut fb = vec![0u8; 4 * 4 * 4];
        let pixel = [10u8, 20, 30, 0];
        apply_raw_rect_bgra(&mut fb, 4, 4, 1, 1, 1, 1, &pixel);
        let idx = (4 + 1) * 4;
        assert_eq!(&fb[idx..idx + 4], &[10, 20, 30, 255]);

        apply_copy_rect_bgra(&mut fb, 4, 4, 1, 1, 2, 2, 1, 1);
        let dst = (2 * 4 + 2) * 4;
        assert_eq!(&fb[dst..dst + 4], &[10, 20, 30, 255]);
    }

    #[test]
    fn maps_special_and_ascii_keys_to_x11_keysyms() {
        assert_eq!(map_key_to_keysym("enter", None, false), Some(0xff0d));
        assert_eq!(map_key_to_keysym("escape", None, false), Some(0xff1b));
        assert_eq!(map_key_to_keysym("a", Some("A"), true), Some(b'A' as u32));
        assert_eq!(map_key_to_keysym("2", None, true), Some(b'@' as u32));
        assert_eq!(map_key_to_keysym("2", Some("2"), true), Some(b'@' as u32));
        assert_eq!(map_key_to_keysym("x", None, false), Some(b'x' as u32));
        assert!(char_needs_shift('@'));
        assert!(char_needs_shift('A'));
        assert!(!char_needs_shift('a'));
        assert!(!char_needs_shift('2'));
    }

    #[test]
    fn typing_queue_coalesces_shift_and_releases_every_key() {
        let q = build_typing_queue("ABCdef");
        let shift_downs = q.iter().filter(|k| k.keysym == 0xffe1 && k.down).count();
        assert_eq!(shift_downs, 1);

        let mut held = HashSet::new();
        for ev in &q {
            if ev.down {
                held.insert(ev.keysym);
                assert!(ev.delay_ms >= 20);
            } else {
                held.remove(&ev.keysym);
            }
        }
        assert!(held.is_empty(), "left keys pressed: {held:?}");
    }
}
