// Pass 1 ps_yuv:   YUY2 -> RGB at source size, with optional debanding
// Pass 2 ps_scale: FSR 1 EASU / Catmull-Rom / area downscale to the window size
// Pass 3 ps_final: FSR 1 RCAS sharpening, colour controls, dither
// EASU and RCAS follow AMD FidelityFX Super Resolution 1.0 (MIT, (c) 2021 Advanced Micro Devices, Inc.)
Texture2D<float4> t : register(t0);
SamplerState s : register(s0);
cbuffer C : register(b0) {
    float2 src; float2 dst;
    uint bt709; uint full; uint scaler; uint dither;
    float sharp; float deband; float bright; float contrast;
    float gamma; float sat; uint net; uint guided;
    uint deblur; uint3 pad;
};

void vs(uint i : SV_VertexID, out float4 pos : SV_Position, out float2 uv : TEXCOORD) {
    uv = float2((i << 1) & 2, i & 2);
    pos = float4(uv * float2(2, -2) + float2(-1, 1), 0, 1);
}

float hash(float2 p) { return frac(52.9829189 * frac(dot(p, float2(0.06711056, 0.00583715)))); }

// ---- pass 1. YUY2 packed as RGBA8 at half width: x=Y0 y=U z=Y1 w=V
float3 yuv(int2 p) {
    p = clamp(p, 0, int2(src) - 1);
    float4 c = t.Load(int3(p.x >> 1, p.y, 0));
    // Chroma is co-sited with the left luma pixel, hence +1 rather than +0.5
    return float3((p.x & 1) ? c.z : c.x, t.SampleLevel(s, float2(p.x + 1, p.y + 0.5) / src, 0).yw);
}

// With 1440p input at 1080p60, the MS2131 card squeezes each line to 1280 pixels and stretches it
// back to 1920, so its blur repeats every 3 pixels. One filter per position, fitted by least squares
// from this card's own 1080p60 (blurry) to 1080p50 (sharp) capture of the same screen.
static const float UNDO[3][9] = {
    { 0.025, -0.075,  0.126, 0.211, 0.952, -0.453,  0.221,  0.027, -0.034 },
    { 0.117, -0.232,  0.002, 0.511, 0.636,  0.130, -0.244,  0.149, -0.069 },
    { -0.064, 0.105, -0.279, 0.712, 0.677, -0.148,  0.034, -0.077,  0.040 },
};
float luma(int2 p) {
    p.x = clamp(p.x, 0, int(src.x) - 1);
    float4 c = t.Load(int3(p.x >> 1, p.y, 0));
    return (p.x & 1) ? c.z : c.x;
}

float4 ps_yuv(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target {
    int2 p = int2(pos.xy);
    float3 v = yuv(p);
    const float raw = v.x;
    if (guided && (p.x & 1) && p.x + 1 < int(src.x)) {
        // The card drops the colour of every odd pixel. Instead of the plain average of both
        // neighbours, lean towards the one whose brightness matches: edges stay clean.
        float4 a = t.Load(int3(p.x >> 1, p.y, 0)), b = t.Load(int3((p.x >> 1) + 1, p.y, 0));
        float2 w = 1 / (abs(float2(a.x, b.x) - v.x) + 0.02);
        v.yz = (a.yw * w.x + b.yw * w.y) / (w.x + w.y);
    }
    if (deband > 0) for (int i = 1; i <= 2; i++) {
        float r = hash(pos.xy + 17 * i) * 6.2831853, d = (4 + 12 * hash(pos.yx + 31 * i)) * i;
        int2 o = int2(round(float2(cos(r), sin(r)) * d)), q = int2(-o.y, o.x);
        float3 a = yuv(p + o), b = yuv(p - o), c = yuv(p + q), e = yuv(p - q);
        float3 far = max(max(abs(a - v), abs(b - v)), max(abs(c - v), abs(e - v)));
        v = far < deband ? (a + b + c + e) / 4 : v; // only where all four agree, so detail stays
    }
    if (deblur) {
        float sum = 0;
        for (int k = 0; k < 9; k++) sum += UNDO[p.x % 3][k] * luma(p + int2(k - 4, 0));
        v.x += sum - raw; // on top of any debanding, which only touches flat areas
    }
    float y = v.x * 255;
    float2 c = v.yz * 255 - 128;
    if (full) { y /= 255; c /= 255; } else { y = (y - 16) / 219; c /= 224; }
    return float4(saturate(bt709
        ? float3(y + 1.5748 * c.y, y - 0.1873 * c.x - 0.4681 * c.y, y + 1.8556 * c.x)
        : float3(y + 1.402 * c.y, y - 0.344136 * c.x - 0.714136 * c.y, y + 1.772 * c.x)), 1);
}

// ---- pass 2
float3 at(int2 p) { return t.Load(int3(clamp(p, 0, int2(src) - 1), 0)).rgb; }
float lum(float3 c) { return c.g + 0.5 * (c.r + c.b); }

float4 weights(float f) { // Catmull-Rom
    return float4(f * (-0.5 + f * (1 - 0.5 * f)), 1 + f * f * (-2.5 + 1.5 * f),
                  f * (0.5 + f * (2 - 1.5 * f)), f * f * (-0.5 + 0.5 * f));
}

void edge(inout float2 dir, inout float len, float w, float a, float b, float c, float d, float e) {
    float2 g = float2(d - b, e - a);
    float2 m = float2(max(abs(d - c), abs(c - b)), max(abs(e - c), abs(c - a)));
    float2 l = saturate(abs(g) / max(m, 1e-5));
    dir += g * w;
    len += dot(l, l) * w;
}

void tap(inout float3 sum, inout float wsum, float2 off, float2 dir, float2 len, float lob, float clp, float3 c) {
    float2 v = float2(dot(off, dir), dot(off, float2(-dir.y, dir.x))) * len;
    float d2 = min(dot(v, v), clp);
    float wb = 0.4 * d2 - 1, wa = lob * d2 - 1;
    wb = 25.0 / 16.0 * wb * wb - 9.0 / 16.0;
    float w = wb * wa * wa;
    sum += c * w; wsum += w;
}

float3 easu(int2 q, float2 f0) {
    float3 b = at(q + int2(0, -1)), c = at(q + int2(1, -1)),
           e = at(q + int2(-1, 0)), f = at(q), g = at(q + int2(1, 0)), h = at(q + int2(2, 0)),
           i = at(q + int2(-1, 1)), j = at(q + int2(0, 1)), k = at(q + int2(1, 1)), l = at(q + int2(2, 1)),
           n = at(q + int2(0, 2)), o = at(q + int2(1, 2));
    float lf = lum(f), lg = lum(g), lj = lum(j), lk = lum(k);
    float2 dir = 0; float len = 0;
    edge(dir, len, (1 - f0.x) * (1 - f0.y), lum(b), lum(e), lf, lg, lj);
    edge(dir, len, f0.x * (1 - f0.y), lum(c), lf, lg, lum(h), lk);
    edge(dir, len, (1 - f0.x) * f0.y, lf, lum(i), lj, lk, lum(n));
    edge(dir, len, f0.x * f0.y, lg, lj, lk, lum(l), lum(o));
    float d2 = dot(dir, dir);
    dir = d2 < 1.0 / 32768.0 ? float2(1, 0) : dir / sqrt(max(d2, 1e-9));
    len = len * 0.5; len *= len;
    float stretch = 1 / max(abs(dir.x), abs(dir.y));
    float2 len2 = float2(1 + (stretch - 1) * len, 1 - 0.5 * len);
    float lob = 0.5 + (0.21 - 0.5) * len, clp = 1 / lob, w = 0;
    float3 sum = 0;
    tap(sum, w, float2(0, -1) - f0, dir, len2, lob, clp, b);
    tap(sum, w, float2(1, -1) - f0, dir, len2, lob, clp, c);
    tap(sum, w, float2(-1, 0) - f0, dir, len2, lob, clp, e);
    tap(sum, w, float2(0, 0) - f0, dir, len2, lob, clp, f);
    tap(sum, w, float2(1, 0) - f0, dir, len2, lob, clp, g);
    tap(sum, w, float2(2, 0) - f0, dir, len2, lob, clp, h);
    tap(sum, w, float2(-1, 1) - f0, dir, len2, lob, clp, i);
    tap(sum, w, float2(0, 1) - f0, dir, len2, lob, clp, j);
    tap(sum, w, float2(1, 1) - f0, dir, len2, lob, clp, k);
    tap(sum, w, float2(2, 1) - f0, dir, len2, lob, clp, l);
    tap(sum, w, float2(0, 2) - f0, dir, len2, lob, clp, n);
    tap(sum, w, float2(1, 2) - f0, dir, len2, lob, clp, o);
    return clamp(sum / w, min(min(f, g), min(j, k)), max(max(f, g), max(j, k)));
}

float4 ps_scale(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target {
    float2 p = uv * src - 0.5, b = floor(p), f = p - b;
    int2 q = int2(b);
    int i, j;
    float3 sum = 0;
    if (scaler == 1) return float4(easu(q, f), 1);
    if (scaler == 2) { // smaller window: average the whole footprint, no shimmer
        for (j = 0; j < 4; j++) for (i = 0; i < 4; i++)
            sum += t.SampleLevel(s, uv + (float2(i, j) - 1.5) / 4 / dst, 0).rgb;
        return float4(sum / 16, 1);
    }
    float4 wx = weights(f.x), wy = weights(f.y);
    float3 lo = 1, hi = 0;
    for (j = 0; j < 4; j++) for (i = 0; i < 4; i++) {
        float3 v = at(q + int2(i - 1, j - 1));
        sum += v * wx[i] * wy[j];
        if ((i == 1 || i == 2) && (j == 1 || j == 2)) { lo = min(lo, v); hi = max(hi, v); }
    }
    return float4(clamp(sum, lo, hi), 1);
}

// ---- pass 3
float3 out_at(int2 p) { return t.Load(int3(clamp(p, 0, int2(dst) - 1), 0)).rgb; }

float4 ps_final(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target {
    int2 p = int2(uv * dst);
    float3 e = out_at(p);
    if (sharp > 0) {
        float3 b = out_at(p + int2(0, -1)), d = out_at(p + int2(-1, 0)),
               f = out_at(p + int2(1, 0)), h = out_at(p + int2(0, 1));
        float3 mn = min(min(b, d), min(f, h)), mx = max(max(b, d), max(f, h));
        float3 hit_min = min(mn, e) / max(4 * mx, 1e-4);
        float3 hit_max = (1 - max(mx, e)) / min(4 * mn - 4, -1e-4);
        float3 l = max(-hit_min, hit_max);
        float lobe = max(-0.1875, min(max(l.r, max(l.g, l.b)), 0)) * sharp;
        // Back off on single-pixel noise
        float lb = lum(b), ld = lum(d), le = lum(e), lf = lum(f), lh = lum(h);
        float range = max(max(max(lb, ld), max(lf, lh)), le) - min(min(min(lb, ld), min(lf, lh)), le);
        lobe *= 1 - 0.5 * saturate(abs((lb + ld + lf + lh) / 4 - le) / max(range, 1e-4));
        e = (lobe * (b + d + f + h) + e) / (4 * lobe + 1);
    }
    e = (e - 0.5) * contrast + 0.5 + bright;
    e = lerp(dot(e, float3(0.2126, 0.7152, 0.0722)), e, sat);
    e = pow(saturate(e), 1 / gamma);
    if (dither) e += (hash(pos.xy) - 0.5) / 255;
    return float4(e, 1);
}

// ---- performance overlay, drawn 1:1
float4 ps_overlay(float4 pos : SV_Position, float2 uv : TEXCOORD) : SV_Target { return t.SampleLevel(s, uv, 0); }
