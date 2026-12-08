struct Params { image: vec4<f32>, direction: vec4<f32>, mode: vec4<f32> }
@group(0) @binding(0) var a: texture_2d<f32>;
@group(0) @binding(1) var b: texture_2d<f32>;
@group(0) @binding(2) var<uniform> params: Params;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = array<vec2<f32>, 3>(vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0));
    return vec4(p[i],0.0,1.0);
}
fn pixel(side: u32, at: vec2<u32>) -> vec4<f32> {
    if side == 0u { return textureLoad(a,vec2<i32>(at),0); }
    return textureLoad(b,vec2<i32>(at),0);
}
fn sample_clamped(side: u32, at: vec2<f32>) -> vec4<f32> {
    let f = clamp(at-vec2(0.5), vec2(0.0), params.image.xy-vec2(1.0));
    let lo = vec2<u32>(floor(f));
    let hi = min(lo+vec2(1u), vec2<u32>(params.image.xy)-vec2(1u));
    let k = f-vec2<f32>(lo);
    let va = pixel(side,lo); let vb = pixel(side,vec2(hi.x,lo.y));
    let vc = pixel(side,vec2(lo.x,hi.y)); let vd = pixel(side,hi);
    let top = va+(vb-va)*k.x; let bot = vc+(vd-vc)*k.x;
    return top+(bot-top)*k.y;
}
fn card(side: u32, offset: vec2<f32>, xy: vec2<f32>) -> vec4<f32> {
    // CPU Card::hit order preserves rounding at moving edges.
    let eye = vec3(params.image.xy/2.0, -max(params.image.x,params.image.y)*6.0);
    let ex = vec3(1.0,0.0,0.0); let ey = vec3(0.0,1.0,0.0);
    let d = vec3(xy,0.0)-eye; let rhs = eye-vec3(offset,0.0); let nd = -d;
    let det = dot(ex,cross(ey,nd));
    let local = vec2(dot(rhs,cross(ey,nd)),dot(ex,cross(rhs,nd)))/det;
    let edge = min(min(local.x,params.image.x-local.x),min(local.y,params.image.y-local.y));
    let coverage = clamp(edge+0.5,0.0,1.0);
    if coverage <= 0.0 { return vec4(0.0); }
    return sample_clamped(side,local)*coverage;
}
fn eased(q: f32) -> f32 {
    if q < 0.5 { return 4.0*q*q*q; }
    let v = -2.0*q+2.0;
    return 1.0-v*v*v/2.0;
}
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    if e1 <= e0 { return select(1.0, 0.0, x >= e0); }
    let t = clamp((x-e0)/(e1-e0), 0.0, 1.0);
    return t*t*(3.0-2.0*t);
}
fn disc_blur(side: u32, xy: vec2<f32>, r: f32, base_r: f32) -> vec4<f32> {
    // The CPU keeps the sample count derived once from the base radius (#1871); the empty offset
    // set of the CPU also collapses to a single bilinear sample.
    if r < 0.5 { return sample_clamped(side, xy); }
    let n = clamp(u32(base_r*0.8), 8u, 48u);
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let rr = r*sqrt((f32(i)+0.5)/f32(n));
        let ang = f32(i)*2.399963;
        sum = sum + sample_clamped(side, xy+vec2(rr*cos(ang), rr*sin(ang)));
    }
    return sum*(1.0/f32(n));
}
fn quake_hash(x: i32, y: i32, s: u32) -> f32 {
    var h = bitcast<u32>(x) * 0x8DA6B343u ^ bitcast<u32>(y) * 0xD8163841u ^ s * 0xCB1AB31Fu ^ 0x9E3779B9u;
    h ^= h >> 15u;
    h = h * 0x2C1B3C6Du; h ^= h >> 12u;
    h = h * 0x297A2D39u; h ^= h >> 15u;
    return f32(h >> 8u) / f32(1u << 24u);
}
fn quake_vnoise(x: f32, y: f32, s: u32) -> f32 {
    let xi = floor(x); let yi = floor(y);
    let fx = x - xi; let fy = y - yi;
    let ux = fx * fx * (3.0 - 2.0 * fx);
    let uy = fy * fy * (3.0 - 2.0 * fy);
    let i = i32(xi); let j = i32(yi);
    let a = quake_hash(i, j, s);
    let b = quake_hash(i + 1, j, s);
    let c = quake_hash(i, j + 1, s);
    let d = quake_hash(i + 1, j + 1, s);
    let top = a + (b - a) * ux;
    let bot = c + (d - c) * ux;
    return top + (bot - top) * uy;
}
fn quake_bell(q: f32) -> f32 {
    let t = 4.0 * q * (1.0 - q);
    return t * t * (3.0 - 2.0 * t);
}
fn quake_sample(at: vec4<f32>, q: f32, seed: u32, shake: f32, rot: f32) -> vec4<f32> {
    let w = params.image.x; let h = params.image.y;
    let e = quake_bell(q);
    let ox = (quake_vnoise(q * 45.0, 0.5, seed) - 0.5) * 2.0 * shake * e;
    let oy = (quake_vnoise(q * 45.0, 7.5, seed + 1u) - 0.5) * 2.0 * shake * e;
    let r = (quake_vnoise(q * 30.0, 3.5, seed + 2u) - 0.5) * rot * e;
    let zoom = 1.0 + 0.08 * e;
    let r_sn = sin(r); let r_cs = cos(r);
    let ux = (at.x - w / 2.0) / zoom;
    let uy = (at.y - h / 2.0) / zoom;
    let sx = ux * r_cs - uy * r_sn + w / 2.0 - ox;
    let sy = ux * r_sn + uy * r_cs + h / 2.0 - oy;
    let k = smoothstep(0.3, 0.7, q);
    let sa = sample_clamped(0u, vec2(sx, sy));
    let sb = sample_clamped(1u, vec2(sx, sy));
    if k <= 0.0 { return sa; }
    if k >= 1.0 { return sb; }
    return sa + (sb - sa) * k;
}
fn earthquake(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u, vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u, vec2<u32>(at.xy)); }
    let shake = params.image.w;
    let seed = u32(params.direction.x);
    let rot = params.mode.y;
    let count = u32(params.mode.z);
    let shutter = params.mode.w;
    if count <= 1u || shutter <= 1e-5 {
        return quake_sample(at, p, seed, shake, rot);
    }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < count; i++) {
        let q = clamp(p + (f32(i) / f32(count - 1u) - 0.5) * shutter, 0.0, 1.0);
        sum = sum + quake_sample(at, q, seed, shake, rot);
    }
    return sum * (1.0 / f32(count));
}
fn blur_dissolve(at: vec4<f32>) -> vec4<f32> {
    // CPU: k = smoothstep(0.25, 0.75, p); the sides are blurred by the box passes run on the
    // isolated side images (sa / sb, skipped below 0.3), so the output is a plain mix of the
    // blurred sides at the same k.
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let k = smoothstep(0.25, 0.75, p);
    let va = pixel(0u,vec2<u32>(at.xy));
    let vb = pixel(1u,vec2<u32>(at.xy));
    return va+(vb-va)*k;
}
fn lens_blur(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    let r = params.image.w;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let k = smoothstep(0.3, 0.7, p);
    let ra = r*smoothstep(0.0, 0.55, p);
    let rb = r*(1.0-smoothstep(0.45, 1.0, p));
    var a_col = vec4<f32>(0.0);
    var b_col = vec4<f32>(0.0);
    if k < 1.0 { a_col = disc_blur(0u, at.xy, ra, r); }
    if k > 0.0 { b_col = disc_blur(1u, at.xy, rb, r); }
    return a_col+(b_col-a_col)*k;
}

fn cross_zoom_ease_in(q: f32) -> f32 {
    let c = clamp(q, 0.0, 1.0);
    return c*c*c;
}
fn cross_zoom_ease_out(q: f32) -> f32 {
    let c = clamp(q, 0.0, 1.0);
    let v = 1.0-c;
    return 1.0-v*v*v;
}
fn cross_zoom_bell(p: f32) -> f32 {
    let t = 4.0*p*(1.0-p);
    return t*t*(3.0-2.0*t);
}
fn cross_zoom_zoom_blur(side: u32, x: f32, y: f32, cx: f32, cy: f32, k: f32, n: u32) -> vec4<f32> {
    let dx = (x-cx)*k*0.5;
    let dy = (y-cy)*k*0.5;
    let x0 = x-dx;
    let y0 = y-dy;
    if n <= 1u || abs(dx)+abs(dy) < 0.5 { return sample_clamped(side, vec2(x0, y0)); }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let t = f32(i)/f32(n-1u)*2.0-1.0;
        sum = sum + sample_clamped(side, vec2(x0+dx*t, y0+dy*t));
    }
    return sum*(1.0/f32(n));
}
fn cross_zoom(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let st = params.image.w;
    let cx = params.direction.x;
    let cy = params.direction.y;
    let w = params.image.x;
    let h = params.image.y;
    let k = smoothstep(0.3, 0.7, p);
    let env = cross_zoom_bell(p);
    let za = 1.0+3.0*st*cross_zoom_ease_in(min(p/0.5, 1.0));
    let zb = 1.0+3.0*st*(1.0-cross_zoom_ease_out(clamp((p-0.5)/0.5, 0.0, 1.0)));
    let blur = st*env*0.6;
    let n = clamp(u32(ceil(abs(blur*max(w, h)*0.5)*0.5)), 1u, 40u);
    let qx = (at.x-cx)/za+cx;
    let qy = (at.y-cy)/za+cy;
    let rx = (at.x-cx)/zb+cx;
    let ry = (at.y-cy)/zb+cy;
    var a_col = vec4<f32>(0.0);
    var b_col = vec4<f32>(0.0);
    if k < 1.0 { a_col = cross_zoom_zoom_blur(0u, qx, qy, cx, cy, blur, n); }
    if k > 0.0 { b_col = cross_zoom_zoom_blur(1u, rx, ry, cx, cy, blur, n); }
    return a_col+(b_col-a_col)*k;
}

fn radial_bell(p: f32) -> f32 {
    let t = 4.0*p*(1.0-p);
    return t*t*(3.0-2.0*t);
}
fn radial_taps(len: f32) -> u32 {
    // CPU taps(): clamp(ceil(abs(len)*0.5), 1, 40). min() keeps the float->u32 cast in range.
    return clamp(u32(min(ceil(abs(len)*0.5), 40.0)), 1u, 40u);
}
fn radial_spin(side: u32, sx: f32, sy: f32, rx: f32, ry: f32, cx: f32, cy: f32, ang: f32, n: u32) -> vec4<f32> {
    if n <= 1u || abs(ang) < 1e-4 { return sample_clamped(side, vec2(sx,sy)); }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let a = (f32(i)/f32(n-1u)-0.5)*ang;
        let sc = vec2(sin(a), cos(a));
        let p = vec2(cx,cy)+vec2(rx*sc.y-ry*sc.x, rx*sc.x+ry*sc.y);
        sum = sum + sample_clamped(side, p);
    }
    return sum*(1.0/f32(n));
}
fn radial_blur(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let ang_max = params.direction.x * 0.0174532925199433;
    let cx = params.direction.y;
    let cy = params.direction.z;
    let w = params.image.x;
    let h = params.image.y;
    let env = radial_bell(p);
    let ang = ang_max * env;
    let n = radial_taps(ang * max(w,h) * 0.5);
    let ra = ang_max*0.25*pow(clamp(p,0.0,1.0),3.0);
    let rb = -ang_max*0.25*pow(clamp(1.0-p,0.0,1.0),3.0);
    let ux = at.x - cx;
    let uy = at.y - cy;
    let k = smoothstep(0.3, 0.7, p);
    var a_col = vec4<f32>(0.0);
    var b_col = vec4<f32>(0.0);
    if k < 1.0 {
        let sc = vec2(sin(-ra), cos(ra));
        let sx = cx + ux*sc.y - uy*sc.x;
        let sy = cy + ux*sc.x + uy*sc.y;
        a_col = radial_spin(0u, sx, sy, sx-cx, sy-cy, cx, cy, ang, n);
    }
    if k > 0.0 {
        let sc = vec2(sin(-rb), cos(rb));
        let sx = cx + ux*sc.y - uy*sc.x;
        let sy = cy + ux*sc.x + uy*sc.y;
        b_col = radial_spin(1u, sx, sy, sx-cx, sy-cy, cx, cy, ang, n);
    }
    return a_col+(b_col-a_col)*k;
}

// Flare (mode 4): anamorphic light blob rendering both sides mixed as the CPU does.
fn blob(x: f32, y: f32, cx: f32, cy: f32, r: f32) -> f32 {
    let d2 = ((x-cx)*(x-cx)+(y-cy)*(y-cy))/max(r*r,1e-6);
    return exp(-d2);
}
fn bell(p: f32) -> f32 {
    let t = 4.0*p*(1.0-p);
    return t*t*(3.0-2.0*t);
}
fn flare_base(k: f32, at: vec2<u32>) -> vec4<f32> {
    // The CPU reads both inputs at the pixel's nearest texel (unwarped, clamped).
    let pa = pixel(0u,at); let pb = pixel(1u,at);
    if k <= 0.0 { return pa; }
    if k >= 1.0 { return pb; }
    return pa+(pb-pa)*k;
}
fn flare(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let w = params.image.x; let h = params.image.y;
    let x = at.x; let y = at.y;
    let col = vec3(params.mode.y, params.mode.z, params.mode.w);
    let amt = params.direction.y;
    let ang = params.direction.z;
    let rad = (ang+90.0)*0.017453292519943295;
    let dx = sin(rad); let dy = -cos(rad);
    let diag = sqrt(w*w+h*h);
    let fx = w/2.0+dx*diag*(p-0.5)*0.9;
    let fy = h/2.0+dy*diag*(p-0.5)*0.9;
    let unit = max(h, 1.0);
    let k = smoothstep(0.3, 0.7, p);
    let env = bell(p);
    let c = flare_base(k, vec2<u32>(at.xy));
    let rx = x-fx; let ry = y-fy;
    let along = rx*dx+ry*dy;
    let across = -rx*dy+ry*dx;
    let core = blob(x,y,fx,fy,unit*0.06)*3.0+blob(x,y,fx,fy,unit*0.35)*0.6;
    let streak = exp(-abs(across)/(unit*0.01))*exp(-abs(along)/(diag*0.35))*1.5;
    let gx = w-fx; let gy = h-fy;
    let ghost = blob(x,y,gx,gy,unit*0.08)*0.4+blob(x,y,(gx+fx)/2.0,(gy+fy)/2.0,unit*0.05)*0.3;
    let add = (core+streak+ghost)*amt*env;
    return vec4<f32>(c[0]+col.r*add, c[1]+col.g*add, c[2]+col.b*add, min(c[3]+max(add,0.0), 1.0));
}

fn zoom_blur_pass(at: vec4<f32>) -> vec4<f32> {
    // Zoom Blur: radial streak blur whose strength peaks at the midpoint.
    let p = params.image.z;
    let st = params.direction.z;
    let cx = params.direction.x;
    let cy = params.direction.y;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let k = smoothstep(0.3, 0.7, p);
    let maxwh = max(params.image.x, params.image.y);
    let tt = 4.0*p*(1.0-p);
    let env = tt*tt*(3.0-2.0*tt);
    let blur = st*env*0.6;
    let n = clamp(u32(ceil(abs(blur)*maxwh*0.25)), 1u, 40u);
    let za = 1.0 + 0.1*st*p*p*p;
    let zb = 1.0 + 0.1*st*(1.0-p)*(1.0-p)*(1.0-p);
    var a_col = vec4<f32>(0.0);
    var b_col = vec4<f32>(0.0);
    if k < 1.0 { a_col = zoom_blur_side(0u, at, za, cx, cy, blur, n); }
    if k > 0.0 { b_col = zoom_blur_side(1u, at, zb, cx, cy, blur, n); }
    return a_col+(b_col-a_col)*k;
}
fn zoom_blur_side(side: u32, at: vec4<f32>, z: f32, cx: f32, cy: f32, blur: f32, n: u32) -> vec4<f32> {
    let x = (at.x - cx)/z + cx;
    let y = (at.y - cy)/z + cy;
    let dx = (x - cx)*blur*0.5;
    let dy = (y - cy)*blur*0.5;
    // line_blur: n<=1 or a sub-half-pixel extent -> a single bilinear sample.
    if n <= 1u || abs(dx)+abs(dy) < 0.5 { return sample_clamped(side, vec2(x-dx, y-dy)); }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let t = f32(i)/f32(n-1)*2.0 - 1.0;
        sum = sum + sample_clamped(side, vec2(x-dx+dx*t, y-dy+dy*t));
    }
    return sum*(1.0/f32(n));
}
fn directional_line_blur(side: u32, cx: f32, cy: f32, hx: f32, hy: f32, n: u32) -> vec4<f32> {
    if n <= 1u || (abs(hx)+abs(hy)) < 0.5 {
        return sample_clamped(side, vec2(cx, cy));
    }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let t = f32(i)/f32(n-1u)*2.0-1.0;
        sum = sum + sample_clamped(side, vec2(cx+hx*t, cy+hy*t));
    }
    return sum*(1.0/f32(n));
}
fn directional_blur(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    let base = params.image.w;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    let k = smoothstep(0.3, 0.7, p);
    let env_t = 4.0*p*(1.0-p);
    let env = env_t*env_t*(3.0-2.0*env_t);
    let len = base*env;
    let n = clamp(u32(ceil(len)), 1u, 40u);
    let shift = len*0.5;
    let dx = params.direction.y;
    let dy = params.direction.z;
    var a_col = vec4<f32>(0.0);
    if k < 1.0 {
        a_col = directional_line_blur(0u, at.x-dx*shift*p, at.y-dy*shift*p, dx*len, dy*len, n);
    }
    var b_col = vec4<f32>(0.0);
    if k > 0.0 {
        b_col = directional_line_blur(1u, at.x+dx*shift*(1.0-p), at.y+dy*shift*(1.0-p), dx*len, dy*len, n);
    }
    return a_col+(b_col-a_col)*k;
}

fn sigmoid(u: f32) -> f32 {
    return 1.0 / (1.0 + exp(-(u - 0.5) * 14.0));
}
fn whip_pushed(direction: vec2<f32>, travel: f32, e: f32, xy: vec2<f32>) -> vec4<f32> {
    let va = card(0u, direction * travel * e, xy);
    let vb = card(1u, direction * travel * (e - 1.0), xy);
    return vb + va * (1.0 - vb.a);
}
// The pushed image, sample_bilinear_clamped at (sx, sy): four centre composites bilinearly
// interpolated, exactly as the CPU stores the pushed image and samples it in line_blur.
fn whip_pushed_sampled(direction: vec2<f32>, travel: f32, e: f32, sx: f32, sy: f32) -> vec4<f32> {
    let w = params.image.x;
    let h = params.image.y;
    let fx = clamp(sx - 0.5, 0.0, w - 1.0);
    let fy = clamp(sy - 0.5, 0.0, h - 1.0);
    let x0 = floor(fx);
    let y0 = floor(fy);
    let x1 = min(x0 + 1.0, w - 1.0);
    let y1 = min(y0 + 1.0, h - 1.0);
    let tx = fx - x0;
    let ty = fy - y0;
    let v00 = whip_pushed(direction, travel, e, vec2(x0 + 0.5, y0 + 0.5));
    let v01 = whip_pushed(direction, travel, e, vec2(x1 + 0.5, y0 + 0.5));
    let v10 = whip_pushed(direction, travel, e, vec2(x0 + 0.5, y1 + 0.5));
    let v11 = whip_pushed(direction, travel, e, vec2(x1 + 0.5, y1 + 0.5));
    let top = v00 + (v01 - v00) * tx;
    let bot = v10 + (v11 - v10) * tx;
    return top + (bot - top) * ty;
}
fn whip(at: vec4<f32>) -> vec4<f32> {
    let p = params.image.z;
    let blur_frac = params.image.w;
    var direction = vec2(1.0, 0.0);
    switch u32(params.direction.x) { case 0u: { direction = vec2(0.0, 1.0); } case 1u: { direction = vec2(-1.0, 0.0); } case 2u: { direction = vec2(0.0, -1.0); } default: {} }
    let travel = max(dot(abs(direction), params.image.xy), 1.0);
    let e = (sigmoid(p) - sigmoid(0.0)) / (sigmoid(1.0) - sigmoid(0.0));
    let bell_t = 4.0 * p * (1.0 - p);
    let bell = bell_t * bell_t * (3.0 - 2.0 * bell_t);
    let len = blur_frac * bell * travel * 0.18;
    if len < 0.75 { return whip_pushed(direction, travel, e, at.xy); }
    let n = clamp(u32(ceil(len)), 1u, 40u);
    if n <= 1u { return whip_pushed(direction, travel, e, at.xy); }
    let dx = direction.x * len;
    let dy = direction.y * len;
    if (abs(dx) + abs(dy)) < 0.5 { return whip_pushed(direction, travel, e, at.xy); }
    var sum = vec4<f32>(0.0);
    for (var i = 0u; i < n; i++) {
        let t = f32(i) / f32(n - 1u) * 2.0 - 1.0;
        sum = sum + whip_pushed_sampled(direction, travel, e, at.xy.x + dx * t, at.xy.y + dy * t);
    }
    return sum * (1.0 / f32(n));
}

// ---------------- Glow (mode 5) ----------------
fn bell_p(p: f32) -> f32 {
    let t = 4.0*p*(1.0-p);
    return t*t*(3.0-2.0*t);
}
fn glow_texel(x: u32, y: u32, k: f32) -> vec4<f32> {
    // The CPU lerps the two inputs texel to texel (no sampling) as the swap mixes.
    let p = vec2<i32>(i32(x), i32(y));
    let va = textureLoad(a, p, 0);
    let vb = textureLoad(b, p, 0);
    return va+(vb-va)*k;
}
fn glow_h1(x: u32, y: u32, r0: u32, k: f32) -> vec4<f32> {
    // Horizontal box pass (r = 1: 3 clamped taps, r = 0: identity) over the lerp.
    if r0 == 0u { return glow_texel(x, y, k); }
    let w = u32(params.image.x);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let xx = clamp(i32(x)+i, 0, i32(w)-1);
        s = s + glow_texel(u32(xx), y, k);
    }
    return s*(1.0/3.0);
}
fn glow_h2(x: u32, y: u32, r1: u32, r0: u32, k: f32) -> vec4<f32> {
    if r1 == 0u { return glow_h1(x, y, r0, k); }
    let w = u32(params.image.x);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let xx = clamp(i32(x)+i, 0, i32(w)-1);
        s = s + glow_h1(u32(xx), y, r0, k);
    }
    return s*(1.0/3.0);
}
fn glow_h3(x: u32, y: u32, r2: u32, r1: u32, r0: u32, k: f32) -> vec4<f32> {
    if r2 == 0u { return glow_h2(x, y, r1, r0, k); }
    let w = u32(params.image.x);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let xx = clamp(i32(x)+i, 0, i32(w)-1);
        s = s + glow_h2(u32(xx), y, r1, r0, k);
    }
    return s*(1.0/3.0);
}
fn glow_v1(x: u32, y: u32, r0: u32, r1: u32, r2: u32, k: f32) -> vec4<f32> {
    if r0 == 0u { return glow_h3(x, y, r2, r1, r0, k); }
    let h = u32(params.image.y);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let yy = clamp(i32(y)+i, 0, i32(h)-1);
        s = s + glow_h3(x, u32(yy), r2, r1, r0, k);
    }
    return s*(1.0/3.0);
}
fn glow_v2(x: u32, y: u32, r1: u32, r0: u32, r2: u32, k: f32) -> vec4<f32> {
    if r1 == 0u { return glow_v1(x, y, r0, r1, r2, k); }
    let h = u32(params.image.y);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let yy = clamp(i32(y)+i, 0, i32(h)-1);
        s = s + glow_v1(x, u32(yy), r0, r1, r2, k);
    }
    return s*(1.0/3.0);
}
fn glow_v3(x: u32, y: u32, r2: u32, r1: u32, r0: u32, k: f32) -> vec4<f32> {
    if r2 == 0u { return glow_v2(x, y, r1, r0, r2, k); }
    let h = u32(params.image.y);
    var s = vec4<f32>(0.0);
    for (var i = -1; i <= 1; i++) {
        let yy = clamp(i32(y)+i, 0, i32(h)-1);
        s = s + glow_v2(x, u32(yy), r1, r0, r2, k);
    }
    return s*(1.0/3.0);
}
fn glow_blur(x: u32, y: u32, k: f32, r0: u32, r1: u32, r2: u32) -> vec4<f32> {
    // The CPU runs all horizontal box passes (radii r0, r1, r2) then all vertical passes, with
    // the repeat-edge clamps as in this code.
    return glow_v3(x, y, r2, r1, r0, k);
}
fn glow_out(p: f32, x: u32, y: u32, intensity: f32, r0: u32, r1: u32, r2: u32) -> vec4<f32> {
    let k = smoothstep(0.3, 0.7, p);
    let gain = intensity*bell_p(p)*2.0;
    let base = glow_texel(x, y, k);
    let gl = glow_blur(x, y, k, r0, r1, r2);
    return vec4<f32>(base.x+gl.x*gain, base.y+gl.y*gain, base.z+gl.z*gain, max(base.w, gl.w*min(gain, 1.0)));
}

@fragment
fn fs(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    if u32(params.mode.x) == 2u { return blur_dissolve(at); }
    if u32(params.mode.x) == 1u { return lens_blur(at); }
    if u32(params.mode.x) == 9u { return earthquake(at); }
    if u32(params.mode.x) == 3u { return cross_zoom(at); }
    if u32(params.mode.x) == 4u { return flare(at); }
    if u32(params.mode.x) == 6u { return zoom_blur_pass(at); }
    if u32(params.mode.x) == 10u { return directional_blur(at); }
    if u32(params.mode.x) == 7u { return radial_blur(at); }
    if u32(params.mode.x) == 8u { return whip(at); }
    if u32(params.mode.x) == 5u {
        if at.y < 0.0 || at.y >= params.image.y || at.x < 0.0 || at.x >= params.image.x { return vec4<f32>(0.0); }
        let p = params.image.z;
        if p <= 0.0 { return pixel(0u, vec2<u32>(at.xy)); }
        if p >= 1.0 { return pixel(1u, vec2<u32>(at.xy)); }
        return glow_out(p, vec2<u32>(at.xy).x, vec2<u32>(at.xy).y, params.direction.x, u32(params.direction.y), u32(params.direction.z), u32(params.direction.w));
    }
    let p = params.image.z;
    if p <= 0.0 { return pixel(0u,vec2<u32>(at.xy)); }
    if p >= 1.0 { return pixel(1u,vec2<u32>(at.xy)); }
    if u32(params.mode.x) == 11u {
        let spacing = params.direction.x;
        let half_spacing = spacing * 0.5;
        let cell = at.xy - params.image.xy * 0.5 + vec2(half_spacing);
        let offset = cell - floor(cell / spacing) * spacing - vec2(half_spacing);
        let distance = length(offset) - params.direction.y;
        let edge = params.direction.z;
        let incoming = 1.0 - smoothstep(-edge, edge, distance);
        let texel = vec2<u32>(at.xy);
        return pixel(0u, texel) * (1.0 - incoming) + pixel(1u, texel) * incoming;
    }
    var direction = vec2(0.0,1.0);
    switch u32(params.direction.x) { case 1u: { direction=vec2(-1.0,0.0); } case 2u: { direction=vec2(0.0,-1.0); } case 3u: { direction=vec2(1.0,0.0); } default: {} }
    let travel = max(dot(abs(direction),params.image.xy),1.0);
    // CPU shutter: 12 taps at full blur, 0.12 timeline fraction exposure.
    let blur = params.image.w; var count=1u;
    if blur > 0.0 { count=clamp(u32(ceil(blur*12.0)),2u,12u); }
    var sum=vec4(0.0);
    for(var s=0u;s<count;s++) {
        var q=p;
        if count>1u { q=clamp(p+(f32(s)/f32(count-1u)-0.5)*(0.12*blur),0.0,1.0); }
        let e=eased(q);
        let va=card(0u,direction*travel*e,at.xy);
        let vb=card(1u,direction*travel*(e-1.0),at.xy);
        sum+=vb+va*(1.0-vb.a);
    }
    return sum*(1.0/f32(count));
}
