//! Integer cooks for the TouchDesigner process menu.
//!
//! Index order is [`filmcraft_project::effect::PROCESSES`]. The same formulas are in
//! `docs/touchdesigner/filmcraft_bridge.py`. Division truncates toward zero, matching that
//! script's `_div`. `amount` is `0..=1000`.

type Kernel = fn(&[u8], usize, usize, &[i32]) -> Vec<u8>;

const KERNELS: &[Kernel] = &[
    distort,
    rgb_split,
    blur,
    luma_blur,
    bloom,
    level,
    luma_level,
    hsv_adjust,
    monochrome,
    threshold,
    limit,
    edge,
    emboss,
    slope,
    convolve,
    displace,
    lens_distort,
    transform,
    flip,
    mirror,
    tile,
    crop,
    channel_mix,
    reorder,
    chroma_key,
    rgb_key,
    hsv_to_rgb,
    rgb_to_hsv,
    normal_map,
    tone_map,
    noise,
    math,
    matte,
    lookup,
    anti_alias,
    remap,
    fit,
    resolution,
    composite,
];

pub(crate) fn cook(process: u8, amount: u16, w: usize, h: usize, src: &[u8]) -> Option<Vec<u8>> {
    cook_params(process, w, h, src, &[i32::from(amount)])
}

pub(crate) fn cook_params(process: u8, w: usize, h: usize, src: &[u8], params: &[i32]) -> Option<Vec<u8>> {
    cook_inputs(process, w, h, src, params, None)
}

/// Cook one module. `extra` is the second image connector (Luma Blur's luma, Displace's map,
/// Lookup's table, Remap's UV). Without it, the cook is the single-image kernel.
pub(crate) fn cook_inputs(process: u8, w: usize, h: usize, src: &[u8], params: &[i32], extra: Option<&[u8]>) -> Option<Vec<u8>> {
    let n = w.checked_mul(h)?.checked_mul(4)?;
    if w == 0 || h == 0 || src.len() != n || params.len() > 8 {
        return None;
    }
    if extra.is_some_and(|map| map.len() != n) {
        return None;
    }
    match (process, extra) {
        (3, Some(map)) => Some(luma_blur_with(src, map, w, h, params)),
        (15, Some(map)) => Some(displace_with(src, map, w, h, params)),
        (33, Some(map)) => Some(lookup_with(src, map, w, h)),
        (35, Some(map)) => Some(remap_with(src, map, w, h)),
        (38, Some(map)) => Some(composite_with(src, map, w, h, params)),
        _ => {
            let kernel = KERNELS.get(usize::from(process))?;
            Some(kernel(src, w, h, params))
        }
    }
}

fn strength(params: &[i32]) -> i32 {
    params.first().copied().unwrap_or(0).clamp(0, 10_000)
}

fn arg(params: &[i32], index: usize, default: i32) -> i32 {
    params.get(index).copied().unwrap_or(default)
}

fn distort(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let amp = i64::from(amount) * w as i64 / 8000;
    let half = (h / 8).max(1);
    map_px(src, w, h, |x, y, px| {
        let sign = if (y / half).is_multiple_of(2) { 1 } else { -1 };
        let _ = px;
        at(src, w, h, x as i64 + sign * amp, y as i64)
    })
}

fn rgb_split(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let shift = i64::from(amount) * w as i64 / 8000;
    map_px(src, w, h, |x, y, px| {
        let left = at(src, w, h, x as i64 - shift, y as i64);
        let right = at(src, w, h, x as i64 + shift, y as i64);
        [left[0], px[1], right[2], px[3]]
    })
}

fn blur(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let radius = (i64::from(amount) * w.min(h) as i64 / 4000).max(0) as usize;
    box_blur(src, w, h, radius, 4, arg(params, 1, 0))
}

fn luma_blur(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let radius = (i64::from(amount) * w.min(h) as i64 / 4000).max(0) as usize;
    if radius == 0 {
        return src.to_vec();
    }
    let plane = luma_plane(src, w, h);
    let blurred = box_blur(&plane, w, h, radius, 1, 0);
    map_px(src, w, h, |x, y, px| {
        let i = y * w + x;
        let l0 = i64::from(plane.get(i).copied().unwrap_or(0));
        let lb = i64::from(blurred.get(i).copied().unwrap_or(0));
        [u8_from(i64::from(px[0]) + lb - l0), u8_from(i64::from(px[1]) + lb - l0), u8_from(i64::from(px[2]) + lb - l0), px[3]]
    })
}

fn bloom(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let thresh = if params.len() < 2 { 255 - i64::from(amount) * 220 / 1000 } else { i64::from(arg(params, 1, 0) / 10).clamp(0, 255) };
    let gain = if params.len() < 3 { 1000 } else { i64::from(arg(params, 2, 1000).clamp(0, 1000)) };
    if amount == 0 && gain == 1000 && params.len() < 2 {
        return src.to_vec();
    }
    let mut hi = vec![0u8; src.len()];
    for y in 0..h {
        for x in 0..w {
            let px = at(src, w, h, x as i64, y as i64);
            let l = luma_px(px);
            if l <= thresh {
                continue;
            }
            let span = (255 - thresh).max(1);
            let k = (l - thresh) * 255 / span;
            let i = (y * w + x) * 4;
            if let Some(slot) = hi.get_mut(i..i + 4) {
                slot[0] = u8_from(i64::from(px[0]) * k / 255);
                slot[1] = u8_from(i64::from(px[1]) * k / 255);
                slot[2] = u8_from(i64::from(px[2]) * k / 255);
                slot[3] = px[3];
            }
        }
    }
    let radius = (1 + i64::from(amount) * w.min(h) as i64 / 8000).max(1) as usize;
    let blurred = box_blur(&hi, w, h, radius, 4, 0);
    map_px(src, w, h, |x, y, px| {
        let add = at(&blurred, w, h, x as i64, y as i64);
        [
            u8_from(i64::from(px[0]) + i64::from(add[0]) * gain / 1000),
            u8_from(i64::from(px[1]) + i64::from(add[1]) * gain / 1000),
            u8_from(i64::from(px[2]) + i64::from(add[2]) * gain / 1000),
            px[3],
        ]
    })
}

fn level(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let scale = 256 + i64::from(amount);
    let bright = i64::from(arg(params, 1, 0));
    map_px(src, w, h, |_, _, px| {
        [
            contrast(u8_from(i64::from(px[0]) + bright * 255 / 1000), scale),
            contrast(u8_from(i64::from(px[1]) + bright * 255 / 1000), scale),
            contrast(u8_from(i64::from(px[2]) + bright * 255 / 1000), scale),
            px[3],
        ]
    })
}

fn luma_level(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let scale = 256 + i64::from(amount);
    let bright = i64::from(arg(params, 1, 0));
    map_px(src, w, h, |_, _, px| {
        let l = luma_px(px);
        let lifted = u8_from(l + bright * 255 / 1000);
        let nl = i64::from(contrast(lifted, scale));
        [u8_from(i64::from(px[0]) + nl - l), u8_from(i64::from(px[1]) + nl - l), u8_from(i64::from(px[2]) + nl - l), px[3]]
    })
}

fn hsv_adjust(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let sat = i64::from(arg(params, 1, 0));
    let val = i64::from(arg(params, 2, 0));
    if amount == 0 && sat == 0 && val == 0 {
        return src.to_vec();
    }
    map_px(src, w, h, |_, _, px| {
        let (h, s, v) = channels_to_hsv(i64::from(px[0]), i64::from(px[1]), i64::from(px[2]));
        let h = (h + i64::from(amount) * 1530 / 1000).rem_euclid(1530);
        let s = (s + sat * 255 / 1000).clamp(0, 255);
        let v = (v + val * 255 / 1000).clamp(0, 255);
        let [r, g, b] = hsv_channels_to_rgb(h, s, v);
        [r, g, b, px[3]]
    })
}

fn monochrome(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| {
        let l = luma_px(px);
        [mix(i64::from(px[0]), l, amount), mix(i64::from(px[1]), l, amount), mix(i64::from(px[2]), l, amount), px[3]]
    })
}

fn threshold(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    if amount == 0 {
        return src.to_vec();
    }
    let thresh = i64::from(amount) * 255 / 1000;
    map_px(src, w, h, |_, _, px| {
        let on = if luma_px(px) >= thresh { 255 } else { 0 };
        [on, on, on, px[3]]
    })
}

fn limit(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let lo = i64::from(amount) * 128 / 1000;
    let hi = 255 - lo;
    map_px(src, w, h, |_, _, px| [clamp_range(i64::from(px[0]), lo, hi), clamp_range(i64::from(px[1]), lo, hi), clamp_range(i64::from(px[2]), lo, hi), px[3]])
}

fn edge(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let step = i64::from(arg(params, 1, 10) / 10).clamp(1, 8);
    map_px(src, w, h, |x, y, px| {
        let xi = x as i64;
        let yi = y as i64;
        let gx = -luma_at(src, w, h, xi - step, yi - step) - 2 * luma_at(src, w, h, xi - step, yi) - luma_at(src, w, h, xi - step, yi + step)
            + luma_at(src, w, h, xi + step, yi - step)
            + 2 * luma_at(src, w, h, xi + step, yi)
            + luma_at(src, w, h, xi + step, yi + step);
        let gy = -luma_at(src, w, h, xi - step, yi - step) - 2 * luma_at(src, w, h, xi, yi - step) - luma_at(src, w, h, xi + step, yi - step)
            + luma_at(src, w, h, xi - step, yi + step)
            + 2 * luma_at(src, w, h, xi, yi + step)
            + luma_at(src, w, h, xi + step, yi + step);
        let mag = u8_from((gx.abs() + gy.abs()) * i64::from(amount) / 4000);
        [mag, mag, mag, px[3]]
    })
}

fn emboss(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let n = luma_at(src, w, h, x as i64 - 1, y as i64 - 1) - luma_at(src, w, h, x as i64 + 1, y as i64 + 1);
        let mid = i64::from(arg(params, 1, 1280) / 10).clamp(0, 255);
        let v = u8_from(mid + n * i64::from(amount) / 400);
        [v, v, v, px[3]]
    })
}

fn slope(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let d = luma_at(src, w, h, x as i64, y as i64) - luma_at(src, w, h, x as i64 - 1, y as i64);
        let v = u8_from(128 + d * i64::from(amount) / 200);
        [v, v, v, px[3]]
    })
}

fn convolve(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let mut out = px;
        for c in 0..3 {
            let v = i64::from(px[c]);
            let blurred = avg3(src, w, h, x, y, c);
            out[c] = u8_from(v + (v - blurred) * i64::from(amount) / 500);
        }
        out
    })
}

fn luma_blur_with(src: &[u8], map: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let blurred = luma_blur(src, w, h, params);
    map_px(src, w, h, |x, y, px| {
        let l = luma_px(at(map, w, h, x as i64, y as i64));
        let b = at(&blurred, w, h, x as i64, y as i64);
        [mix_byte(px[0], b[0], l), mix_byte(px[1], b[1], l), mix_byte(px[2], b[2], l), px[3]]
    })
}

fn mix_byte(sharp: u8, blurred: u8, luma: i64) -> u8 {
    let sharp = i64::from(sharp);
    let blurred = i64::from(blurred);
    u8_from(sharp + (blurred - sharp) * luma / 255)
}

fn displace(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let y_scale = if params.len() < 2 { amount } else { arg(params, 1, amount).clamp(0, 10_000) };
    map_px(src, w, h, |x, y, px| {
        let dx = (i64::from(px[0]) - 128) * i64::from(amount) * w as i64 / 256_000;
        let dy = (i64::from(px[2]) - 128) * i64::from(y_scale) * h as i64 / 256_000;
        at(src, w, h, x as i64 + dx, y as i64 + dy)
    })
}

fn displace_with(src: &[u8], map: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let y_scale = if params.len() < 2 { amount } else { arg(params, 1, amount).clamp(0, 10_000) };
    map_px(src, w, h, |x, y, _| {
        let m = at(map, w, h, x as i64, y as i64);
        let dx = (i64::from(m[0]) - 128) * i64::from(amount) * w as i64 / 256_000;
        let dy = (i64::from(m[1]) - 128) * i64::from(y_scale) * h as i64 / 256_000;
        at(src, w, h, x as i64 + dx, y as i64 + dy)
    })
}

fn lens_distort(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let max_r = (w as i64 / 2) * (w as i64 / 2) + (h as i64 / 2) * (h as i64 / 2);
    let max_r = max_r.max(1);
    map_px(src, w, h, |x, y, _| {
        let ox = x as i64 - w as i64 / 2;
        let oy = y as i64 - h as i64 / 2;
        let r2 = ox * ox + oy * oy;
        let scale = 65536 + i64::from(amount) * 20 * r2 / max_r;
        at(src, w, h, w as i64 / 2 + ox * scale / 65536, h as i64 / 2 + oy * scale / 65536)
    })
}

fn transform(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let (s, c) = sin_cos(i64::from(amount) * 360 / 1000);
    let scale = i64::from(arg(params, 1, 1000).clamp(1, 4000));
    let tx = i64::from(arg(params, 2, 0)) * w as i64 / 1000;
    let ty = i64::from(arg(params, 3, 0)) * h as i64 / 1000;
    let cx = w as i64 / 2;
    let cy = h as i64 / 2;
    map_px(src, w, h, |x, y, _| {
        let ox = x as i64 - cx - tx;
        let oy = y as i64 - cy - ty;
        let sx = cx + (ox * c + oy * s) / 65536 * 1000 / scale;
        let sy = cy + (oy * c - ox * s) / 65536 * 1000 / scale;
        at(src, w, h, sx, sy)
    })
}

fn flip(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let vertical = arg(params, 1, 0) != 0;
    map_px(src, w, h, |x, y, px| {
        let mut flipped = at(src, w, h, w as i64 - 1 - x as i64, y as i64);
        if vertical {
            flipped = at(src, w, h, w as i64 - 1 - x as i64, h as i64 - 1 - y as i64);
        }
        mix_px(px, flipped, amount)
    })
}

fn mirror(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let mx = if x >= w / 2 { w - 1 - x } else { x };
        mix_px(px, at(src, w, h, mx as i64, y as i64), amount)
    })
}

fn tile(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let tiles = 1 + i64::from(amount) * 7 / 1000;
    map_px(src, w, h, |x, y, _| at(src, w, h, (x as i64 * tiles) % w as i64, (y as i64 * tiles) % h as i64))
}

fn crop(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let keep = (1000 - i64::from(amount) * 800 / 1000).max(1);
    let inner_w = (w as i64 * keep / 1000).max(1);
    let inner_h = (h as i64 * keep / 1000).max(1);
    let x0 = (w as i64 - inner_w) / 2;
    let y0 = (h as i64 - inner_h) / 2;
    map_px(src, w, h, |x, y, _| at(src, w, h, x0 + x as i64 * inner_w / w as i64, y0 + y as i64 * inner_h / h as i64))
}

fn channel_mix(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| [mix(i64::from(px[0]), i64::from(px[2]), amount), px[1], mix(i64::from(px[2]), i64::from(px[0]), amount), px[3]])
}

fn reorder(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let explicit = params.len() >= 4 && (arg(params, 1, 0) != 0 || arg(params, 2, 1) != 1 || arg(params, 3, 2) != 2);
    let phase = (i64::from(amount) * 3 / 1000).min(2);
    map_px(src, w, h, |_, _, px| {
        if explicit {
            let ch = |i: i32| px[usize::from(i.clamp(0, 3) as u8)];
            [ch(arg(params, 1, 0)), ch(arg(params, 2, 1)), ch(arg(params, 3, 2)), px[3]]
        } else {
            match phase {
                1 => [px[1], px[2], px[0], px[3]],
                2 => [px[2], px[0], px[1], px[3]],
                _ => px,
            }
        }
    })
}

fn chroma_key(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    if params.len() < 2 {
        if amount == 0 {
            return src.to_vec();
        }
        let cut = (1000 - i64::from(amount)) * 96 / 1000;
        return map_px(src, w, h, |_, _, px| {
            let dom = i64::from(px[1]) - i64::from(px[0]).max(i64::from(px[2]));
            if px[1] > px[0] && px[1] > px[2] && dom > cut { [0, 0, 0, 0] } else { px }
        });
    }
    let key = arg(params, 1, 0x00ff00);
    map_px(src, w, h, |_, _, px| if near_key(px, key, amount) { [0, 0, 0, 0] } else { px })
}

fn rgb_key(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    if params.len() < 2 {
        let key = at(src, w, h, 0, 0);
        return map_px(src, w, h, |_, _, px| {
            let dist =
                (i64::from(px[0]) - i64::from(key[0])).abs() + (i64::from(px[1]) - i64::from(key[1])).abs() + (i64::from(px[2]) - i64::from(key[2])).abs();
            if dist * 1000 < i64::from(amount) * 765 { [0, 0, 0, 0] } else { px }
        });
    }
    let key = arg(params, 1, 0);
    map_px(src, w, h, |_, _, px| if near_key(px, key, amount) { [0, 0, 0, 0] } else { px })
}

fn hsv_to_rgb(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| {
        let h = i64::from(px[0]) * 1530 / 255;
        let [r, g, b] = hsv_channels_to_rgb(h, i64::from(px[1]), i64::from(px[2]));
        mix_px(px, [r, g, b, px[3]], amount)
    })
}

fn rgb_to_hsv(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| {
        let (h, s, v) = channels_to_hsv(i64::from(px[0]), i64::from(px[1]), i64::from(px[2]));
        mix_px(px, [u8_from(h * 255 / 1530), u8_from(s), u8_from(v), px[3]], amount)
    })
}

fn normal_map(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let dx = luma_at(src, w, h, x as i64 + 1, y as i64) - luma_at(src, w, h, x as i64 - 1, y as i64);
        let dy = luma_at(src, w, h, x as i64, y as i64 + 1) - luma_at(src, w, h, x as i64, y as i64 - 1);
        [u8_from(128 + dx * i64::from(amount) / 2000), u8_from(128 + dy * i64::from(amount) / 2000), 255, px[3]]
    })
}

fn tone_map(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| {
        [
            mix(i64::from(px[0]), reinhard(i64::from(px[0])), amount),
            mix(i64::from(px[1]), reinhard(i64::from(px[1])), amount),
            mix(i64::from(px[2]), reinhard(i64::from(px[2])), amount),
            px[3],
        ]
    })
}

fn noise(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        let n = i64::from(hash_u8(x, y, arg(params, 1, 0) / 10)) - 128;
        [
            u8_from(i64::from(px[0]) + n * i64::from(amount) / 1000),
            u8_from(i64::from(px[1]) + n * i64::from(amount) / 1000),
            u8_from(i64::from(px[2]) + n * i64::from(amount) / 1000),
            px[3],
        ]
    })
}

fn math(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let gain = 1000 + i64::from(amount);
    let add = i64::from(arg(params, 1, 0)) * 255 / 1000;
    map_px(src, w, h, |_, _, px| {
        [u8_from(i64::from(px[0]) * gain / 1000 + add), u8_from(i64::from(px[1]) * gain / 1000 + add), u8_from(i64::from(px[2]) * gain / 1000 + add), px[3]]
    })
}

fn matte(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |_, _, px| {
        let a = mix(i64::from(px[3]), luma_px(px), amount);
        [px[0], px[1], px[2], a]
    })
}

fn lookup(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    if amount == 0 {
        return src.to_vec();
    }
    let steps = (2 + (i64::from(amount) - 1) * 14 / 999).clamp(2, 16);
    map_px(src, w, h, |_, _, px| [poster(px[0], steps), poster(px[1], steps), poster(px[2], steps), px[3]])
}

fn lookup_with(src: &[u8], map: &[u8], w: usize, h: usize) -> Vec<u8> {
    let span = (w as i64 - 1).max(0);
    map_px(src, w, h, |_, y, px| {
        let x = luma_px(px) * span / 255;
        let sample = at(map, w, h, x, y as i64);
        [sample[0], sample[1], sample[2], px[3]]
    })
}

fn anti_alias(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, px| {
        [
            mix(i64::from(px[0]), avg3(src, w, h, x, y, 0), amount),
            mix(i64::from(px[1]), avg3(src, w, h, x, y, 1), amount),
            mix(i64::from(px[2]), avg3(src, w, h, x, y, 2), amount),
            px[3],
        ]
    })
}

fn remap(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    map_px(src, w, h, |x, y, _| {
        let (s, _) = sin_cos(y as i64 * 360 / h.max(1) as i64);
        let dx = s * i64::from(amount) * w as i64 / (65536 * 2000);
        at(src, w, h, x as i64 + dx, y as i64)
    })
}

fn remap_with(src: &[u8], map: &[u8], w: usize, h: usize) -> Vec<u8> {
    let span_x = (w as i64 - 1).max(0);
    let span_y = (h as i64 - 1).max(0);
    map_px(src, w, h, |x, y, _| {
        let m = at(map, w, h, x as i64, y as i64);
        let sx = i64::from(m[0]) * span_x / 255;
        let sy = (255 - i64::from(m[1])) * span_y / 255;
        at(src, w, h, sx, sy)
    })
}

fn fit(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let keep = (1000 - i64::from(amount) * 800 / 1000).max(1);
    let inner_w = (w as i64 * keep / 1000).max(1);
    let inner_h = (h as i64 * keep / 1000).max(1);
    let x0 = (w as i64 - inner_w) / 2;
    let y0 = (h as i64 - inner_h) / 2;
    map_px(src, w, h, |x, y, _| {
        let xi = x as i64;
        let yi = y as i64;
        if xi < x0 || yi < y0 || xi >= x0 + inner_w || yi >= y0 + inner_h {
            return [0, 0, 0, 0];
        }
        at(src, w, h, (xi - x0) * w as i64 / inner_w, (yi - y0) * h as i64 / inner_h)
    })
}

fn resolution(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let block = 1 + i64::from(amount) * (w.min(h) as i64 / 2).max(1) / 1000;
    let block = block.max(1);
    map_px(src, w, h, |x, y, _| at(src, w, h, x as i64 / block * block, y as i64 / block * block))
}

fn composite(src: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    composite_with(src, src, w, h, params)
}

/// Composite TOP. Input 1 is the picture. Input 2 is `layer`, or the same picture when that
/// connector is empty. The formulas are the ones written on the public operator page, in 0..=255.
fn composite_with(src: &[u8], layer: &[u8], w: usize, h: usize, params: &[i32]) -> Vec<u8> {
    let amount = strength(params);
    let op = arg(params, 1, 0);
    let swap = arg(params, 2, 0) != 0;
    map_px(src, w, h, |x, y, px| {
        let other = at(layer, w, h, x as i64, y as i64);
        let (first, second) = if swap { (other, px) } else { (px, other) };
        mix_px(px, composite_px(first, second, op), amount)
    })
}

fn composite_px(a: [u8; 4], b: [u8; 4], op: i32) -> [u8; 4] {
    let (a0, a1, a2, aa) = (i64::from(a[0]), i64::from(a[1]), i64::from(a[2]), i64::from(a[3]));
    let (b0, b1, b2, ba) = (i64::from(b[0]), i64::from(b[1]), i64::from(b[2]), i64::from(b[3]));
    let ch = |v: i64| u8_from(v / 255);
    match op {
        1 => [u8_from(a0 + b0), u8_from(a1 + b1), u8_from(a2 + b2), u8_from(aa + ba)],
        2 => [u8_from((a0 + b0) / 2), u8_from((a1 + b1) / 2), u8_from((a2 + b2) / 2), u8_from((aa + ba) / 2)],
        3 => [u8_from((a0 - b0).abs()), u8_from((a1 - b1).abs()), u8_from((a2 - b2).abs()), 255],
        4 => [ch(a0 * ba), ch(a1 * ba), ch(a2 * ba), ch(aa * ba)],
        5 => [a[0].max(b[0]), a[1].max(b[1]), a[2].max(b[2]), a[3].max(b[3])],
        6 => [a[0].min(b[0]), a[1].min(b[1]), a[2].min(b[2]), a[3].min(b[3])],
        7 => [ch(a0 * (255 - ba)), ch(a1 * (255 - ba)), ch(a2 * (255 - ba)), ch(aa * (255 - ba))],
        8 => [
            u8_from(255 - (255 - a0) * (255 - b0) / 255),
            u8_from(255 - (255 - a1) * (255 - b1) / 255),
            u8_from(255 - (255 - a2) * (255 - b2) / 255),
            u8_from(255 - (255 - aa) * (255 - ba) / 255),
        ],
        9 => [u8_from(a0 - b0), u8_from(a1 - b1), u8_from(a2 - b2), u8_from(aa - ba)],
        10 => [ch(a0 * (255 - ba) + b0 * 255), ch(a1 * (255 - ba) + b1 * 255), ch(a2 * (255 - ba) + b2 * 255), ch(aa * (255 - ba) + ba * 255)],
        11 => [ch(a0 * ba + b0 * (255 - aa)), ch(a1 * ba + b1 * (255 - aa)), ch(a2 * ba + b2 * (255 - aa)), ch(aa * ba + ba * (255 - aa))],
        12 => [
            ch(a0 * (255 - ba) + b0 * (255 - aa)),
            ch(a1 * (255 - ba) + b1 * (255 - aa)),
            ch(a2 * (255 - ba) + b2 * (255 - aa)),
            ch(aa * (255 - ba) + ba * (255 - aa)),
        ],
        _ => [ch(b0 * (255 - aa) + a0 * 255), ch(b1 * (255 - aa) + a1 * 255), ch(b2 * (255 - aa) + a2 * 255), ch(ba * (255 - aa) + aa * 255)],
    }
}

fn map_px(src: &[u8], w: usize, h: usize, mut f: impl FnMut(usize, usize, [u8; 4]) -> [u8; 4]) -> Vec<u8> {
    let mut dst = vec![0u8; src.len()];
    for y in 0..h {
        for x in 0..w {
            let px = at(src, w, h, x as i64, y as i64);
            let out = f(x, y, px);
            let i = (y * w + x) * 4;
            if let Some(slot) = dst.get_mut(i..i + 4) {
                slot.copy_from_slice(&out);
            }
        }
    }
    dst
}

fn at(src: &[u8], w: usize, h: usize, x: i64, y: i64) -> [u8; 4] {
    if w == 0 || h == 0 {
        return [0, 0, 0, 0];
    }
    let x = x.clamp(0, w as i64 - 1) as usize;
    let y = y.clamp(0, h as i64 - 1) as usize;
    let i = (y * w + x) * 4;
    src.get(i..i + 4).map(|px| [px[0], px[1], px[2], px[3]]).unwrap_or([0, 0, 0, 0])
}

fn luma_plane(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    let mut plane = vec![0u8; w.saturating_mul(h)];
    for y in 0..h {
        for x in 0..w {
            if let Some(slot) = plane.get_mut(y * w + x) {
                *slot = u8_from(luma_px(at(src, w, h, x as i64, y as i64)));
            }
        }
    }
    plane
}

fn luma_at(src: &[u8], w: usize, h: usize, x: i64, y: i64) -> i64 {
    luma_px(at(src, w, h, x, y))
}

fn luma_px(px: [u8; 4]) -> i64 {
    (77 * i64::from(px[0]) + 150 * i64::from(px[1]) + 29 * i64::from(px[2])) / 256
}

fn channels_to_hsv(r: i64, g: i64, b: i64) -> (i64, i64, i64) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    if max == 0 || d == 0 {
        return (0, 0, max);
    }
    let s = d * 255 / max;
    let h = if max == r {
        let h = (g - b) * 255 / d;
        if h < 0 { h + 1530 } else { h }
    } else if max == g {
        510 + (b - r) * 255 / d
    } else {
        1020 + (r - g) * 255 / d
    };
    (h.rem_euclid(1530), s, max)
}

fn hsv_channels_to_rgb(h: i64, s: i64, v: i64) -> [u8; 3] {
    let h = h.rem_euclid(1530);
    let region = h / 255;
    let f = h % 255;
    let p = v * (255 - s) / 255;
    let q = v * (255 - s * f / 255) / 255;
    let t = v * (255 - s * (255 - f) / 255) / 255;
    let (r, g, b) = match region {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    [u8_from(r), u8_from(g), u8_from(b)]
}

fn contrast(v: u8, scale: i64) -> u8 {
    u8_from((i64::from(v) - 128) * scale / 256 + 128)
}

fn poster(v: u8, steps: i64) -> u8 {
    let q = i64::from(v) * steps / 256;
    u8_from(q * 255 / (steps - 1).max(1))
}

fn reinhard(v: i64) -> i64 {
    let s = v * 2;
    if s < 0 || 255 + s == 0 { 0 } else { s * 255 / (255 + s) }
}

fn mix(a: i64, b: i64, amount: i32) -> u8 {
    let t = i64::from(amount.clamp(0, 1000));
    u8_from((a * (1000 - t) + b * t) / 1000)
}

fn mix_px(a: [u8; 4], b: [u8; 4], amount: i32) -> [u8; 4] {
    [
        mix(i64::from(a[0]), i64::from(b[0]), amount),
        mix(i64::from(a[1]), i64::from(b[1]), amount),
        mix(i64::from(a[2]), i64::from(b[2]), amount),
        mix(i64::from(a[3]), i64::from(b[3]), amount),
    ]
}

fn avg3(src: &[u8], w: usize, h: usize, x: usize, y: usize, c: usize) -> i64 {
    let mut sum = 0i64;
    let mut n = 0i64;
    for dy in -1..=1i64 {
        for dx in -1..=1i64 {
            let xx = x as i64 + dx;
            let yy = y as i64 + dy;
            if xx >= 0 && yy >= 0 && (xx as usize) < w && (yy as usize) < h {
                sum += i64::from(at(src, w, h, xx, yy)[c]);
                n += 1;
            }
        }
    }
    if n == 0 { 0 } else { sum / n }
}

fn u8_from(v: i64) -> u8 {
    v.clamp(0, 255) as u8
}

fn clamp_range(v: i64, lo: i64, hi: i64) -> u8 {
    if lo > hi { u8_from(v) } else { u8_from(v.clamp(lo, hi)) }
}

fn hash_u8(x: usize, y: usize, seed: i32) -> u8 {
    let mut n = (x as u32).wrapping_mul(374761393).wrapping_add((y as u32).wrapping_mul(668265263));
    if seed != 0 {
        n = n.wrapping_add(seed as u32);
    }
    n = (n ^ (n >> 13)).wrapping_mul(1274126177);
    (n >> 24) as u8
}

fn near_key(px: [u8; 4], key: i32, amount: i32) -> bool {
    let dist = (i64::from(px[0]) - i64::from((key >> 16) & 255)).abs()
        + (i64::from(px[1]) - i64::from((key >> 8) & 255)).abs()
        + (i64::from(px[2]) - i64::from(key & 255)).abs();
    dist * 1000 < i64::from(amount) * 765
}

fn sin_cos(deg: i64) -> (i64, i64) {
    (sin_signed(deg), sin_signed(deg + 90))
}

fn sin_signed(deg: i64) -> i64 {
    let d = deg.rem_euclid(360);
    if d <= 180 { sin_quarter(d) } else { -sin_quarter(d - 180) }
}

fn sin_quarter(deg: i64) -> i64 {
    let d = deg.clamp(0, 180);
    let num = 4 * d * (180 - d);
    let den = 40500 - d * (180 - d);
    if den == 0 { 0 } else { num * 65536 / den }
}

fn box_blur(src: &[u8], w: usize, h: usize, radius: usize, stride: usize, extend: i32) -> Vec<u8> {
    if radius == 0 || stride == 0 {
        return src.to_vec();
    }
    let horiz = blur_axis(src, w, h, radius, stride, true, extend);
    blur_axis(&horiz, w, h, radius, stride, false, extend)
}

fn blur_axis(src: &[u8], w: usize, h: usize, radius: usize, stride: usize, horizontal: bool, extend: i32) -> Vec<u8> {
    let mut dst = vec![0u8; src.len()];
    let r = radius as i64;
    let span = r * 2 + 1;
    if span <= 0 {
        return src.to_vec();
    }
    let axis = Axis { src, w, h, stride, horizontal, extend };
    let (outer, inner, channels) = if horizontal { (h, w, stride) } else { (w, h, stride) };
    for o in 0..outer {
        for c in 0..channels {
            let mut sum = 0i64;
            for k in -r..=r {
                sum += i64::from(axis.sample(o, k, c));
            }
            for i in 0..inner {
                let (x, y) = if horizontal { (i, o) } else { (o, i) };
                let di = (y * w + x) * stride + c;
                if let Some(slot) = dst.get_mut(di) {
                    *slot = u8_from(sum / span);
                }
                if i + 1 == inner {
                    break;
                }
                sum -= i64::from(axis.sample(o, i as i64 - r, c));
                sum += i64::from(axis.sample(o, i as i64 + 1 + r, c));
            }
        }
    }
    dst
}

struct Axis<'a> {
    src: &'a [u8],
    w: usize,
    h: usize,
    stride: usize,
    horizontal: bool,
    extend: i32,
}

impl Axis<'_> {
    fn sample(&self, outer: usize, along: i64, c: usize) -> u8 {
        let (x, y) = if self.horizontal {
            if self.w == 0 {
                return 0;
            }
            (wrap_index(along, self.w as i64, self.extend) as usize, outer)
        } else if self.h == 0 {
            return 0;
        } else {
            (outer, wrap_index(along, self.h as i64, self.extend) as usize)
        };
        self.src.get((y * self.w + x) * self.stride + c).copied().unwrap_or(0)
    }
}

fn wrap_index(v: i64, n: i64, extend: i32) -> i64 {
    if n <= 0 {
        return 0;
    }
    match extend {
        1 => v.rem_euclid(n),
        2 => {
            if n <= 1 {
                return 0;
            }
            let span = n * 2;
            let m = v.rem_euclid(span);
            if m < n { m } else { span - 1 - m }
        }
        _ => v.clamp(0, n - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_count_matches_the_process_menu() {
        assert_eq!(KERNELS.len(), filmcraft_project::effect::PROCESSES.len());
    }

    #[test]
    fn every_process_changes_a_picture_and_rejects_an_unknown_index() {
        let w = 32usize;
        let h = 16usize;
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                src[i] = (x * 36) as u8;
                src[i + 1] = if x == 3 && y == 3 { 255 } else { (y * 28) as u8 };
                src[i + 2] = (x * 18 + y * 12) as u8;
                src[i + 3] = if x % 2 == 0 { 255 } else { 180 };
                if x == 7 && y == 0 {
                    src[i] = 255;
                    src[i + 1] = 255;
                    src[i + 2] = 255;
                }
            }
        }
        for process in 0..KERNELS.len() {
            let cooked = cook(process as u8, 1000, w, h, &src).unwrap_or_else(|| panic!("process {process}"));
            let half = cook(process as u8, 500, w, h, &src).unwrap_or_else(|| panic!("process {process}"));
            assert!(cooked != src || half != src, "process {process} {} did not change the picture", filmcraft_project::effect::PROCESSES[process]);
        }
        assert!(cook(255, 1000, w, h, &src).is_none());
        assert!(cook(0, 0, 0, 1, &[]).is_none());
    }

    #[test]
    fn the_touchdesigner_script_matches_every_kernel() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/touchdesigner/filmcraft_bridge.py");
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("bridge script {}: {e}", path.display()));
        let source = text.trim_end().strip_suffix("main()").expect("script ends with main()");
        let probe = std::process::Command::new("python3").arg("-c").arg("import sys").output();
        if probe.is_err() {
            return;
        }
        let w = 8usize;
        let h = 8usize;
        let mut src = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                src[i] = (x * 36) as u8;
                src[i + 1] = if x == 3 && y == 3 { 255 } else { (y * 28) as u8 };
                src[i + 2] = (x * 18 + y * 12) as u8;
                src[i + 3] = if x % 2 == 0 { 255 } else { 180 };
            }
        }
        let mut cases = Vec::new();
        for process in 0..KERNELS.len() {
            for amount in [0u16, 400, 1000] {
                let want = cook(process as u8, amount, w, h, &src).expect("kernel");
                cases.push(serde_json::json!({"p": process, "a": amount, "w": w, "h": h, "src": src, "want": want}));
            }
        }
        for (process, params) in [(2u8, vec![400, 1]), (5, vec![200, -250]), (17, vec![500, 2000, 100, -100]), (31, vec![0, 400])] {
            let want = cook_params(process, w, h, &src, &params).expect("kernel");
            cases.push(serde_json::json!({"p": process, "a": params[0], "params": params, "w": w, "h": h, "src": src, "want": want}));
        }
        let marker = "\n# ===FILMCRAFT-CASES===\n";
        let driver = r#"
import json, sys
source, payload = sys.stdin.read().split("\n# ===FILMCRAFT-CASES===\n", 1)
ns = {}
exec(source, ns)
for case in json.loads(payload):
    got = ns["_process"](case["p"], case["a"], case["w"], case["h"], bytes(case["src"]), case.get("params"))
    want = bytes(case["want"])
    if got != want:
        raise SystemExit(f"process {case['p']} amount {case['a']}")
print("ok")
"#;
        let mut child = std::process::Command::new("python3")
            .arg("-c")
            .arg(driver)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("python3");
        {
            let stdin = child.stdin.as_mut().expect("stdin");
            use std::io::Write;
            stdin.write_all(source.as_bytes()).expect("write source");
            stdin.write_all(marker.as_bytes()).expect("write marker");
            stdin.write_all(serde_json::to_vec(&cases).expect("cases").as_slice()).expect("write cases");
        }
        let output = child.wait_with_output().expect("python");
        assert!(output.status.success(), "stdout {}\nstderr {}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn a_second_input_displaces_from_the_map() {
        let mut src = Vec::new();
        for x in 0..32u8 {
            src.extend_from_slice(&[x.saturating_mul(8), 0, 0, 255]);
        }
        let neutral = [128u8, 128, 0, 255].repeat(32);
        let hot = [255u8, 128, 0, 255].repeat(32);
        let still = cook_inputs(15, 32, 1, &src, &[10_000, 10_000], Some(&neutral)).unwrap();
        let moved = cook_inputs(15, 32, 1, &src, &[10_000, 10_000], Some(&hot)).unwrap();
        assert_eq!(still, src);
        assert_ne!(moved, src);
        assert_eq!(cook_inputs(15, 32, 1, &src, &[10_000], None).unwrap(), cook_params(15, 32, 1, &src, &[10_000]).unwrap());
    }

    #[test]
    fn a_second_input_adds_the_layer() {
        let src = [10u8, 20, 30, 255];
        let layer = [40u8, 0, 5, 255];
        let alone = cook_inputs(38, 1, 1, &src, &[1000, 1], None).unwrap();
        let added = cook_inputs(38, 1, 1, &src, &[1000, 1], Some(&layer)).unwrap();
        assert_eq!(alone, vec![20, 40, 60, 255]);
        assert_eq!(added, vec![50, 20, 35, 255]);
    }
}
