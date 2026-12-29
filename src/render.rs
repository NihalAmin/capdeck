//! Three fullscreen passes: YUY2 -> RGB, scale, sharpen/colour.
use crate::{nn::Net, overlay::Overlay, settings::*};
use windows::{
    Win32::{
        Foundation::HMODULE,
        Graphics::{Direct3D::{Fxc::*, *}, Direct3D11::*, Dxgi::{Common::*, IDXGIAdapter}},
    },
    core::*,
};

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Consts {
    src: [f32; 2], dst: [f32; 2],
    bt709: u32, full: u32, scaler: u32, dither: u32,
    sharp: f32, deband: f32, bright: f32, contrast: f32,
    gamma: f32, sat: f32, net: u32, guided: u32,
}

impl Consts {
    /// `original` skips every enhancement (hold-to-compare).
    pub fn new(s: &Settings, bt709: bool, full: bool, src: (u32, u32), dst: (u32, u32), original: bool) -> Self {
        let v = |i: usize| (if original { 0 } else { s.sliders[i] }) as f32;
        let pct = |i: usize| (if original { 100 } else { s.sliders[i] }) as f32 / 100.0;
        // Upscaling a picture that is not enlarged: double, sharpen, shrink back
        let run = !original && (dst.0 > src.0 || s.native);
        let scaler = if run && s.upscaler == 1 { 1 } else if dst.0 < src.0 { 2 } else { 0 };
        let mut c = Consts {
            src: [src.0 as f32, src.1 as f32], dst: [dst.0 as f32, dst.1 as f32],
            bt709: bt709 as u32, full: full as u32, scaler, dither: 0,
            sharp: v(SHARPEN) / 100.0, deband: v(DEBAND) * 0.0015, bright: v(BRIGHTNESS) / 200.0,
            contrast: pct(CONTRAST), gamma: pct(GAMMA), sat: pct(SATURATION),
            net: (run && s.upscaler == 2) as u32, guided: !original as u32,
        };
        c.dither = (c.deband > 0.0 || c.bright != 0.0 || c.contrast != 1.0 || c.gamma != 1.0) as u32;
        c
    }
    /// The upscaler runs although the picture is not enlarged.
    fn native(&self) -> bool { self.dst[0] <= self.src[0] && (self.net == 1 || self.scaler == 1) }
    /// What the scaling step does with these settings.
    pub fn scaling(&self) -> &'static str {
        if self.native() { return if self.net == 1 { "FSRCNNX 1:1" } else { "FSR 1:1" }; }
        if self.src == self.dst { return "none, 1:1"; }
        if self.net == 1 { return "FSRCNNX"; }
        ["plain", "FSR", "shrink"][self.scaler as usize]
    }
}

/// GPU time in ms: convert + deband, scale, sharpen + colour, overlay.
pub type GpuMs = [f64; 4];

type Target = (ID3D11RenderTargetView, ID3D11ShaderResourceView, (u32, u32));

pub struct Pipeline {
    pub dev: ID3D11Device, pub ctx: ID3D11DeviceContext,
    ps: [Option<ID3D11PixelShader>; 4], blend: Option<ID3D11BlendState>, cb: ID3D11Buffer, mid: [Option<Target>; 4], net: Option<Net>,
    disjoint: ID3D11Query, stamps: [ID3D11Query; 5], pending: bool,
    /// Sum and count of the timings since the caller last cleared them.
    pub gpu: (GpuMs, u32), pub overlay: Option<Overlay>,
}

pub fn compile(src: &str, entry: PCSTR, target: PCSTR) -> Result<Vec<u8>> {
    let (mut code, mut err) = (None, None);
    unsafe {
        let bytes = |b: &ID3DBlob| std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()).to_vec();
        D3DCompile(src.as_ptr() as _, src.len(), None, None, None, entry, target, D3DCOMPILE_OPTIMIZATION_LEVEL3, 0, &mut code, Some(&mut err))
            .map_err(|e| Error::new(e.code(), err.as_ref().map(|b| String::from_utf8_lossy(&bytes(b)).into_owned()).unwrap_or_default()))?;
        Ok(bytes(&code.unwrap()))
    }
}

impl Pipeline {
    pub fn new(adapter: Option<&IDXGIAdapter>, kind: D3D_DRIVER_TYPE) -> Result<Self> {
        unsafe {
            let (mut dev, mut ctx) = (None, None);
            D3D11CreateDevice(adapter, kind, HMODULE::default(), D3D11_CREATE_DEVICE_SINGLETHREADED, Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
            let (dev, ctx): (ID3D11Device, ID3D11DeviceContext) = (dev.unwrap(), ctx.unwrap());
            let src = include_str!("shader.hlsl");
            let mut vs = None;
            dev.CreateVertexShader(&compile(src, s!("vs"), s!("vs_5_0"))?, None, Some(&mut vs))?;
            let mut ps = [const { None }; 4];
            for (p, name) in ps.iter_mut().zip([s!("ps_yuv"), s!("ps_scale"), s!("ps_final"), s!("ps_overlay")]) {
                dev.CreatePixelShader(&compile(src, name, s!("ps_5_0"))?, None, Some(p))?;
            }
            let mut smp = None;
            dev.CreateSamplerState(&D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER, MaxLOD: f32::MAX, ..Default::default()
            }, Some(&mut smp))?;
            let mut cb = None;
            dev.CreateBuffer(&D3D11_BUFFER_DESC {
                ByteWidth: size_of::<Consts>() as u32, Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default()
            }, None, Some(&mut cb))?;
            let query = |q| -> Result<ID3D11Query> {
                let mut out = None;
                dev.CreateQuery(&D3D11_QUERY_DESC { Query: q, MiscFlags: 0 }, Some(&mut out))?;
                Ok(out.unwrap())
            };
            let disjoint = query(D3D11_QUERY_TIMESTAMP_DISJOINT)?;
            let ts = || query(D3D11_QUERY_TIMESTAMP);
            let stamps = [ts()?, ts()?, ts()?, ts()?, ts()?];
            let mut blend = None;
            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC { // premultiplied alpha
                BlendEnable: true.into(), SrcBlend: D3D11_BLEND_ONE, DestBlend: D3D11_BLEND_INV_SRC_ALPHA, BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE, DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA, BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            dev.CreateBlendState(&bd, Some(&mut blend))?;
            ctx.VSSetShader(vs.as_ref(), None);
            ctx.PSSetSamplers(0, Some(&[smp]));
            ctx.PSSetConstantBuffers(0, Some(&[cb.clone()]));
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            Ok(Pipeline { dev, ctx, ps, blend, cb: cb.unwrap(), mid: Default::default(), net: None, disjoint, stamps, pending: false, gpu: Default::default(), overlay: None })
        }
    }

    /// CPU-writable YUY2 texture (two pixels per texel).
    pub fn source(&self, w: u32, h: u32) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        let (mut tex, mut srv) = (None, None);
        unsafe {
            self.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: w / 2, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32, MiscFlags: 0,
            }, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            Ok((tex, srv.unwrap()))
        }
    }

    /// Copies one tightly packed YUY2 frame; `data` must hold w*h*2 bytes.
    pub fn upload(&self, tex: &ID3D11Texture2D, data: &[u8], w: u32) -> Result<()> {
        let row = w as usize * 2;
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(tex, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            for (y, line) in data.chunks_exact(row).enumerate() {
                std::ptr::copy_nonoverlapping(line.as_ptr(), (m.pData as *mut u8).add(y * m.RowPitch as usize), row);
            }
            self.ctx.Unmap(tex, 0);
        }
        Ok(())
    }

    fn target(&mut self, i: usize, size: (u32, u32)) -> Result<Target> {
        if let Some(t) = &self.mid[i] && t.2 == size { return Ok(t.clone()); }
        let (mut tex, mut rtv, mut srv) = (None, None, None);
        unsafe {
            self.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: size.0, Height: size.1, MipLevels: 1, ArraySize: 1,
                Format: DXGI_FORMAT_R10G10B10A2_UNORM, // 10-bit, so debanding survives to the final dither
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET).0 as u32, CPUAccessFlags: 0, MiscFlags: 0,
            }, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.dev.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
        }
        let t = (rtv.unwrap(), srv.unwrap(), size);
        self.mid[i] = Some(t.clone());
        Ok(t)
    }

    pub fn draw(&mut self, input: &ID3D11ShaderResourceView, c: &Consts, out: &ID3D11RenderTargetView, at: (f32, f32)) -> Result<()> {
        let src = (c.src[0] as u32, c.src[1] as u32);
        let dst = (c.dst[0] as u32, c.dst[1] as u32);
        let a = self.target(0, src)?;
        let b = if src == dst && !c.native() { None } else { Some(self.target(1, dst)?) };
        let doubled = (src.0 * 2, src.1 * 2);
        let wide = if c.native() { vec![self.target(2, doubled)?, self.target(3, doubled)?] } else { vec![] };
        if c.net == 1 && self.net.is_none() { self.net = Some(Net::new(&self.dev)?); } // first use only
        let ctx = self.ctx.clone();
        let shaders = self.ps.clone();
        let pass = |ps: usize, from: &ID3D11ShaderResourceView, to: &ID3D11RenderTargetView, at: (f32, f32), size: (u32, u32)| unsafe {
            ctx.OMSetRenderTargets(Some(&[Some(to.clone())]), None);
            ctx.PSSetShaderResources(0, Some(&[Some(from.clone())]));
            ctx.PSSetShader(shaders[ps].as_ref(), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: at.0, TopLeftY: at.1, Width: size.0 as f32, Height: size.1 as f32, MinDepth: 0.0, MaxDepth: 1.0,
            }]));
            ctx.Draw(3, 0);
        };
        unsafe {
            let time = !self.pending;
            let stamps = self.stamps.clone();
            let stamp = |i: usize| if time { ctx.End(&stamps[i]) };
            if time { ctx.Begin(&self.disjoint); }
            stamp(0);
            ctx.UpdateSubresource(&self.cb, 0, None, c as *const _ as _, 0, 0);
            pass(0, input, &a.0, (0.0, 0.0), src);
            stamp(1);
            let net_out;
            let last = match &b {
                Some(b) if c.native() => {
                    let step = |c: Consts, from: &_, to: &Target| {
                        ctx.UpdateSubresource(&self.cb, 0, None, &c as *const _ as _, 0, 0);
                        pass(if c.src == c.dst { 2 } else { 1 }, from, &to.0, (0.0, 0.0), to.2);
                    };
                    let big = [doubled.0 as f32, doubled.1 as f32];
                    let up = if c.net == 1 {
                        net_out = self.net.as_mut().unwrap().run(&self.dev, &ctx, &self.cb, &a.1, src)?;
                        &net_out
                    } else {
                        step(Consts { dst: big, ..*c }, &a.1, &wide[0]);
                        &wide[0].1
                    };
                    // Sharpening at double size and then averaging down adds far less grain than at native size
                    step(Consts { src: big, dst: big, bright: 0.0, contrast: 1.0, gamma: 1.0, sat: 1.0, dither: 0, ..*c }, up, &wide[1]);
                    step(Consts { src: big, scaler: if src == dst { 3 } else { 2 }, ..*c }, &wide[1].1, b);
                    ctx.UpdateSubresource(&self.cb, 0, None, &Consts { sharp: 0.0, ..*c } as *const _ as _, 0, 0);
                    &b.1
                }
                Some(b) if c.net == 1 => {
                    net_out = self.net.as_mut().unwrap().run(&self.dev, &ctx, &self.cb, &a.1, src)?;
                    if dst == doubled { &net_out } else {
                        // The network only doubles: resize its result to the window
                        let c2 = Consts { src: [doubled.0 as f32, doubled.1 as f32], scaler: if dst.0 < doubled.0 { 2 } else { 0 }, ..*c };
                        ctx.UpdateSubresource(&self.cb, 0, None, &c2 as *const _ as _, 0, 0);
                        pass(1, &net_out, &b.0, (0.0, 0.0), dst);
                        &b.1
                    }
                }
                Some(b) => { pass(1, &a.1, &b.0, (0.0, 0.0), dst); &b.1 }
                None => &a.1,
            };
            stamp(2);
            ctx.ClearRenderTargetView(out, &[0.0, 0.0, 0.0, 1.0]);
            pass(2, last, out, at, dst);
            stamp(3);
            if let Some(o) = &self.overlay {
                ctx.OMSetBlendState(self.blend.as_ref(), None, u32::MAX);
                pass(3, &o.srv, out, (16.0, 16.0), o.size);
                ctx.OMSetBlendState(None, None, u32::MAX);
            }
            stamp(4);
            if time { ctx.End(&self.disjoint); }
        }
        self.pending = true;
        Ok(())
    }

    /// Draws the picture once more, without the overlay, and reads back its [b, g, r, a] pixels.
    pub fn picture(&mut self, input: &ID3D11ShaderResourceView, c: &Consts) -> Result<Vec<[u8; 4]>> {
        let (w, h) = (c.dst[0] as u32, c.dst[1] as u32);
        let mut d = D3D11_TEXTURE2D_DESC {
            Width: w, Height: h, MipLevels: 1, ArraySize: 1, Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32, ..Default::default()
        };
        unsafe {
            let (mut out, mut rtv, mut stage) = (None, None, None);
            self.dev.CreateTexture2D(&d, None, Some(&mut out))?;
            let out = out.unwrap();
            self.dev.CreateRenderTargetView(&out, None, Some(&mut rtv))?;
            (d.Usage, d.BindFlags, d.CPUAccessFlags) = (D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
            self.dev.CreateTexture2D(&d, None, Some(&mut stage))?;
            let stage = stage.unwrap();
            let overlay = self.overlay.take();
            let drawn = self.draw(input, c, &rtv.unwrap(), (0.0, 0.0));
            self.overlay = overlay;
            drawn?;
            self.ctx.CopyResource(&stage, &out);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&stage, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let mut px = Vec::with_capacity((w * h) as usize);
            for y in 0..h as usize {
                px.extend_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize) as *const [u8; 4], w as usize));
            }
            self.ctx.Unmap(&stage, 0);
            Ok(px)
        }
    }

    /// Collects the GPU time of an earlier frame if it is ready. Never waits.
    pub fn poll_timer(&mut self) {
        if !self.pending { return; }
        // This binding hides S_FALSE ("not ready"), so untouched zeros mean the same.
        let (mut d, mut t) = (D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default(), [0u64; 5]);
        let nf = D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32;
        unsafe {
            let _ = self.ctx.GetData(&self.disjoint, Some(&mut d as *mut _ as _), size_of_val(&d) as u32, nf);
            if d.Frequency == 0 { return; }
            for i in 0..5 { let _ = self.ctx.GetData(&self.stamps[i], Some(&mut t[i] as *mut _ as _), 8, nf); }
        }
        if !d.Disjoint.as_bool() && t.contains(&0) { return; }
        self.pending = false;
        if d.Disjoint.as_bool() { return; } // the clock changed mid-frame: unusable
        for i in 0..4 { self.gpu.0[i] += t[i + 1].saturating_sub(t[i]) as f64 * 1e3 / d.Frequency as f64; }
        self.gpu.1 += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Renders on the CPU rasterizer and reads back [b, g, r, a] pixels.
    fn render(s: &Settings, yuy2: &[u8], src: (u32, u32), dst: (u32, u32), original: bool) -> Vec<[u8; 4]> {
        let mut p = Pipeline::new(None, D3D_DRIVER_TYPE_WARP).unwrap();
        let (tex, srv) = p.source(src.0, src.1).unwrap();
        p.upload(&tex, yuy2, src.0).unwrap();
        p.picture(&srv, &Consts::new(s, true, false, src, dst, original)).unwrap()
    }
    fn near(a: [u8; 4], b: [u8; 4], tol: u8) -> bool { a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= tol) }

    #[test]
    fn flat_colour_survives_every_scaler_and_effect() {
        // BT.709 limited (63,102,240) is pure red
        let img: Vec<u8> = [63, 102, 63, 240].repeat(32 * 36);
        let mut s = Settings::default();
        s.sliders[SHARPEN] = 100;
        s.sliders[DEBAND] = 10;
        for dst in [(64, 36), (128, 72), (86, 48), (32, 18), (192, 108)] {
            for (upscaler, original, tol, native) in [(1, true, 2, true), (0, false, 2, true), (1, false, 2, false), (2, false, 6, false), (1, false, 2, true), (2, false, 6, true)] {
                (s.upscaler, s.native) = (upscaler, native);
                for px in render(&s, &img, (64, 36), dst, original) { assert!(near(px, [0, 0, 255, 255], tol), "{dst:?} {upscaler} {px:?}"); }
            }
        }
    }

    #[test]
    fn native_upscaling_is_as_crisp_with_less_grain() {
        // Left: grain on grey. Right: stripes 4 px wide.
        let y = |x: usize, y: usize| if x < 32 { 118 + ((x * 7 + y * 13) % 5) as u8 * 2 } else if x / 4 % 2 == 0 { 70 } else { 170 };
        let img: Vec<u8> = (0..36).flat_map(|r| (0..64).flat_map(move |x| [y(x, r), 128])).collect();
        let mut s = Settings { upscaler: 2, ..Default::default() };
        s.sliders[DEBAND] = 0;
        let mut look = |native| {
            s.native = native;
            let p = render(&s, &img, (64, 36), (64, 36), false);
            let spread = |r: std::ops::Range<usize>| { let v = r.map(|x| p[18 * 64 + x][1]); v.clone().max().unwrap() - v.min().unwrap() };
            (spread(6..26), spread(38..58))
        };
        let (now, native) = (look(false), look(true));
        assert!(native.0 < now.0 && native.1 as i32 > now.1 as i32 - 12, "grain, contrast: now {now:?} native {native:?}");
    }

    #[test]
    fn edge_stays_put_and_is_sharper_than_plain() {
        // Dark left half, light right half, doubled in size
        let line: Vec<u8> = (0..64).flat_map(|x| [if x < 32 { 60 } else { 180 }, 128]).collect();
        let img = line.repeat(36);
        let mut s = Settings::default();
        s.sliders[DEBAND] = 0;
        let row = |upscaler, original| -> Vec<u8> { render(&Settings { upscaler, ..s.clone() }, &img, (64, 36), (128, 72), original)[36 * 128..37 * 128].iter().map(|p| p[1]).collect() };
        let (orig, fsr, net) = (row(0, true), row(1, false), row(2, false));
        for r in [&orig, &fsr, &net] {
            assert!(r[20].abs_diff(51) <= 3 && r[108].abs_diff(191) <= 3, "{r:?}");
            assert!(r[61] < 121 && r[66] > 121, "edge moved: {r:?}");
        }
        let step = |r: &[u8]| r.windows(2).map(|w| w[1] as i32 - w[0] as i32).max().unwrap();
        println!("steepest step: plain {} fsr {} fsrcnnx {}", step(&orig), step(&fsr), step(&net));
        assert!(step(&fsr) >= step(&orig) && step(&net) >= step(&orig));
    }

    #[test]
    fn overlay_is_readable_and_only_covers_its_corner() {
        use crate::overlay::*;
        let (px, w, h) = paint(&[note("GPU"), cost("Upscale (FSR)", 1.5, 16.7), cost("Too slow", 20.0, 16.7)], 20);
        assert_eq!(px.len(), (w * h * 4) as usize);
        let has = |f: &dyn Fn(&[u8]) -> bool| px.chunks_exact(4).filter(|p| f(p)).count();
        assert!(has(&|p| p[0] > 200 && p[1] > 200 && p[2] > 200) > 100, "no white text");
        assert!(has(&|p| p[2] > 200 && p[1] < 100) > 100, "no red bar for a cost over one frame");
        assert!(has(&|p| p[3] == 185) > px.len() / 8, "panel is not translucent");
    }

    #[test]
    fn colour_edge_is_cleaner_than_plain_average() {
        // Dark blue | bright yellow, with the edge between an even and an odd pixel
        let (blue, yellow) = ([32u8, 240, 118], [219u8, 16, 138]);
        let at = |x: usize| if x < 33 { blue } else { yellow };
        let line: Vec<u8> = (0..32).flat_map(|i| [at(i * 2)[0], at(i * 2)[1], at(i * 2 + 1)[0], at(i * 2)[2]]).collect();
        let mut s = Settings::default();
        s.sliders[SHARPEN] = 0;
        s.sliders[DEBAND] = 0;
        // Pixel 33 is yellow, but has to borrow its colour from a blue and a yellow neighbour
        let err = |original| -> i32 {
            let px = render(&s, &line.repeat(36), (64, 36), (64, 36), original)[33];
            px.iter().zip([0, 255, 255, 255]).map(|(a, b): (&u8, i32)| (*a as i32 - b).abs()).sum()
        };
        assert!(err(false) * 3 < err(true), "guided {} plain {}", err(false), err(true));
    }

    #[test]
    fn deband_smooths_a_ramp_but_keeps_an_edge() {
        // Luma climbs one level every 16 px: visible bands. A 60-level edge sits at x=192.
        let line: Vec<u8> = (0..256).flat_map(|x| [30 + (x / 16) as u8 + if x >= 192 { 60 } else { 0 }, 128]).collect();
        let img = line.repeat(64);
        let run = |level| {
            let mut s = Settings::default();
            s.sliders[SHARPEN] = 0;
            s.sliders[DEBAND] = level;
            render(&s, &img, (256, 64), (256, 64), false)
        };
        // Mean error against the ideal ramp, averaged down each column
        let err = |px: &[[u8; 4]]| (32..160).map(|x| {
            let mean = (0..64).map(|y| px[y * 256 + x][1] as f64).sum::<f64>() / 64.0;
            (mean - (30.0 + (x as f64 - 7.5) / 16.0 - 16.0) * 255.0 / 219.0).abs()
        }).sum::<f64>() / 128.0;
        let (off, on) = (run(0), run(5));
        assert!(err(&on) < err(&off) * 0.7, "off {} on {}", err(&off), err(&on));
        assert!(on[32 * 256 + 192][1] - on[32 * 256 + 191][1] > 60);
    }

    /// cargo test bench -- --ignored --nocapture
    /// Back-to-back 1080p -> 1440p frames on every GPU, so clocks are up; prints the median.
    #[test]
    #[ignore]
    fn bench() {
        use windows::Win32::Graphics::Dxgi::*;
        let (src, dst) = ((1920, 1080), (2560, 1440));
        let mut n = 1u32;
        let img: Vec<u8> = (0..src.0 * src.1 * 2).map(|_| { n = n.wrapping_mul(1664525).wrapping_add(1013904223); 100 + (n >> 28) as u8 }).collect();
        let f: IDXGIFactory1 = unsafe { CreateDXGIFactory1().unwrap() };
        for a in (0..).map_while(|i| unsafe { f.EnumAdapters1(i).ok() }) {
            let d = unsafe { a.GetDesc1().unwrap() };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { continue; }
            println!("{}", String::from_utf16_lossy(&d.Description).trim_end_matches('\0'));
            let mut p = Pipeline::new(a.cast::<IDXGIAdapter>().ok().as_ref(), D3D_DRIVER_TYPE_UNKNOWN).unwrap();
            let (tex, srv) = p.source(src.0, src.1).unwrap();
            p.upload(&tex, &img, src.0).unwrap();
            let rtv = p.target(1, dst).unwrap().0;
            p.mid[1] = None; // keep it as the output only
            let t = std::time::Instant::now();
            p.net = Some(Net::new(&p.dev).unwrap());
            println!("  FSRCNNX shaders compiled in {:.0} ms", t.elapsed().as_secs_f64() * 1e3);
            for (name, upscaler, sharp, deband) in [("warm-up", 1, 50, 3), ("plain", 0, 0, 0), ("FSR", 1, 0, 0), ("FSRCNNX", 2, 0, 0), ("FSR+sharpen+deband", 1, 50, 3), ("FSRCNNX+sharpen+deband", 2, 50, 3)] {
                let mut s = Settings { upscaler, ..Default::default() };
                (s.sliders[SHARPEN], s.sliders[DEBAND]) = (sharp, deband);
                let c = Consts::new(&s, true, false, src, dst, false);
                let (t0, mut ms) = (std::time::Instant::now(), vec![]);
                while t0.elapsed().as_secs_f64() < 1.5 {
                    p.draw(&srv, &c, &rtv, (0.0, 0.0)).unwrap();
                    unsafe { p.ctx.Flush(); }
                    while p.pending { p.poll_timer(); }
                    ms.push(std::mem::take(&mut p.gpu).0.iter().sum::<f64>());
                }
                ms.sort_by(f64::total_cmp);
                println!("  {name:24} {:.2} ms", ms[ms.len() / 2]);
            }
        }
    }
}
