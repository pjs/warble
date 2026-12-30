// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

struct Screen { size: vec2f, pad: vec2f }

@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var smooth_sampler: sampler;
@group(0) @binding(2) var masks: texture_2d<f32>;
@group(0) @binding(3) var colors: texture_2d<f32>;
@group(1) @binding(0) var plane_a: texture_2d<f32>;
@group(1) @binding(1) var plane_b: texture_2d<f32>;
@group(1) @binding(2) var plane_c: texture_2d<f32>;

struct Shape {
    @location(0) rect: vec4f,
    @location(1) radii: vec4f,
    @location(2) color: vec4f,
    @location(3) color2: vec4f,
    @location(4) extra: vec4f,
    @location(5) uv: vec4f,
    @location(6) clip: vec4f,
    @location(7) clip_radii: vec4f,
    @location(8) fade: vec4f,
    @location(9) turn: vec4f,
    @location(10) around: vec2f,
    @location(11) kind: u32,
    @location(12) opacity: f32,
}

struct Out {
    @builtin(position) position: vec4f,
    @location(0) at: vec2f,
    @location(1) seen: vec2f,
    @location(2) @interpolate(flat) rect: vec4f,
    @location(3) @interpolate(flat) radii: vec4f,
    @location(4) @interpolate(flat) color: vec4f,
    @location(5) @interpolate(flat) color2: vec4f,
    @location(6) @interpolate(flat) extra: vec4f,
    @location(7) @interpolate(flat) uv: vec4f,
    @location(8) @interpolate(flat) clip: vec4f,
    @location(9) @interpolate(flat) clip_radii: vec4f,
    @location(10) @interpolate(flat) fade: vec4f,
    @location(11) @interpolate(flat) kind: u32,
    @location(12) @interpolate(flat) opacity: f32,
}

const FILL = 0u;
const SHADOW = 1u;
const INNER_SHADOW = 2u;
const MASK = 3u;
const COLOR = 4u;
const PICTURE = 5u;
const VIDEO = 6u;
const RING = 7u;

@vertex
fn place(@builtin(vertex_index) i: u32, s: Shape) -> Out {
    let corner = vec2f(f32(i & 1u), f32(i >> 1u));
    var spill = 1.0;
    if s.kind == SHADOW {
        spill = s.extra.z * 1.5 + max(s.extra.w, 0.0) + max(abs(s.extra.x), abs(s.extra.y)) + 2.0;
    } else if s.kind == MASK || s.kind == COLOR {
        spill = 0.0;
    }
    let at = s.rect.xy - spill + corner * (s.rect.zw + spill * 2.0);
    let d = (at - s.around) * s.turn.zw;
    let seen = select(s.around + vec2f(d.x * s.turn.x - d.y * s.turn.y, d.x * s.turn.y + d.y * s.turn.x), at, s.turn.x == 1.0 && s.turn.z == 1.0 && s.turn.w == 1.0);
    var o: Out;
    o.position = vec4f(seen.x / screen.size.x * 2.0 - 1.0, 1.0 - seen.y / screen.size.y * 2.0, 0.0, 1.0);
    o.at = at;
    o.seen = seen;
    o.rect = s.rect;
    o.radii = s.radii;
    o.color = s.color;
    o.color2 = s.color2;
    o.extra = s.extra;
    o.uv = s.uv;
    o.clip = s.clip;
    o.clip_radii = s.clip_radii;
    o.fade = s.fade;
    o.kind = s.kind;
    o.opacity = s.opacity;
    return o;
}

// How far a point is from the edge of a rounded box. Inside is negative.
fn edge(p: vec2f, rect: vec4f, radii: vec4f) -> f32 {
    let half = rect.zw * 0.5;
    let q = p - (rect.xy + half);
    let side = select(radii.wz, radii.xy, q.y < 0.0);
    let r = select(side.x, side.y, q.x > 0.0);
    let d = abs(q) - half + r;
    return min(max(d.x, d.y), 0.0) + length(max(d, vec2f(0.0))) - r;
}

fn cover(p: vec2f, rect: vec4f, radii: vec4f) -> f32 {
    return clamp(0.5 - edge(p, rect, radii), 0.0, 1.0);
}

fn erf(x: vec2f) -> vec2f {
    let s = sign(x);
    let a = abs(x);
    var r = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    r *= r;
    return s - s / (r * r);
}

fn blurred_row(x: f32, y: f32, sigma: f32, corner: f32, half: vec2f) -> f32 {
    let d = min(half.y - corner - abs(y), 0.0);
    let c = half.x - corner + sqrt(max(0.0, corner * corner - d * d));
    let i = 0.5 + 0.5 * erf((x + vec2f(-c, c)) * (sqrt(0.5) / sigma));
    return i.y - i.x;
}

// A rounded box blurred the way a browser blurs a shadow.
fn blurred(p: vec2f, rect: vec4f, corner: f32, sigma: f32) -> f32 {
    let half = rect.zw * 0.5;
    let q = p - (rect.xy + half);
    let low = q.y - half.y;
    let high = q.y + half.y;
    let start = clamp(-3.0 * sigma, low, high);
    let end = clamp(3.0 * sigma, low, high);
    let step = (end - start) / 6.0;
    var y = start + step * 0.5;
    var v = 0.0;
    for (var i = 0; i < 6; i++) {
        let g = exp(-(y * y) / (2.0 * sigma * sigma)) / (sqrt(6.2831853) * sigma);
        v += blurred_row(q.x, q.y - y, sigma, corner, half) * g * step;
        y += step;
    }
    return v;
}

fn soft(p: vec2f, rect: vec4f, radii: vec4f, blur: f32) -> f32 {
    if rect.z <= 0.0 || rect.w <= 0.0 {
        return 0.0;
    }
    if blur <= 0.0 {
        return cover(p, rect, radii);
    }
    return blurred(p, rect, min(max(max(radii.x, radii.y), max(radii.z, radii.w)), min(rect.z, rect.w) * 0.5), blur * 0.5);
}

/// A picture that is shown much smaller than it is. One look per pixel would skip most of it, and leave jagged edges and
/// words that flicker as they move, so this takes the middle of a few. `px` is how far one pixel of the screen goes.
fn shrunk(t: texture_2d<f32>, uv: vec2f, px: vec2f) -> vec4f {
    let n = clamp(vec2i(ceil(abs(px) * vec2f(textureDimensions(t)) / 1.5)), vec2i(1), vec2i(6));
    var sum = vec4f(0.0);
    for (var y = 0; y < n.y; y++) {
        for (var x = 0; x < n.x; x++) {
            let at = (vec2f(f32(x), f32(y)) + 0.5) / vec2f(n) - 0.5;
            sum += textureSampleLevel(t, smooth_sampler, uv + at * px, 0.0);
        }
    }
    return sum / f32(n.x * n.y);
}

@fragment
fn fill(o: Out) -> @location(0) vec4f {
    let t = (o.at - o.rect.xy) / max(o.rect.zw, vec2f(1.0));
    let uv = o.uv.xy + t * o.uv.zw;
    let mask = textureSampleLevel(masks, smooth_sampler, uv, 0.0).r;
    let picture = textureSampleLevel(colors, smooth_sampler, uv, 0.0);
    let px = o.uv.zw / max(o.rect.zw, vec2f(1.0));

    var color = vec4f(o.color.rgb * o.color.a, o.color.a);
    switch o.kind {
        case FILL: {
            if o.uv.x > 0.5 {
                let mid = o.rect.xy + o.rect.zw * 0.5;
                let span = abs(o.rect.z * o.extra.x) + abs(o.rect.w * o.extra.y);
                let k = dot(o.at - mid, o.extra.xy) / max(span, 1.0) + 0.5;
                if k < o.uv.y || k >= o.uv.z {
                    discard;
                }
                let m = clamp((k - o.extra.z) / (o.extra.w - o.extra.z), 0.0, 1.0);
                let near = vec4f(o.color.rgb * o.color.a, o.color.a);
                let far = vec4f(o.color2.rgb * o.color2.a, o.color2.a);
                color = mix(near, far, m);
            }
            color *= cover(o.at, o.rect, o.radii);
        }
        case SHADOW: {
            let s = o.extra.w;
            let rect = vec4f(o.rect.xy + o.extra.xy - s, o.rect.zw + s * 2.0);
            let radii = select(vec4f(0.0), max(o.radii + s, vec4f(0.0)), o.radii > vec4f(0.0));
            color *= soft(o.at, rect, radii, o.extra.z) * (1.0 - cover(o.at, o.rect, o.radii));
        }
        case INNER_SHADOW: {
            let s = o.extra.w;
            let rect = vec4f(o.rect.xy + o.extra.xy + s, o.rect.zw - s * 2.0);
            color *= (1.0 - soft(o.at, rect, max(o.radii - s, vec4f(0.0)), o.extra.z)) * cover(o.at, o.rect, o.radii);
        }
        case MASK: {
            color *= mask + mask * (1.0 - mask) * o.extra.x;
        }
        case COLOR: {
            color = picture * o.color.a;
        }
        case PICTURE: {
            let inside = all(uv >= vec2f(0.0)) && all(uv <= vec2f(1.0));
            color = select(vec4f(0.0), shrunk(plane_a, uv, px), inside) * cover(o.at, o.rect, o.radii);
        }
        case VIDEO: {
            let inside = all(uv >= vec2f(0.0)) && all(uv <= vec2f(1.0));
            let y = (shrunk(plane_a, uv, px).r - 0.0627451) * 1.1643836;
            let u = shrunk(plane_b, uv, px).r - 0.5019608;
            let v = shrunk(plane_c, uv, px).r - 0.5019608;
            let rgb = vec3f(y + 1.7927411 * v, y - 0.2132486 * u - 0.5329093 * v, y + 2.1124018 * u);
            color = select(vec4f(0.0), vec4f(clamp(rgb, vec3f(0.0), vec3f(1.0)), 1.0), inside) * cover(o.at, o.rect, o.radii);
        }
        default: {
            // A border: the box less the box inside it, on the sides that have this colour.
            let w = o.extra;
            let rect = vec4f(o.rect.x + w.w, o.rect.y + w.x, o.rect.z - w.w - w.y, o.rect.w - w.x - w.z);
            let least = min(min(max(w.x, 0.001), max(w.y, 0.001)), min(max(w.z, 0.001), max(w.w, 0.001)));
            let radii = max(o.radii - max(max(w.x, w.y), max(w.z, w.w)), vec4f(0.0));
            let ring = cover(o.at, o.rect, o.radii) * (1.0 - select(0.0, cover(o.at, rect, radii), rect.z > 0.0 && rect.w > 0.0));
            // The corner between two sides runs from the outer corner to the inner one.
            let d = vec4f(o.at.y - o.rect.y, o.rect.x + o.rect.z - o.at.x, o.rect.y + o.rect.w - o.at.y, o.at.x - o.rect.x);
            let n = d / max(max(w, vec4f(least)), o.radii.xyzw * 0.0 + 0.001);
            var side = 0;
            var low = select(1e9, n.x, w.x > 0.0);
            if w.y > 0.0 && n.y < low { side = 1; low = n.y; }
            if w.z > 0.0 && n.z < low { side = 2; low = n.z; }
            if w.w > 0.0 && n.w < low { side = 3; low = n.w; }
            var on = o.uv.x;
            if side == 1 { on = o.uv.y; }
            if side == 2 { on = o.uv.z; }
            if side == 3 { on = o.uv.w; }
            color *= ring * on;
        }
    }
    var show = o.opacity * cover(o.seen, o.clip, o.clip_radii);
    if o.fade.z > 0.0 {
        show *= clamp((o.seen.y - o.fade.x) / o.fade.z, 0.0, 1.0);
    }
    if o.fade.w > 0.0 {
        show *= clamp((o.fade.y - o.seen.y) / o.fade.w, 0.0, 1.0);
    }
    return color * show;
}
