//! Clip frames in, TouchDesigner frames out.
//!
//! FilmCraft does not embed TouchEngine (Derivative's Shared Use License is outside the
//! dependency allowlist, and the SDK is a C library). A clip's TouchDesigner effect cooks an
//! ordered chain of modules. Each module sends one straight sRGB8 picture to a TCP server and,
//! when the reply is a same-size picture, that picture is the input of the next module. Anything
//! else — bridge down, bad reply, picture larger than 1080p — stops the chain there.
//!
//! The first cook aimed at `127.0.0.1:47321` starts that listener inside FilmCraft. Clip ▸
//! TouchDesigner… opens the chain editor. A TouchDesigner script that already owns
//! the port (`docs/touchdesigner/filmcraft_bridge.py`) is used instead of the built-in listener.
//! The host must be an IP address; names are not resolved, so a project file cannot stall a cook
//! on DNS.
//!
//! Wire header, 20 bytes, little-endian:
//! magic `FCTD`, version `1`, kind (`1` request, `2` response), process id, status (`0` ok),
//! amount `0..=1000`, parameter count `u16` (0 means cook from `amount` alone), width `u32`,
//! height `u32`, then `width * height * 4` straight RGBA8 bytes, then that many little-endian
//! `i32` parameters. A non-zero status has no body. The first parameter is the module's main
//! slider mapped onto `0..=1000`; it is also stored in `amount` so an older listener still cooks.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use filmcraft_project::{EffectInstance, ParamValue};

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
    /// How many i32 module parameters follow the picture. Zero keeps the original amount-only cook.
    nparams: u16,
    w: u32,
    h: u32,
}

/// One imported picture a video-input module can feed into a second connector.
pub struct CookPicture<'a> {
    pub node: u32,
    pub w: usize,
    pub h: usize,
    pub rgba: &'a [u8],
}

/// Cook `src` with the built-in kernels. The chain editor's preview uses this so a looping
/// picture does not open a TCP connection on the UI thread. The bytes are straight sRGB8, the
/// same picture the built-in listener would return. `None` means the cook did not finish; the
/// caller keeps the source. An empty cook order is the clip plugged into Out.
#[cfg(not(target_arch = "wasm32"))]
pub fn cook_local(src: &[u8], w: usize, h: usize, e: &EffectInstance) -> Option<Vec<u8>> {
    cook_local_with(src, w, h, e, &[])
}

/// [`cook_local`] with the pictures plugged into video-input modules.
#[cfg(not(target_arch = "wasm32"))]
pub fn cook_local_with(src: &[u8], w: usize, h: usize, e: &EffectInstance, pictures: &[CookPicture<'_>]) -> Option<Vec<u8>> {
    cook_local_timed(src, w, h, e, pictures, filmcraft_time::Tick::ZERO, None)
}

/// [`cook_local_with`] at a timeline tick. `bpm` is the sequence tempo. Without one, LFOs and
/// envelopes leave each slider where it was set.
#[cfg(not(target_arch = "wasm32"))]
pub fn cook_local_timed(
    src: &[u8],
    w: usize,
    h: usize,
    e: &EffectInstance,
    pictures: &[CookPicture<'_>],
    tick: filmcraft_time::Tick,
    bpm: Option<f64>,
) -> Option<Vec<u8>> {
    let (_, _, n) = frame_bytes(w, h)?;
    if src.len() != n {
        return None;
    }
    let chain = filmcraft_project::effect::chain_of(e);
    if chain.is_empty() {
        return cook_one(LocalIn { src, extra: None, effect: e, module: effects::choice(e, "process"), link: None, clock: Clock { tick, bpm } }, w, h);
    }
    let sources = filmcraft_project::effect::sources_of(e);
    let stored = filmcraft_project::effect::cables_of(e);
    let cables = filmcraft_project::effect::active_cables(&chain, &sources, stored.as_deref());
    let order = filmcraft_project::effect::cook_order(&chain, &cables)?;
    if order.is_empty() {
        return Some(src.to_vec());
    }
    let mut cooked: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    for id in order {
        let from = filmcraft_project::effect::incoming_at(&cables, id, 0).unwrap_or(filmcraft_project::effect::CLIP_PORT);
        let input = picture(&cooked, src, from)?;
        let extra = second_picture(&cooked, src, pictures, &sources, &cables, id, (w, h));
        let module = chain.iter().find(|link| link.id == id)?.module;
        let out = cook_one(LocalIn { src: &input, extra: extra.as_deref(), effect: e, module, link: Some(id), clock: Clock { tick, bpm } }, w, h)?;
        cooked.insert(id, out);
    }
    let sink = filmcraft_project::effect::incoming(&cables, filmcraft_project::effect::OUT_PORT)?;
    if sink == filmcraft_project::effect::CLIP_PORT { Some(src.to_vec()) } else { cooked.remove(&sink) }
}

#[cfg(target_arch = "wasm32")]
pub fn cook_local(src: &[u8], w: usize, h: usize, e: &EffectInstance) -> Option<Vec<u8>> {
    cook_local_with(src, w, h, e, &[])
}

#[cfg(target_arch = "wasm32")]
pub fn cook_local_with(src: &[u8], w: usize, h: usize, e: &EffectInstance, pictures: &[CookPicture<'_>]) -> Option<Vec<u8>> {
    cook_local_timed(src, w, h, e, pictures, filmcraft_time::Tick::ZERO, None)
}

#[cfg(target_arch = "wasm32")]
pub fn cook_local_timed(
    src: &[u8],
    w: usize,
    h: usize,
    e: &EffectInstance,
    pictures: &[CookPicture<'_>],
    tick: filmcraft_time::Tick,
    bpm: Option<f64>,
) -> Option<Vec<u8>> {
    let _ = (src, w, h, e, pictures, tick, bpm);
    None
}

#[derive(Clone, Copy)]
struct Clock {
    tick: filmcraft_time::Tick,
    bpm: Option<f64>,
}

fn clock_from(cx: &FxCtx) -> Clock {
    Clock { tick: cx.env.and_then(|env| env.timeline_tick()).unwrap_or(filmcraft_time::Tick::ZERO), bpm: cx.env.and_then(|env| env.tempo_bpm()) }
}

#[cfg(not(target_arch = "wasm32"))]
struct LocalIn<'a> {
    src: &'a [u8],
    extra: Option<&'a [u8]>,
    effect: &'a EffectInstance,
    module: u32,
    link: Option<u32>,
    clock: Clock,
}

fn cook_one(job: LocalIn<'_>, w: usize, h: usize) -> Option<Vec<u8>> {
    let process = u8::try_from(job.module).ok()?;
    let params = module_wire(job.effect, process, filmcraft_time::Tick::ZERO, job.link, job.clock);
    crate::td_kernels::cook_inputs(process, w, h, job.src, &params, job.extra)
}

struct SecondCook<'a> {
    effect: &'a EffectInstance,
    time: filmcraft_time::Tick,
    clock: Clock,
    process: u8,
    id: u32,
}

#[cfg(not(target_arch = "wasm32"))]
fn cook_second(job: SecondCook<'_>, w: usize, h: usize, input: &[u8], extra: Option<&[u8]>) -> Option<Vec<u8>> {
    let params = module_wire(job.effect, job.process, job.time, Some(job.id), job.clock);
    crate::td_kernels::cook_inputs(job.process, w, h, input, &params, extra)
}

#[cfg(target_arch = "wasm32")]
fn cook_second(job: SecondCook<'_>, w: usize, h: usize, input: &[u8], extra: Option<&[u8]>) -> Option<Vec<u8>> {
    let _ = (job, w, h, input, extra);
    None
}

fn second_applied(
    cooked: &BTreeMap<u32, Vec<u8>>,
    original: &[u8],
    sources: &[filmcraft_project::effect::TdSource],
    cables: &[filmcraft_project::effect::TdCable],
    id: u32,
    size: (usize, usize),
    cx: &FxCtx,
) -> Option<Vec<u8>> {
    let from = filmcraft_project::effect::incoming_at(cables, id, 1)?;
    if from == filmcraft_project::effect::CLIP_PORT || cooked.contains_key(&from) {
        return picture(cooked, original, from);
    }
    let source = sources.iter().find(|source| source.id == from)?;
    if source.item == 0 {
        return None;
    }
    cx.env?.imported_picture(source.item, size.0, size.1)
}

fn picture(cooked: &BTreeMap<u32, Vec<u8>>, original: &[u8], from: u32) -> Option<Vec<u8>> {
    if from == filmcraft_project::effect::CLIP_PORT { Some(original.to_vec()) } else { cooked.get(&from).cloned() }
}

fn second_picture(
    cooked: &BTreeMap<u32, Vec<u8>>,
    original: &[u8],
    pictures: &[CookPicture<'_>],
    sources: &[filmcraft_project::effect::TdSource],
    cables: &[filmcraft_project::effect::TdCable],
    id: u32,
    size: (usize, usize),
) -> Option<Vec<u8>> {
    let from = filmcraft_project::effect::incoming_at(cables, id, 1)?;
    if from == filmcraft_project::effect::CLIP_PORT || cooked.contains_key(&from) {
        return picture(cooked, original, from);
    }
    let source = sources.iter().find(|source| source.id == from)?;
    if source.item == 0 {
        return None;
    }
    let picture = pictures.iter().find(|picture| picture.node == source.id)?;
    fit_rgba(picture.rgba, picture.w, picture.h, size.0, size.1)
}

fn fit_rgba(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Option<Vec<u8>> {
    let (_, _, n) = frame_bytes(dw, dh)?;
    let sn = sw.checked_mul(sh)?.checked_mul(4)?;
    if src.len() != sn {
        return None;
    }
    if dw == sw && dh == sh {
        return Some(src.to_vec());
    }
    let mut out = vec![0u8; n];
    for y in 0..dh {
        let sy = y.saturating_mul(sh) / dh;
        for x in 0..dw {
            let sx = x.saturating_mul(sw) / dw;
            let si = sy.saturating_mul(sw).saturating_add(sx).saturating_mul(4);
            let di = y.saturating_mul(dw).saturating_add(x).saturating_mul(4);
            let Some(px) = src.get(si..si.saturating_add(4)) else { continue };
            let Some(dst) = out.get_mut(di..di.saturating_add(4)) else { continue };
            dst.copy_from_slice(px);
        }
    }
    Some(out)
}

/// Apply the TouchDesigner effect. Cables choose which output feeds which input. Out is the
/// picture. A missing bridge leaves the picture unchanged.
pub fn apply(img: &mut Image, e: &EffectInstance, cx: &FxCtx) {
    let chain = filmcraft_project::effect::chain_of(e);
    if chain.is_empty() {
        if let Some(job) = Job::from_effect(img, e, cx)
            && let Some(rgba) = exchange(&job)
        {
            write_straight_srgb8(img, &rgba);
        }
        return;
    }
    let sources = filmcraft_project::effect::sources_of(e);
    let stored = filmcraft_project::effect::cables_of(e);
    let cables = filmcraft_project::effect::active_cables(&chain, &sources, stored.as_deref());
    apply_cables(img, e, cx, &chain, &cables);
}

fn apply_cables(img: &mut Image, e: &EffectInstance, cx: &FxCtx, chain: &[filmcraft_project::effect::TdLink], cables: &[filmcraft_project::effect::TdCable]) {
    let Some(order) = filmcraft_project::effect::cook_order(chain, cables) else { return };
    if order.is_empty() {
        return;
    }
    let Some((w, h, n)) = frame_bytes(img.w, img.h) else { return };
    if img.px.len() != n {
        return;
    }
    let sources = filmcraft_project::effect::sources_of(e);
    let original = img.to_rgba8();
    let mut cooked: BTreeMap<u32, Vec<u8>> = BTreeMap::new();
    for id in order {
        let src = filmcraft_project::effect::incoming_at(cables, id, 0).unwrap_or(filmcraft_project::effect::CLIP_PORT);
        let Some(input) = picture(&cooked, &original, src) else { return };
        let extra = second_applied(&cooked, &original, &sources, cables, id, (w, h), cx);
        let Some(link) = chain.iter().find(|link| link.id == id) else { return };
        let Ok(process) = u8::try_from(link.module) else { return };
        let out = if extra.is_some() {
            let Some(out) = cook_second(SecondCook { effect: e, time: cx.t, clock: clock_from(cx), process, id }, w, h, &input, extra.as_deref()) else {
                return;
            };
            out
        } else {
            let Some(job) = Job::from_rgba(e, cx, process, id, w, h, &input) else { return };
            let Some(out) = exchange(&job) else { return };
            if out.len() != n {
                return;
            }
            out
        };
        cooked.insert(id, out);
    }
    let Some(sink) = filmcraft_project::effect::incoming(cables, filmcraft_project::effect::OUT_PORT) else { return };
    if sink == filmcraft_project::effect::CLIP_PORT {
        return;
    }
    let Some(px) = cooked.get(&sink) else { return };
    write_straight_srgb8(img, px);
}

struct Job {
    addr: SocketAddr,
    process: u8,
    amount: u16,
    params: Vec<i32>,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

impl Job {
    fn from_effect(img: &Image, e: &EffectInstance, cx: &FxCtx) -> Option<Self> {
        let process = u8::try_from(effects::choice(e, "process")).unwrap_or(u8::MAX);
        Self::build(img, e, cx, process, None)
    }

    fn from_rgba(e: &EffectInstance, cx: &FxCtx, process: u8, link: u32, w: usize, h: usize, rgba: &[u8]) -> Option<Self> {
        let addr = endpoint(effects::text(e, "host"), e.f64_at("port", cx.t))?;
        let (_, _, n) = frame_bytes(w, h)?;
        if rgba.len() != n {
            return None;
        }
        let params = module_wire(e, process, cx.t, Some(link), clock_from(cx));
        let amount = params.first().and_then(|v| u16::try_from((*v).clamp(0, 1000)).ok()).unwrap_or(0);
        Some(Self { addr, process, amount, params, w: u32::try_from(w).ok()?, h: u32::try_from(h).ok()?, rgba: rgba.to_vec() })
    }

    fn build(img: &Image, e: &EffectInstance, cx: &FxCtx, process: u8, link: Option<u32>) -> Option<Self> {
        let addr = endpoint(effects::text(e, "host"), e.f64_at("port", cx.t))?;
        let (w, h, n) = frame_bytes(img.w, img.h)?;
        // `n` counts both the f32 pixels and the RGBA8 bytes: four channels either way.
        if img.px.len() != n {
            return None;
        }
        let params = module_wire(e, process, cx.t, link, clock_from(cx));
        let amount = params.first().and_then(|v| u16::try_from((*v).clamp(0, 1000)).ok()).unwrap_or(0);
        Some(Self { addr, process, amount, params, w: u32::try_from(w).ok()?, h: u32::try_from(h).ok()?, rgba: img.to_rgba8() })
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

/// The selected module's controls, in definition order.
///
/// The first float is mapped from its slider onto `0..=1000`, which is the strength the cooks
/// already used. Later floats are the slider value times 10. Choices and booleans are sent as
/// themselves. A colour is `red<<16 | green<<8 | blue`.
fn module_wire(e: &EffectInstance, process: u8, t: filmcraft_time::Tick, link: Option<u32>, clock: Clock) -> Vec<i32> {
    let Some(name) = filmcraft_project::effect::PROCESSES.get(usize::from(process)) else { return Vec::new() };
    let Some(def) = e.def() else { return Vec::new() };
    let chain = filmcraft_project::effect::chain_of(e);
    let mods = filmcraft_project::effect::sanitize_mods(&chain, &filmcraft_project::effect::mods_of(e));
    let mut out = Vec::new();
    let mut primary = true;
    for pd in def.params.iter().filter(|p| p.group == Some(name)) {
        if out.len() >= 8 {
            break;
        }
        let key = match link {
            Some(id) => filmcraft_project::effect::link_key(id, pd.id),
            None => pd.id.to_string(),
        };
        let wired = Wired { primary, legacy: link.is_none(), t, link, mods: &mods, clock };
        out.push(wire_value(e, pd, &key, &wired));
        primary = false;
    }
    out
}

struct Wired<'a> {
    primary: bool,
    legacy: bool,
    t: filmcraft_time::Tick,
    link: Option<u32>,
    mods: &'a [filmcraft_project::effect::TdMod],
    clock: Clock,
}

fn wire_value(e: &EffectInstance, pd: &filmcraft_project::ParamDef, key: &str, w: &Wired<'_>) -> i32 {
    use filmcraft_project::ParamKind;
    match pd.kind {
        ParamKind::Float { min, max, .. } => {
            let v = stored_float(e, pd, key, w);
            if !v.is_finite() {
                return 0;
            }
            let v = if min <= max { v.clamp(min, max) } else { v };
            if w.primary {
                let span = max - min;
                if span <= f64::EPSILON {
                    return 0;
                }
                (((v - min) / span).clamp(0.0, 1.0) * 1000.0).round() as i32
            } else {
                (v * 10.0).round() as i32
            }
        }
        ParamKind::Choice(_) => i32::try_from(stored_choice(e, pd, key, w.t)).unwrap_or(0),
        ParamKind::Bool => i32::from(stored_bool(e, pd, key, w.t)),
        ParamKind::Color => {
            let c = stored_color(e, pd, key, w.t);
            let byte = |x: f32| i32::from((x.clamp(0.0, 1.0) * 255.0).round() as u8);
            (byte(c[0]) << 16) | (byte(c[1]) << 8) | byte(c[2])
        }
        _ => 0,
    }
}

/// A link reads `td.l{id}.{param}` and, when that key is absent, the definition default.
/// The older single-process effect reads the unscoped key, and its main slider still accepts `amount`.
fn stored_float(e: &EffectInstance, pd: &filmcraft_project::ParamDef, key: &str, w: &Wired<'_>) -> f64 {
    let base = if e.params.contains_key(key) {
        e.f64_at(key, w.t)
    } else if w.legacy && w.primary && e.params.contains_key("amount") {
        e.f64_at("amount", w.t)
    } else {
        pd.default.as_f64().unwrap_or(0.0)
    };
    let Some(id) = w.link else { return base };
    let filmcraft_project::ParamKind::Float { min, max, .. } = pd.kind else { return base };
    filmcraft_project::effect::modulate(
        base,
        min,
        max,
        w.mods,
        filmcraft_project::effect::ModAt { link: id, param: pd.id, tick: w.clock.tick, bpm: w.clock.bpm },
    )
}

fn stored_choice(e: &EffectInstance, pd: &filmcraft_project::ParamDef, key: &str, t: filmcraft_time::Tick) -> u32 {
    if let Some(ParamValue::Choice(c)) = e.param(key).map(|p| p.value_at(t)) {
        return c;
    }
    match pd.default {
        ParamValue::Choice(c) => c,
        _ => 0,
    }
}

fn stored_bool(e: &EffectInstance, pd: &filmcraft_project::ParamDef, key: &str, t: filmcraft_time::Tick) -> bool {
    e.param(key).and_then(|p| p.value_at(t).as_bool()).or_else(|| pd.default.as_bool()).unwrap_or(false)
}

fn stored_color(e: &EffectInstance, pd: &filmcraft_project::ParamDef, key: &str, t: filmcraft_time::Tick) -> [f32; 4] {
    e.param(key).and_then(|p| p.value_at(t).as_color()).or_else(|| pd.default.as_color()).unwrap_or([0.0, 0.0, 0.0, 1.0])
}

/// Amount slider `0..=100` to the wire range `0..=1000`.
#[cfg(test)]
fn amount_milli(amount: f64) -> u16 {
    if !amount.is_finite() {
        return 0;
    }
    (amount.clamp(0.0, 100.0) * 10.0).round() as u16
}

/// `(width, height, byte count)` when the picture is small enough to send.
pub(crate) fn frame_bytes(w: usize, h: usize) -> Option<(usize, usize, usize)> {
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
    let Some((process, amount, params, w, h, src)) = read_request(sock) else { return };
    match reference_with(process, amount, &params, w as usize, h as usize, &src) {
        Some(out) => {
            let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status: STATUS_OK, amount, nparams: 0, w, h });
            let _ = sock.write_all(&hdr);
            let _ = sock.write_all(&out);
        }
        None => {
            let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status: STATUS_REJECTED, amount, nparams: 0, w, h });
            let _ = sock.write_all(&hdr);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn read_request(sock: &mut TcpStream) -> Option<(u8, u16, Vec<i32>, u32, u32, Vec<u8>)> {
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
    let count = usize::from(h.nparams);
    if count > 8 {
        return None;
    }
    let mut params = Vec::new();
    if count > 0 {
        let mut raw = vec![0u8; count.saturating_mul(4)];
        sock.read_exact(&mut raw).ok()?;
        for chunk in raw.as_chunks::<4>().0 {
            params.push(i32::from_le_bytes(*chunk));
        }
    }
    Some((h.process, h.amount, params, h.w, h.h, body))
}

fn exchange_once(job: &Job) -> Option<Vec<u8>> {
    if job.rgba.len() != frame_bytes(job.w as usize, job.h as usize)?.2 {
        return None;
    }
    let mut stream = TcpStream::connect_timeout(&job.addr, CONNECT_TIMEOUT).ok()?;
    stream.set_nodelay(true).ok()?;
    stream.set_read_timeout(Some(IO_TIMEOUT)).ok()?;
    stream.set_write_timeout(Some(IO_TIMEOUT)).ok()?;
    // One value already rides in `amount`. Extra values follow the picture. An older listener
    // never reads those bytes, and closing with them still queued resets the connection, so
    // they are sent only when the module has more than its main slider.
    let nparams = if job.params.len() <= 1 { 0 } else { u16::try_from(job.params.len().min(8)).unwrap_or(0) };
    let header = encode_header(Header { kind: KIND_REQUEST, process: job.process, status: STATUS_OK, amount: job.amount, nparams, w: job.w, h: job.h });
    stream.write_all(&header).ok()?;
    stream.write_all(&job.rgba).ok()?;
    if nparams > 0 {
        for value in job.params.iter().take(usize::from(nparams)) {
            stream.write_all(&value.to_le_bytes()).ok()?;
        }
    }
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
    buf[10..12].copy_from_slice(&h.nparams.to_le_bytes());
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
        nparams: u16::from_le_bytes([buf[10], buf[11]]),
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
/// The process index is [`filmcraft_project::effect::PROCESSES`]. `amount` is `0..=1000`.
/// The built-in listener calls this. A TouchDesigner script that binds the port first is the
/// processor instead, and it has to implement the same indexes.
#[cfg(not(target_arch = "wasm32"))]
fn reference_rgba(process: u8, amount: u16, w: usize, h: usize, src: &[u8]) -> Option<Vec<u8>> {
    let (_, _, n) = frame_bytes(w, h)?;
    if src.len() != n {
        return None;
    }
    crate::td_kernels::cook(process, amount, w, h, src)
}

#[cfg(not(target_arch = "wasm32"))]
fn reference_with(process: u8, amount: u16, params: &[i32], w: usize, h: usize, src: &[u8]) -> Option<Vec<u8>> {
    if params.is_empty() {
        reference_rgba(process, amount, w, h, src)
    } else {
        let (_, _, n) = frame_bytes(w, h)?;
        if src.len() != n {
            return None;
        }
        crate::td_kernels::cook_params(process, w, h, src, params)
    }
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
        if let Some(id) = e.def().and_then(|d| {
            let name = filmcraft_project::effect::PROCESSES.get(process as usize)?;
            d.params.iter().find(|p| p.group == Some(*name)).map(|p| p.id)
        }) && let Some(slot) = e.params.get_mut(id)
        {
            slot.value = ParamValue::Float(amount);
        }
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

    fn read_request(sock: &mut TcpStream) -> Option<(u8, u16, Vec<i32>, u32, u32, Vec<u8>)> {
        super::read_request(sock)
    }

    fn reply(sock: &mut TcpStream, process: u8, status: u8, amount: u16, w: u32, h: u32, body: Option<&[u8]>) {
        let hdr = encode_header(Header { kind: KIND_RESPONSE, process, status, amount, nparams: 0, w, h });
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
                        if let Some((process, amount, params, w, h, src)) = read_request(&mut sock) {
                            match reference_with(process, amount, &params, w as usize, h as usize, &src) {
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
        apply(&mut rejected, &effect_at(addr, 255, 100.0), &cx());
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
                        if let Some((process, amount, _, w, h, _)) = read_request(&mut sock) {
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
    fn an_extra_parameter_reaches_the_cook() {
        let (addr, handle) = serve_reference(1);
        let src = column();
        let mut img = src.clone();
        let mut e = effect_at(addr, 5, 0.0);
        e.params.get_mut("td.level.brightness").unwrap().value = ParamValue::Float(100.0);
        apply(&mut img, &e, &cx());
        assert!(img.get(1, 0)[0] > 0.9, "level brightness lifts a black pixel");
        assert!(img.get(0, 0)[0] > 0.9, "level brightness lifts the white column too");
        handle.join().unwrap();
    }

    #[test]
    fn the_default_distortion_slider_is_the_old_amount() {
        let e = find_effect("touchdesigner").unwrap().instance();
        assert_eq!(module_wire(&e, 0, Tick::ZERO, None, Clock { tick: Tick::ZERO, bpm: None }), vec![400]);
    }

    #[test]
    fn a_chain_cooks_each_link_from_its_own_parameter() {
        let (addr, handle) = serve_reference(2);
        let mut e = effect_at(addr, 0, 0.0);
        e.params.get_mut("td.chain").unwrap().value = ParamValue::Text(r#"[{"id":1,"module":0},{"id":2,"module":0}]"#.into());
        e.params.insert(filmcraft_project::effect::link_key(1, "td.distort.shift"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        e.params.insert(filmcraft_project::effect::link_key(2, "td.distort.shift"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        let src = column();
        let once = expect(&src, 0, 1000);
        let twice = expect(&once, 0, 1000);
        let mut img = src.clone();
        apply(&mut img, &e, &cx());
        assert_eq!(img.px, twice.px);
        assert_ne!(twice.px, once.px, "the second link cooks the first link's picture");
        handle.join().unwrap();
    }

    #[test]
    fn a_cable_cooks_the_upstream_module_first() {
        use filmcraft_project::effect::{CLIP_PORT, OUT_PORT, TdCable, cables_json};
        let (addr, handle) = serve_reference(2);
        let mut e = effect_at(addr, 0, 0.0);
        e.params.get_mut("td.chain").unwrap().value = ParamValue::Text(r#"[{"id":1,"module":8},{"id":2,"module":1}]"#.into());
        let cables = [TdCable::wire(CLIP_PORT, 2), TdCable::wire(2, 1), TdCable::wire(1, OUT_PORT)];
        e.params.get_mut("td.cables").unwrap().value = ParamValue::Text(cables_json(&cables));
        e.params.insert(filmcraft_project::effect::link_key(1, "td.mono.amount"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        e.params.insert(filmcraft_project::effect::link_key(2, "td.rgb.offset"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        let src = red_column();
        let split_then_mono = expect(&expect(&src, 1, 1000), 8, 1000);
        let mono_then_split = expect(&expect(&src, 8, 1000), 1, 1000);
        let mut img = src;
        apply(&mut img, &e, &cx());
        assert_eq!(img.px, split_then_mono.px, "the cable runs RGB Split into Monochrome");
        assert_ne!(split_then_mono.px, mono_then_split.px, "the two orders are different pictures");
        handle.join().unwrap();
    }

    #[test]
    fn cook_local_follows_the_cables_without_a_socket() {
        use filmcraft_project::effect::{CLIP_PORT, OUT_PORT, TdCable, cables_json};
        let mut e = find_effect("touchdesigner").unwrap().instance();
        e.params.get_mut("td.chain").unwrap().value = ParamValue::Text(r#"[{"id":1,"module":8},{"id":2,"module":1}]"#.into());
        let cables = [TdCable::wire(CLIP_PORT, 2), TdCable::wire(2, 1), TdCable::wire(1, OUT_PORT)];
        e.params.get_mut("td.cables").unwrap().value = ParamValue::Text(cables_json(&cables));
        e.params.insert(filmcraft_project::effect::link_key(1, "td.mono.amount"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        e.params.insert(filmcraft_project::effect::link_key(2, "td.rgb.offset"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        let src = red_column().to_rgba8();
        let split = reference_with(1, 1000, &[1000], 8, 8, &src).unwrap();
        let both = reference_with(8, 1000, &[1000], 8, 8, &split).unwrap();
        assert_eq!(cook_local(&src, 8, 8, &e).unwrap(), both);
        let reversed = reference_with(1, 1000, &[1000], 8, 8, &reference_with(8, 1000, &[1000], 8, 8, &src).unwrap()).unwrap();
        assert_ne!(both, reversed);
        e.params.get_mut("td.cables").unwrap().value = ParamValue::Text(cables_json(&[TdCable::wire(CLIP_PORT, OUT_PORT)]));
        assert_eq!(cook_local(&src, 8, 8, &e).unwrap(), src);
    }

    #[test]
    fn an_envelope_follows_tempo_into_the_cook() {
        use filmcraft_project::effect::{ENVELOPE_NOTE, TdMod, mods_json};
        let mut e = find_effect("touchdesigner").unwrap().instance();
        e.params.get_mut("td.chain").unwrap().value = ParamValue::Text(r#"[{"id":1,"module":8}]"#.into());
        e.params.insert(filmcraft_project::effect::link_key(1, "td.mono.amount"), filmcraft_project::Param::new(ParamValue::Float(100.0)));
        let env = TdMod { attack_ms: 2_000.0, decay_ms: 0.0, sustain: 100.0, release_ms: 0.0, note: ENVELOPE_NOTE, ..TdMod::envelope(1, 1, "td.mono.amount") };
        e.params.get_mut("td.mods").unwrap().value = ParamValue::Text(mods_json(&[env]));
        let src = red_column().to_rgba8();
        let start = cook_local_timed(&src, 8, 8, &e, &[], Tick::ZERO, Some(120.0)).unwrap();
        let peak = cook_local_timed(&src, 8, 8, &e, &[], Tick::from_seconds_f64(1.9), Some(120.0)).unwrap();
        assert_ne!(start, peak, "the envelope opens across the bar");
        let held = cook_local_timed(&src, 8, 8, &e, &[], Tick::from_seconds_f64(1.9), None).unwrap();
        assert_eq!(held, cook_local(&src, 8, 8, &e).unwrap(), "without a tempo the slider is left alone");
    }

    fn red_column() -> Image {
        let mut img = Image::filled(8, 8, [0.0, 0.0, 0.0, 1.0]);
        for y in 0..8 {
            let i = (y * 8) * 4;
            img.px[i..i + 4].copy_from_slice(&[1.0, 0.0, 0.0, 1.0]);
        }
        img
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

    fn script_process_names(text: &str) -> Vec<&str> {
        let start = text.find("PROCESSES = (").expect("process list");
        let body = &text[start + "PROCESSES = (".len()..];
        let end = body.find(')').expect("process list end");
        body[..end].split('"').enumerate().filter(|(i, _)| i % 2 == 1).map(|(_, name)| name).collect()
    }

    #[test]
    fn the_touchdesigner_script_uses_this_wire_contract() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/touchdesigner/filmcraft_bridge.py");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("bridge script {}: {e}", path.display()));
        assert!(text.contains("FCTD"), "magic");
        assert!(text.contains(&format!("DEFAULT_PORT = {}", filmcraft_project::effect::DEFAULT_PORT)));
        assert!(text.contains("HEADER = 20"));
        assert!(text.contains("_div(amount * w, 8000)"), "shift shared with reference_rgba");
        assert!(text.contains("h // 8"), "distortion band shared with reference_rgba");
        let names = script_process_names(&text);
        assert_eq!(names, filmcraft_project::effect::PROCESSES);
        assert!(text.contains("MAX_PIXELS = 1920 * 1080"));
    }
}
