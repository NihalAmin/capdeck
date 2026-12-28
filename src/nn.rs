//! FSRCNNX x2 8-0-4-1, a small neural upscaler.
//! fsrcnnx.hlsl is Magpie's port, unmodified: https://github.com/Blinue/Magpie (GPLv3),
//! from https://github.com/igv/FSRCNN-TensorFlow. See THIRD-PARTY-NOTICES.md.
//! Its passes describe themselves in "//!" lines; this turns each into a plain compute shader.
use crate::render::compile;
use windows::{
    Win32::Graphics::{Direct3D11::*, Dxgi::Common::*},
    core::*,
};

const SOURCE: &str = include_str!("fsrcnnx.hlsl");
const NAMES: [&str; 8] = ["INPUT", "OUTPUT", "featureMap1", "featureMap2", "tex1", "tex2", "tex3", "tex4"];

/// What Magpie would normally put around a pass. `src` is the first field of the shared constants.
/// The network was made to run in half precision, which GPUs that support it do faster.
const PRELUDE: &str = "
#define MF min16float
#define MF2 min16float2
#define MF3 min16float3
#define MF4 min16float4
#define MF2x3 min16float2x3
#define MF3x3 min16float3x3
#define MF4x4 min16float4x4
cbuffer C : register(b0) { float2 src; };
SamplerState sam : register(s0);
SamplerState sam1 : register(s1);
uint2 GetInputSize() { return uint2(src); }
float2 GetInputPt() { return 1 / src; }
uint2 GetOutputSize() { return uint2(src) * 2; }
float2 GetOutputPt() { return 0.5 / src; }
uint2 Rmp8x8(uint a) { return uint2(a % 8, a / 8); }
min16float4 MulAdd(min16float4 x, min16float4x4 y, min16float4 a) { return mul(x, y) + a; }
";

struct Pass { cs: ID3D11ComputeShader, block: (u32, u32), reads: Vec<usize>, writes: Vec<usize> }

/// One "//!PASS" section -> (HLSL, block size, input textures, output textures)
fn translate(n: usize, body: &str) -> (String, (u32, u32), Vec<usize>, Vec<usize>) {
    let tag = |t: &str| body.lines().find_map(|l| l.strip_prefix("//!")?.strip_prefix(t)?.strip_prefix(' ')).unwrap_or("");
    let nums = |t: &str| tag(t).split(',').map(|v| v.trim().parse().unwrap()).collect::<Vec<u32>>();
    let texs = |t: &str| tag(t).split(',').map(|v| NAMES.iter().position(|n| *n == v.trim()).unwrap()).collect::<Vec<_>>();
    let (b, threads, reads, writes) = (nums("BLOCK_SIZE"), nums("NUM_THREADS")[0], texs("IN"), texs("OUT"));
    let (bw, bh) = (b[0], *b.last().unwrap());
    let mut s = format!("{PRELUDE}#define MP_BLOCK_WIDTH {bw}\n#define MP_BLOCK_HEIGHT {bh}\n#define MP_NUM_THREADS_X {threads}\n");
    for (i, t) in reads.iter().enumerate() { s += &format!("Texture2D {} : register(t{i});\n", NAMES[*t]); }
    for (i, t) in writes.iter().enumerate() { s += &format!("RWTexture2D<float4> {} : register(u{i});\n", NAMES[*t]); }
    s += body;
    s += &format!("\n[numthreads({threads}, 1, 1)] void main(uint3 t : SV_GroupThreadID, uint3 g : SV_GroupID) {{ Pass{n}(g.xy * uint2({bw}, {bh}), t); }}\n");
    (s, (bw, bh), reads, writes)
}

type Tex = (ID3D11ShaderResourceView, ID3D11UnorderedAccessView);

pub struct Net { passes: Vec<Pass>, samplers: [Option<ID3D11SamplerState>; 2], tex: Vec<Tex>, size: (u32, u32) }

impl Net {
    pub fn new(dev: &ID3D11Device) -> Result<Self> {
        let mut passes = vec![];
        for (i, body) in SOURCE.split("//!PASS ").skip(1).enumerate() {
            let body = body.split_once('\n').unwrap().1; // drop the pass number
            let (hlsl, block, reads, writes) = translate(i + 1, body);
            let mut cs = None;
            unsafe { dev.CreateComputeShader(&compile(&hlsl, s!("main"), s!("cs_5_0"))?, None, Some(&mut cs))?; }
            passes.push(Pass { cs: cs.unwrap(), block, reads, writes });
        }
        let mut samplers = [None, None];
        for (s, f) in samplers.iter_mut().zip([D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_FILTER_MIN_MAG_MIP_LINEAR]) {
            unsafe {
                dev.CreateSamplerState(&D3D11_SAMPLER_DESC {
                    Filter: f, AddressU: D3D11_TEXTURE_ADDRESS_CLAMP, AddressV: D3D11_TEXTURE_ADDRESS_CLAMP, AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    ComparisonFunc: D3D11_COMPARISON_NEVER, MaxLOD: f32::MAX, ..Default::default()
                }, Some(s))?;
            }
        }
        Ok(Net { passes, samplers, tex: vec![], size: (0, 0) })
    }

    /// Doubles `input` (RGB, `size` pixels). `cb` must start with that size.
    pub fn run(&mut self, dev: &ID3D11Device, ctx: &ID3D11DeviceContext, cb: &ID3D11Buffer, input: &ID3D11ShaderResourceView, size: (u32, u32)) -> Result<ID3D11ShaderResourceView> {
        if self.size != size {
            self.tex.clear();
            for i in 1..NAMES.len() {
                let (k, format) = if i == 1 { (2, DXGI_FORMAT_R10G10B10A2_UNORM) } else { (1, DXGI_FORMAT_R16G16B16A16_FLOAT) };
                let (mut t, mut srv, mut uav) = (None, None, None);
                unsafe {
                    dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                        Width: size.0 * k, Height: size.1 * k, MipLevels: 1, ArraySize: 1, Format: format,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        BindFlags: (D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_UNORDERED_ACCESS).0 as u32, ..Default::default()
                    }, None, Some(&mut t))?;
                    let t = t.unwrap();
                    dev.CreateShaderResourceView(&t, None, Some(&mut srv))?;
                    dev.CreateUnorderedAccessView(&t, None, Some(&mut uav))?;
                }
                self.tex.push((srv.unwrap(), uav.unwrap()));
            }
            self.size = size;
        }
        unsafe {
            ctx.OMSetRenderTargets(None, None); // `input` was just drawn to
            ctx.CSSetSamplers(0, Some(&self.samplers));
            ctx.CSSetConstantBuffers(0, Some(&[Some(cb.clone())]));
            for p in &self.passes {
                let srvs: Vec<_> = p.reads.iter().map(|&i| Some(if i == 0 { input.clone() } else { self.tex[i - 1].0.clone() })).collect();
                let uavs: Vec<_> = p.writes.iter().map(|&i| Some(self.tex[i - 1].1.clone())).collect();
                let none = [const { None::<ID3D11UnorderedAccessView> }; 2];
                ctx.CSSetShaderResources(0, Some(&srvs));
                ctx.CSSetUnorderedAccessViews(0, uavs.len() as u32, Some(uavs.as_ptr()), None);
                ctx.CSSetShader(&p.cs, None);
                let k = if p.writes[0] == 1 { 2 } else { 1 };
                ctx.Dispatch((size.0 * k).div_ceil(p.block.0), (size.1 * k).div_ceil(p.block.1), 1);
                // Unbind, or D3D refuses to read these textures in the next pass
                ctx.CSSetUnorderedAccessViews(0, 2, Some(none.as_ptr()), None);
            }
            ctx.CSSetShaderResources(0, Some(&[const { None }; 4]));
        }
        Ok(self.tex[0].0.clone())
    }
}
