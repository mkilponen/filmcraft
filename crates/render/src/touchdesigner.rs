//! Clip frames in, TouchDesigner frames out.
//!
//! FilmCraft does not embed TouchEngine (Derivative's Shared Use License is outside the
//! dependency allowlist, and the SDK is a C library). A clip's TouchDesigner effect picks a
//! process and an amount. Each cook sends one straight sRGB8 picture to a TCP server and, when
//! the reply is a same-size picture, replaces the working image. Anything else — bridge down,
//! bad reply, picture larger than 1080p — leaves the picture unchanged.
//!
//! The first cook aimed at `127.0.0.1:47321` starts that listener inside FilmCraft. Clip ▸
//! TouchDesigner ▸ Distortion (and the same submenu on a clip) puts the effect on the selected
//! clips; playback then cooks with no separate setup. A TouchDesigner script that already owns
//! the port (`docs/touchdesigner/filmcraft_bridge.py`) is used instead of the built-in listener.
//! The host must be an IP address; names are not resolved, so a project file cannot stall a cook
//! on DNS.
//!
//! Wire header, 20 bytes, little-endian:
//! magic `FCTD`, version `1`, kind (`1` request, `2` response), process id, status (`0` ok),
//! amount `0..=1000` (the Amount slider times 10), two reserved bytes, width `u32`, height `u32`,
//! then `width * height * 4` straight RGBA8 bytes. A non-zero status has no body.

use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use filmcraft_project::EffectInstance;

use crate::effects::{self, FxCtx};
use crate::image::Image;

const MAGIC: &[u8; 4] = b"FCTD";
const VERSION: u8 = 1;
const HEADER: usize = 20;
const KIND_REQUEST: u8 = 1;
const KIND_RESPONSE: u8 = 2;
const STATUS_OK: u8 = 0;
const STATUS_REJECTED: u8 = 1;

/// Largest picture sent across the bridge (1920×1080). Larger cooks stay on the original picture.
const MAX_PIXELS: usize = 1920 * 1080;

const CONNECT_TIMEOUT: Duration = Duration::from_millis(40);
const IO_TIMEOUT: Duration = Duration::from_millis(500);
const DOWN_FOR: Duration = Duration::from_millis(500);

static BRIDGE_DOWN: Mutex<Vec<(SocketAddr, Instant)>> = Mutex::new(Vec::new());

struct Header {
    kind: u8,
    process: u8,
    status: u8,
    amount: u16,
    w: u32,
    h: u32,
}

/// Apply the TouchDesigner effect. A missing bridge does not change `img`.
pub fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let Some(job) = Job::from_effect(img, e, cx) else { return };
    let Some(rgba) = exchange(&job) else { return };
    write_straight_srgb8(img, &rgba);
}

struct Job {
    addr: SocketAddr,
    process: u8,
    amount: u16,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Job {
    fn from_effect(img: &Image, e: &EffectInstance, cx: &FxCtx) -> Option<Self> {
        let addr = endpoint(effects::text(e, "host"), e.f64_at("port", cx.t))?;
        let (w, h, n) = frame_bytes(img.w, img.h)?;
        // `n` counts both the f32 pixels and the RGBA8 bytes: four channels either way.
        if img.px.len() != n {
            return None;
        }
        let process = u8::try_from(effects::choice(e, "process")).unwrap_or(u8::MAX);
        Some(Self { addr, process, amount: amount_milli(e.f64_at("amount", cx.t)), w: u32::try_from(w).ok()?, h: u32::try_from(h).ok()?, rgba: img.to_rgba8() })
    }
}

fn endpoint(host: &str, port: f64) -> Option<SocketAddr> {
    let host = host.trim();
    if host.is_empty() || host.len() > 64 {
        return None;
    }
    let ip: IpAddr = host.parse().ok()?;
    if !port.is_finite() {
        return None;
    }
    let port = port.round();
    if !(1.0..=65535.0).contains(&port) {
        return None;
    }
    Some(SocketAddr::new(ip, port as u16))
}

/// Amount slider `0..=100` to the wire range `0..=1000`.
fn amount_milli(amount: f64) -> u16 {
    if !amount.is_finite() {
        return 0;
    }
    (amount.clamp(0.0, 100.0) * 10.0).round() as u16
}

/// `(width, height, byte count)` when the picture is small enough to send.
fn frame_bytes(w: usize, h: usize) -> Option<(usize, usize, usize)> {
    let px = w.checked_mul(h)?;
    if px == 0 || px > MAX_PIXELS {
        return None;
    }
    Some((w, h, px.checked_mul(4)?))
}

fn exchange(job: &Job) -> Option<Vec<u8>> {
    // A bridge this call just bound is not "down" from an earlier miss, and its thread may need
    // one retry before `accept` runs.
    let fresh = arm_automatic(job.addr);
    if bridge_is_down(job.addr) && !fresh {
        return None;
    }
    if let Some(px) = exchange_once(job) {
        clear_down(job.addr);
        return Some(px);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if fresh {
        std::thread::sleep(Duration::from_millis(30));
        if let Some(px) = exchange_once(job) {
            clear_down(job.addr);
            return Some(px);
        }
    }
    mark_down(job.addr);
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn automatic_bridge(addr: SocketAddr) -> bool {
    addr == SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, filmcraft_project::effect::DEFAULT_PORT))
}

/// `true` when this call bound the built-in listener. An occupied port means TouchDesigner (or
/// the script) is already there; later cooks talk to it and this returns `false`.
#[cfg(not(target_arch = "wasm32"))]
fn arm_automatic(addr: SocketAddr) -> bool {
    if !automatic_bridge(addr) {
        return false;
    }
    let started = ensure_local_bridge();
    if started {
        clear_down(addr);
    }
    started
}

#[cfg(target_arch = "wasm32")]
fn arm_automatic(_: SocketAddr) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
static LOCAL_BRIDGE: Mutex<bool> = Mutex::new(false);

#[cfg(not(target_arch = "wasm32"))]
fn ensure_local_bridge() -> bool {
    let mut started = LOCAL_BRIDGE.lock().unwrap_or_else(PoisonError::into_inner);
    if *started {
        return false;
    }
    let addr = SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, filmcraft_project::effect::DEFAULT_PORT));
    match std::net::TcpListener::bind(addr) {
        Ok(listener) => {
            let spawned = std::thread::Builder::new()
                .name("touchdesigner-bridge".into())
                .spawn(move || {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serve(listener)));
                })
                .is_ok();
            if spawned {
                *started = true;
            }
            spawned
        }
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            *started = true;
            false
        }
        Err(_) => false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn serve(listener: std::net::TcpListener) {
    loop {
        let Ok((mut sock, _)) = listener.accept() else { continue };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handle_connection(&mut sock)));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn handle_connection(sock: &mut TcpStream) {
    let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
    let Some((process, amount, w, h, src)) = read_request(sock) else { return };
    match reference_rgba(process, amount, w as usize, h as usize, &src) {
        Some(out) => {
            let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status: STATUS_OK, amount, w, h });
            let _ = sock.write_all(&hdr);
            let _ = sock.write_all(&out);
        }
        None => {
            let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status: STATUS_REJECTED, amount, w, h });
            let _ = sock.write_all(&hdr);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_request(sock: &mut TcpStream) -> Option<(u8, u16, u32, u32, Vec<u8>)> {
    let mut hdr = [0u8; HEADER];
    sock.read_exact(&mut hdr).ok()?;
    let h = decode_header(&hdr)?;
    if h.kind != KIND_REQUEST {
        return None;
    }
    let n = frame_bytes(h.w as usize, h.h as usize)?.2;
    let mut body = Vec::new();
    body.try_reserve_exact(n).ok()?;
    body.resize(n, 0);
    sock.read_exact(&mut body).ok()?;
    Some((h.process, h.amount, h.w, h.h, body))
}

fn exchange_once(job: &Job) -> Option<Vec<u8>> {
    if job.rgba.len() != frame_bytes(job.w as usize, job.h as usize)?.2 {
        return None;
    }
    let mut stream = TcpStream::connect_timeout(&job.addr, CONNECT_TIMEOUT).ok()?;
    stream.set_nodelay(true).ok()?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    let header = encode_header(Header { kind: KIND_REQUEST, process: job.process, status: STATUS_OK, amount: job.amount, w: job.w, h: job.h });
    stream.write_all(&header).ok()?;
    stream.write_all(&job.rgba).ok()?;
    read_response(&mut stream, job.w, job.h)
}

fn read_response(stream: &mut TcpStream, w: u32, h: u32) -> Option<Vec<u8>> {
    let mut hdr = [0u8; HEADER];
    stream.read_exact(&mut hdr).ok()?;
    let header = decode_header(&hdr)?;
    if header.kind != KIND_RESPONSE || header.status != STATUS_OK || header.w != w || header.h != h {
        return None;
    }
    let n = frame_bytes(w as usize, h as usize)?.2;
    let mut body = Vec::new();
    body.try_reserve_exact(n).ok()?;
    body.resize(n, 0);
    stream.read_exact(&mut body).ok()?;
    Some(body)
}

fn encode_header(h: Header) -> [u8; HEADER] {
    let mut buf = [0u8; HEADER];
    buf[0..4].copy_from_slice(MAGIC);
    buf[4] = VERSION;
    buf[5] = h.kind;
    buf[6] = h.process;
    buf[7] = h.status;
    buf[8..10].copy_from_slice(&h.amount.to_le_bytes());
    buf[12..16].copy_from_slice(&h.w.to_le_bytes());
    buf[16..20].copy_from_slice(&h.h.to_le_bytes());
    buf
}

fn decode_header(buf: &[u8]) -> Option<Header> {
    if buf.len() < HEADER || buf[0..4] != MAGIC[..] || buf[4] != VERSION {
        return None;
    }
    Some(Header {
        kind: buf[5],
        process: buf[6],
        status: buf[7],
        amount: u16::from_le_bytes([buf[8], buf[9]]),
        w: u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]),
        h: u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]),
    })
}

fn write_straight_srgb8(img: &mut Image, rgba: &[u8]) {
    let Some((_, _, n)) = frame_bytes(img.w, img.h) else { return };
    if rgba.len() != n || img.px.len() != n {
        return;
    }
    for (dst, src) in img.px.as_chunks_mut::<4>().0.iter_mut().zip(rgba.as_chunks::<4>().0) {
        let a = src[3] as f32 / 255.0;
        dst[0] = filmcraft_color::srgb_to_linear(src[0] as f32 / 255.0) * a;
        dst[1] = filmcraft_color::srgb_to_linear(src[1] as f32 / 255.0) * a;
        dst[2] = filmcraft_color::srgb_to_linear(src[2] as f32 / 255.0) * a;
        dst[3] = a;
    }
}

fn bridge_is_down(addr: SocketAddr) -> bool {
    let guard = BRIDGE_DOWN.lock().unwrap_or_else(PoisonError::into_inner);
    guard.iter().any(|(a, until)| *a == addr && Instant::now() < *until)
}

fn mark_down(addr: SocketAddr) {
    let mut guard = BRIDGE_DOWN.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|(a, until)| *a != addr && Instant::now() < *until);
    if guard.len() >= 16 {
        guard.clear();
    }
    guard.push((addr, Instant::now() + DOWN_FOR));
}

fn clear_down(addr: SocketAddr) {
    let mut guard = BRIDGE_DOWN.lock().unwrap_or_else(PoisonError::into_inner);
    guard.retain(|(a, _)| *a != addr);
}

/// Integer processes shared with `docs/touchdesigner/filmcraft_bridge.py`.
///
/// Distortion shifts each row by `± amount * width / 8000` pixels, the sign flipping every
/// `max(height / 8, 1)` rows. RGB Split takes red from `x - shift`, blue from `x + shift`, and
/// leaves green and alpha on `x`. `amount` is `0..=1000`. The built-in listener calls this.
/// A TouchDesigner script that binds the port first is the processor instead.
#[cfg(not(target_arch = "wasm32"))]
fn reference_rgba(process: u8, amount: u16, w: usize, h: usize, src: &[u8]) -> Option<Vec<u8>> {
    let (_, _, n) = frame_bytes(w, h)?;
    if src.len() != n {
        return None;
    }
    let amp = i64::from(amount.min(1000)) * w as i64 / 8000;
    let mut dst = vec![0u8; n];
    match process {
        0 => {
            let half = (h / 8).max(1);
            for y in 0..h {
                let sign: i64 = if (y / half).is_multiple_of(2) { 1 } else { -1 };
                let dx = sign * amp;
                for x in 0..w {
                    let sx = (x as i64 + dx).clamp(0, w as i64 - 1) as usize;
                    let di = (y * w + x) * 4;
                    let si = (y * w + sx) * 4;
                    dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
                }
            }
        }
        1 => {
            let shift = amp.max(0);
            for y in 0..h {
                for x in 0..w {
                    let xi = x as i64;
                    let xr = (xi - shift).clamp(0, w as i64 - 1) as usize;
                    let xb = (xi + shift).clamp(0, w as i64 - 1) as usize;
                    let di = (y * w + x) * 4;
                    dst[di] = src[(y * w + xr) * 4];
                    dst[di + 1] = src[di + 1];
                    dst[di + 2] = src[(y * w + xb) * 4 + 2];
                    dst[di + 3] = src[di + 3];
                }
            }
        }
        _ => return None,
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpListener;
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};

    use filmcraft_project::{ParamValue, find_effect};
    use filmcraft_time::Tick;

    use super::*;

    fn cx() -> FxCtx<'static> {
        FxCtx {
            t: Tick::ZERO,
            px_scale: 1.0,
            seconds: 0.0,
            timecode: "00:00:00:00",
            clip_name: "x",
            project: None,
            env: None,
            frame_rate: 24.0,
            working: filmcraft_color::WorkingSpace::Rec709,
        }
    }

    fn effect_at(addr: SocketAddr, process: u32, amount: f64) -> EffectInstance {
        let mut e = find_effect("touchdesigner").unwrap().instance();
        e.params.get_mut("host").unwrap().value = ParamValue::Text(addr.ip().to_string());
        e.params.get_mut("port").unwrap().value = ParamValue::Float(f64::from(addr.port()));
        e.params.get_mut("process").unwrap().value = ParamValue::Choice(process);
        e.params.get_mut("amount").unwrap().value = ParamValue::Float(amount);
        e
    }

    /// White column on the left, so a one-pixel shift is visible after 8-bit quantisation.
    fn column() -> Image {
        let mut img = Image::filled(8, 8, [0.0, 0.0, 0.0, 1.0]);
        for y in 0..8 {
            let i = (y * 8) * 4;
            img.px[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
        img
    }

    fn quantised(img: &Image) -> Image {
        let rgba = img.to_rgba8();
        let mut out = img.clone();
        write_straight_srgb8(&mut out, &rgba);
        out
    }

    fn expect(img: &Image, process: u8, amount: u16) -> Image {
        let rgba = img.to_rgba8();
        let processed = reference_rgba(process, amount, img.w, img.h, &rgba).unwrap();
        let mut out = img.clone();
        write_straight_srgb8(&mut out, &processed);
        out
    }

    fn read_request(sock: &mut TcpStream) -> Option<(u8, u16, u32, u32, Vec<u8>)> {
        let mut hdr = [0u8; HEADER];
        sock.read_exact(&mut hdr).ok()?;
        let h = decode_header(&hdr)?;
        if h.kind != KIND_REQUEST {
            return None;
        }
        let n = frame_bytes(h.w as usize, h.h as usize)?.2;
        let mut body = vec![0u8; n];
        sock.read_exact(&mut body).ok()?;
        Some((h.process, h.amount, h.w, h.h, body))
    }

    fn reply(sock: &mut TcpStream, process: u8, status: u8, amount: u16, w: u32, h: u32, body: Option<&[u8]>) {
        let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status, amount, w, h });
        let _ = sock.write_all(&hdr);
        if let Some(body) = body {
            let _ = sock.write_all(body);
        }
    }

    /// Accept up to `limit` connections, answering with [`reference_rgba`] (status 1 when it refuses).
    fn serve_reference(limit: usize) -> (SocketAddr, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut handled = 0;
            while handled < limit && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = sock.set_write_timeout(Some(Duration::from_secs(2)));
                        if let Some((process, amount, w, h, src)) = read_request(&mut sock) {
                            match reference_rgba(process, amount, w as usize, h as usize, &src) {
                                Some(out) => reply(&mut sock, process, STATUS_OK, amount, w, h, Some(&out)),
                                None => reply(&mut sock, process, STATUS_REJECTED, amount, w, h, None),
                            }
                        }
                        handled += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        });
        (addr, handle)
    }

    #[test]
    fn distortion_and_rgb_split_match_the_reference_server() {
        let (addr, handle) = serve_reference(2);
        for (process, channel) in [(0u32, 0usize), (1, 0)] {
            let src = column();
            let mut img = src.clone();
            apply(&mut img, &effect_at(addr, process, 100.0), &cx());
            let want = expect(&src, process as u8, 1000);
            assert_eq!(img.px, want.px, "process {process}");
            assert_ne!(img.px, quantised(&src).px, "process {process} changed a pixel");
            // Distortion moves the white column; RGB split keeps green on it and shifts red.
            if process == 0 {
                assert!(img.get(1, 1)[channel] > 0.9, "odd rows sample one pixel to the right");
                assert!(img.get(0, 0)[channel] < 0.1, "even rows shift the white column off the left");
            } else {
                assert!(img.get(0, 0)[1] > 0.9, "green stays on the white column");
                assert!(img.get(1, 0)[0] > 0.9, "red is taken from the pixel to the left");
                assert!(img.get(0, 0)[2] < 0.1, "blue is taken from the pixel to the right");
            }
        }
        handle.join().unwrap();
    }

    #[test]
    fn a_closed_port_a_name_and_a_rejected_process_leave_the_picture() {
        let src = column();
        let mut closed = src.clone();
        let mut e = effect_at(SocketAddr::from(([127, 0, 0, 1], 1)), 0, 100.0);
        apply(&mut closed, &e, &cx());
        assert_eq!(closed.px, src.px, "connection refused keeps the picture");

        e.params.get_mut("host").unwrap().value = ParamValue::Text("localhost".into());
        let mut named = src.clone();
        apply(&mut named, &e, &cx());
        assert_eq!(named.px, src.px, "a host name is not resolved");

        let (addr, handle) = serve_reference(1);
        let mut rejected = src.clone();
        apply(&mut rejected, &effect_at(addr, 9, 100.0), &cx());
        assert_eq!(rejected.px, src.px, "an unknown process is not a picture");
        handle.join().unwrap();
    }

    #[test]
    fn a_short_or_wrong_sized_reply_is_not_applied() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut n = 0;
            while n < 2 && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut sock, _)) => {
                        let _ = sock.set_read_timeout(Some(Duration::from_secs(2)));
                        if let Some((process, amount, w, h, _)) = read_request(&mut sock) {
                            if n == 0 {
                                reply(&mut sock, process, STATUS_OK, amount, w, h, Some(&[1, 2, 3]));
                            } else {
                                reply(&mut sock, process, STATUS_OK, amount, w.saturating_add(1), h, None);
                            }
                        }
                        n += 1;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
                    Err(_) => break,
                }
            }
        });
        let src = column();
        for _ in 0..2 {
            clear_down(addr);
            let mut img = src.clone();
            apply(&mut img, &effect_at(addr, 0, 100.0), &cx());
            assert_eq!(img.px, src.px);
        }
        handle.join().unwrap();
    }

    #[test]
    fn frame_limits_and_amount_are_bounded() {
        assert!(frame_bytes(0, 4).is_none());
        assert!(frame_bytes(1920, 1080).is_some());
        assert!(frame_bytes(1921, 1080).is_none());
        assert_eq!(amount_milli(100.0), 1000);
        assert_eq!(amount_milli(-4.0), 0);
        assert_eq!(amount_milli(f64::NAN), 0);
        assert_eq!(amount_milli(1e9), 1000);
        assert!(endpoint("127.0.0.1", 47321.0).is_some());
        assert!(endpoint("localhost", 47321.0).is_none());
        assert!(endpoint("127.0.0.1", f64::NAN).is_none());
        assert!(endpoint("127.0.0.1", 0.0).is_none());
        assert!(endpoint("127.0.0.1", 80_000.0).is_none());
    }

    #[test]
    fn the_default_effect_starts_the_bridge_and_cooks() {
        let mut img = Image::filled(32, 8, [0.0, 0.0, 0.0, 1.0]);
        for y in 0..8 {
            let i = y * 32 * 4;
            img.px[i..i + 4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
        }
        let before = img.px.clone();
        let e = find_effect("touchdesigner").unwrap().instance();
        apply(&mut img, &e, &cx());
        assert_ne!(img.px, before, "choosing the effect cooks Distortion without a separate server");
        assert!(img.get(0, 0)[0] < 0.1, "even rows shift the white column off the left");
        assert!(img.get(1, 1)[0] > 0.9, "odd rows sample one pixel to the right");
    }

    #[test]
    fn the_touchdesigner_script_uses_this_wire_contract() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/touchdesigner/filmcraft_bridge.py");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("bridge script {}: {e}", path.display()));
        assert!(text.contains("FCTD"), "magic");
        assert!(text.contains(&format!("DEFAULT_PORT = {}", filmcraft_project::effect::DEFAULT_PORT)));
        assert!(text.contains("HEADER = 20"));
        assert!(text.contains("amount * w // 8000"), "shift shared with reference_rgba");
        assert!(text.contains("h // 8"), "distortion band shared with reference_rgba");
        assert!(text.contains("MAX_PIXELS = 1920 * 1080"));
    }
}
