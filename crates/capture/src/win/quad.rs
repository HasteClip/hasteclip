//! Drawing one texture onto another with the GPU: a rectangle of it, placed
//! anywhere, optionally blended over what's there. For the game capture
//! hook's pictures (any format, upside down from OpenGL), a duplicated
//! display's (turned upright, an HDR one brought to SDR), each shrunk to fit
//! when it's too big for where it goes, as Windows' capture's are too, and
//! the cursor drawn over them.

use anyhow::{Context, Result};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, D3D11_SRV_DIMENSION_TEXTURE2D, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{PCSTR, s};

use super::d3d::Gpu;

const SHADER: &str = r"
cbuffer Place : register(b0) { float4 rect; float4 uv_rect; float4 turn; };
Texture2D image : register(t0);
Texture2D other : register(t1);
cbuffer Block : register(b1) { float4 area; float4 flags; };
SamplerState linear_clamp : register(s0);
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    float2 corner = float2(id & 1, id >> 1);
    // The source's corner at this one, turned clockwise a quarter at a time.
    float2 c = corner;
    [unroll] for (int i = 0; i < 3; i++) { if (i < (int)turn.x) c = float2(c.y, 1 - c.x); }
    V o;
    o.pos = float4(lerp(rect.x, rect.z, corner.x), lerp(rect.y, rect.w, corner.y), 0, 1);
    o.uv = float2(lerp(uv_rect.x, uv_rect.z, c.x), lerp(uv_rect.y, uv_rect.w, c.y));
    return o;
}
float4 ps(V i) : SV_Target { return image.Sample(linear_clamp, i.uv); }
// Whether the two pictures differ, in each block of `area.z` texels square
// (within `area.xy`, the valid part): 1/255 or more if any texel's colour does.
float4 ps_diff(V i) : SV_Target {
    int2 origin = int2(i.pos.xy) * (int)area.z;
    float most = 0;
    [loop] for (int y = 0; y < (int)area.z; y++) {
        [loop] for (int x = 0; x < (int)area.z; x++) {
            int2 at = origin + int2(x, y);
            if (at.x < (int)area.x && at.y < (int)area.y) {
                float4 a = image.Load(int3(at, 0));
                float4 b = other.Load(int3(at, 0));
                float3 d = abs(a.rgb - b.rgb);
                if (flags.x > 0.5) d = max(d, abs(a.a - b.a));
                most = max(most, max(d.r, max(d.g, d.b)));
            }
        }
    }
    return float4(most, most, most, 1);
}
// A picture's signature: in each block of `area.z` texels square (within
// `area.xy`), sums of one texel in `area.w`, on a slant across the picture
// (where x + 3y is a multiple of it: every row and every column has some, so
// a thin line is never between them), plain and weighted by where in the
// block it is, so that anything moving or changing within a block changes them.
float4 ps_signature(V i) : SV_Target {
    int2 origin = int2(i.pos.xy) * (int)area.z;
    int every = (int)area.w;
    float4 sum = 0;
    [loop] for (int y = 0; y < (int)area.z; y++) {
        [loop] for (int x = (every - (origin.x + 3 * (origin.y + y)) % every) % every; x < (int)area.z; x += every) {
            int2 at = origin + int2(x, y);
            if (at.x < (int)area.x && at.y < (int)area.y) {
                float4 a = image.Load(int3(at, 0));
                float3 c = a.rgb * 255;
                float v = c.r + 3 * c.g + 7 * c.b;
                if (flags.x > 0.5) v += 11 * a.a * 255;
                sum += float4(v, v * (x + 1), v * (y + 1), v * ((x * 7 + y * 3) % 16 + 1));
            }
        }
    }
    return sum;
}
// Passes (draws) only where two signatures differ: counted by an occlusion
// predicate that says whether the picture changed.
float4 ps_changed(V i) : SV_Target {
    int3 at = int3(i.pos.xy, 0);
    if (all(image.Load(at) == other.Load(at))) discard;
    return 1;
}
float4 ps_opaque(V i) : SV_Target { return float4(image.Sample(linear_clamp, i.uv).rgb, 1); }
// sRGB colour to light (what a screen gives off, which adds up linearly), and back.
float3 to_light(float3 c) { return c <= 0.04045 ? c / 12.92 : pow((c + 0.055) / 1.055, 2.4); }
float3 from_light(float3 c) { c = saturate(c); return c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055; }
float4 ps_to_light(V i) : SV_Target { return float4(to_light(image.Sample(linear_clamp, i.uv).rgb), 1); }
// Premultiplied light with its coverage in alpha, for transparent sources:
// rgb is multiplied by alpha so transparent pixels add no light, and alpha
// averages by coverage. `turn.w` says the source's colours are premultiplied
// already (as OBS Game Capture's Premultiplied Alpha setting does).
float4 ps_to_light_alpha(V i) : SV_Target {
    float4 c = image.Sample(linear_clamp, i.uv);
    float a = saturate(c.a);
    float3 rgb = c.rgb;
    if (turn.w > 0.5 && a > 0.00001) rgb /= a;
    return float4(to_light(saturate(rgb)) * a, a);
}
// Sampled through an sRGB view, so the graphics card turns sRGB into light
// itself; scaled by its weight `turn.z` for ONE + INV_SRC_ALPHA mixing.
float4 ps_linear_mix(V i) : SV_Target {
    float3 c = image.Sample(linear_clamp, i.uv).rgb;
    return float4(c * turn.z, turn.z);
}
// Reads the sRGB picture once and mixes it into two open frame averages at
// once, by `turn.z` and `turn.w` (soft blending).
struct DualOut { float4 t0 : SV_Target0; float4 t1 : SV_Target1; };
DualOut ps_linear_mix_dual(V i) {
    float3 c = image.Sample(linear_clamp, i.uv).rgb;
    DualOut o;
    o.t0 = float4(c * turn.z, turn.z);
    o.t1 = float4(c * turn.w, turn.w);
    return o;
}
float4 ps_from_light(V i) : SV_Target { return float4(from_light(image.Sample(linear_clamp, i.uv).rgb), 1); }
float4 ps_from_light_alpha(V i) : SV_Target {
    float4 c = image.Sample(linear_clamp, i.uv);
    float a = saturate(c.a);
    float3 straight = a > 0.00001 ? c.rgb / a : 0.0;
    return float4(from_light(straight), a);
}
// A single transparent picture scaled as it is (straight alpha out), with
// `turn.w` saying its colours are premultiplied already.
float4 ps_srgb_alpha(V i) : SV_Target {
    float4 c = image.Sample(linear_clamp, i.uv);
    if (turn.w > 0.5 && c.a > 0.00001) c.rgb /= c.a;
    return saturate(c);
}
// An HDR desktop's light (scRGB: 1 is 80 nits), `turn.y` of it, back as sRGB:
// with `turn.y` 80 over the SDR white level, SDR white comes out white.
float4 ps_from_hdr(V i) : SV_Target { return float4(from_light(image.Sample(linear_clamp, i.uv).rgb * turn.y), 1); }
";

/// Which pixel shader a draw uses.
#[derive(Clone, Copy, PartialEq)]
enum Shader {
    /// As it is, blended by its alpha.
    Plain,
    /// As it is, replacing what's there (alpha kept).
    Copy,
    /// As it is, replacing what's there, opaque.
    Opaque,
    /// Turned into light (from sRGB), replacing or mixed by a weight.
    ToLight,
    /// Premultiplied light with alpha, for transparent sources.
    ToLightAlpha(bool),
    /// Sampled through an sRGB view so the graphics card turns it into light
    /// itself, mixed by a premultiplied weight.
    LinearMix(f32),
    /// Turned from light back into sRGB, replacing.
    FromLight,
    /// Premultiplied light back to straight sRGB with alpha.
    FromLightAlpha,
    /// A transparent sRGB picture scaled as it is (straight alpha out).
    SrgbAlpha(bool),
    /// Scaled light (an HDR desktop's) turned into sRGB, replacing.
    FromHdr(f32),
}

/// The shaders and states for drawing textured rectangles.
pub(crate) struct Quad {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    ps_opaque: ID3D11PixelShader,
    ps_diff: ID3D11PixelShader,
    ps_signature: ID3D11PixelShader,
    ps_changed: ID3D11PixelShader,
    ps_to_light: ID3D11PixelShader,
    ps_to_light_alpha: ID3D11PixelShader,
    ps_linear_mix: ID3D11PixelShader,
    ps_linear_mix_dual: ID3D11PixelShader,
    ps_from_light: ID3D11PixelShader,
    ps_from_light_alpha: ID3D11PixelShader,
    ps_srgb_alpha: ID3D11PixelShader,
    ps_from_hdr: ID3D11PixelShader,
    block: ID3D11Buffer,
    rasterizer: ID3D11RasterizerState,
    blend: ID3D11BlendState,
    /// Mixes by a constant (the blend factor) instead of the picture's alpha.
    mix: ID3D11BlendState,
    /// Mixes all four channels (premultiplied light and alpha) by a weight.
    alpha_mix: ID3D11BlendState,
    /// Mixes by per-target premultiplied weight (`rgb * w`, `a = w` -> `ONE + INV_SRC_ALPHA`).
    premul_mix: ID3D11BlendState,
    sampler: ID3D11SamplerState,
    place: ID3D11Buffer,
}
unsafe impl Send for Quad {}

fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let result = unsafe { D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), s!("quad"), None, None, entry, target, 0, 0, &mut code, Some(&mut errors)) };
    if let Err(e) = result {
        let msg = errors.map(|b: ID3DBlob| String::from_utf8_lossy(bytes(&b)).into_owned()).unwrap_or_default();
        anyhow::bail!("shader: {e} {msg}");
    }
    code.context("no shader code")
}

fn bytes(blob: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// Where a texture goes and which part of it, in pixels.
pub(crate) struct Placement {
    /// In the target: left, top, right, bottom.
    pub dest: [f32; 4],
    /// Of the source, as fractions of it (0–1): left, top, right, bottom.
    /// Top and bottom swapped turns it upside down.
    pub uv: [f32; 4],
    /// Only this part of the target is drawn on.
    pub clip: RECT,
    /// Quarter turns clockwise of the source within `dest` (0–3): `uv` is
    /// of the source as it is, before it's turned.
    pub turns: u32,
}

impl Quad {
    pub(crate) fn new(gpu: &Gpu) -> Result<Self> {
        let dev = &gpu.device;
        let vs_code = compile(s!("vs"), s!("vs_4_0"))?;
        let ps_code = compile(s!("ps"), s!("ps_4_0"))?;
        let ps_opaque_code = compile(s!("ps_opaque"), s!("ps_4_0"))?;
        let ps_diff_code = compile(s!("ps_diff"), s!("ps_4_0"))?;
        let ps_signature_code = compile(s!("ps_signature"), s!("ps_4_0"))?;
        let ps_changed_code = compile(s!("ps_changed"), s!("ps_4_0"))?;
        let ps_to_light_code = compile(s!("ps_to_light"), s!("ps_4_0"))?;
        let ps_to_light_alpha_code = compile(s!("ps_to_light_alpha"), s!("ps_4_0"))?;
        let ps_linear_mix_code = compile(s!("ps_linear_mix"), s!("ps_4_0"))?;
        let ps_linear_mix_dual_code = compile(s!("ps_linear_mix_dual"), s!("ps_4_0"))?;
        let ps_from_light_code = compile(s!("ps_from_light"), s!("ps_4_0"))?;
        let ps_from_light_alpha_code = compile(s!("ps_from_light_alpha"), s!("ps_4_0"))?;
        let ps_srgb_alpha_code = compile(s!("ps_srgb_alpha"), s!("ps_4_0"))?;
        let ps_from_hdr_code = compile(s!("ps_from_hdr"), s!("ps_4_0"))?;
        unsafe {
            let mut vs = None;
            dev.CreateVertexShader(bytes(&vs_code), None, Some(&mut vs))?;
            let mut ps = None;
            dev.CreatePixelShader(bytes(&ps_code), None, Some(&mut ps))?;
            let mut ps_opaque = None;
            dev.CreatePixelShader(bytes(&ps_opaque_code), None, Some(&mut ps_opaque))?;
            let mut ps_diff = None;
            dev.CreatePixelShader(bytes(&ps_diff_code), None, Some(&mut ps_diff))?;
            let mut ps_signature = None;
            dev.CreatePixelShader(bytes(&ps_signature_code), None, Some(&mut ps_signature))?;
            let mut ps_changed = None;
            dev.CreatePixelShader(bytes(&ps_changed_code), None, Some(&mut ps_changed))?;
            let mut ps_to_light = None;
            dev.CreatePixelShader(bytes(&ps_to_light_code), None, Some(&mut ps_to_light))?;
            let mut ps_to_light_alpha = None;
            dev.CreatePixelShader(bytes(&ps_to_light_alpha_code), None, Some(&mut ps_to_light_alpha))?;
            let mut ps_linear_mix = None;
            dev.CreatePixelShader(bytes(&ps_linear_mix_code), None, Some(&mut ps_linear_mix))?;
            let mut ps_linear_mix_dual = None;
            dev.CreatePixelShader(bytes(&ps_linear_mix_dual_code), None, Some(&mut ps_linear_mix_dual))?;
            let mut ps_from_light = None;
            dev.CreatePixelShader(bytes(&ps_from_light_code), None, Some(&mut ps_from_light))?;
            let mut ps_from_light_alpha = None;
            dev.CreatePixelShader(bytes(&ps_from_light_alpha_code), None, Some(&mut ps_from_light_alpha))?;
            let mut ps_srgb_alpha = None;
            dev.CreatePixelShader(bytes(&ps_srgb_alpha_code), None, Some(&mut ps_srgb_alpha))?;
            let mut ps_from_hdr = None;
            dev.CreatePixelShader(bytes(&ps_from_hdr_code), None, Some(&mut ps_from_hdr))?;
            let block_desc = D3D11_BUFFER_DESC { ByteWidth: 32, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut block = None;
            dev.CreateBuffer(&block_desc, None, Some(&mut block))?;
            let rs_desc = D3D11_RASTERIZER_DESC {
                FillMode: D3D11_FILL_SOLID,
                CullMode: D3D11_CULL_NONE,
                ScissorEnable: true.into(),
                DepthClipEnable: true.into(),
                ..Default::default()
            };
            let mut rasterizer = None;
            dev.CreateRasterizerState(&rs_desc, Some(&mut rasterizer))?;
            // Straight alpha over the picture; the picture stays opaque.
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ZERO,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            dev.CreateBlendState(&blend_desc, Some(&mut blend))?;
            blend_desc.RenderTarget[0].SrcBlend = D3D11_BLEND_BLEND_FACTOR;
            blend_desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_BLEND_FACTOR;
            let mut mix = None;
            dev.CreateBlendState(&blend_desc, Some(&mut mix))?;
            blend_desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_BLEND_FACTOR;
            blend_desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_BLEND_FACTOR;
            let mut alpha_mix = None;
            dev.CreateBlendState(&blend_desc, Some(&mut alpha_mix))?;
            // Per-target premultiplied weight mix: the shader outputs `(c * w, w)`
            // for each target, and the graphics card computes `c * w + dest * (1 - w)`.
            let mut premul_desc = D3D11_BLEND_DESC::default();
            premul_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ZERO,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut premul_mix = None;
            dev.CreateBlendState(&premul_desc, Some(&mut premul_mix))?;
            let sampler_desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            dev.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            let buffer_desc = D3D11_BUFFER_DESC { ByteWidth: 48, Usage: D3D11_USAGE_DEFAULT, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
            let mut place = None;
            dev.CreateBuffer(&buffer_desc, None, Some(&mut place))?;
            Ok(Self {
                vs: vs.context("no vertex shader")?,
                ps: ps.context("no pixel shader")?,
                ps_opaque: ps_opaque.context("no pixel shader")?,
                ps_diff: ps_diff.context("no pixel shader")?,
                ps_signature: ps_signature.context("no pixel shader")?,
                ps_changed: ps_changed.context("no pixel shader")?,
                ps_to_light: ps_to_light.context("no pixel shader")?,
                ps_to_light_alpha: ps_to_light_alpha.context("no pixel shader")?,
                ps_linear_mix: ps_linear_mix.context("no pixel shader")?,
                ps_linear_mix_dual: ps_linear_mix_dual.context("no pixel shader")?,
                ps_from_light: ps_from_light.context("no pixel shader")?,
                ps_from_light_alpha: ps_from_light_alpha.context("no pixel shader")?,
                ps_srgb_alpha: ps_srgb_alpha.context("no pixel shader")?,
                ps_from_hdr: ps_from_hdr.context("no pixel shader")?,
                block: block.context("no constant buffer")?,
                rasterizer: rasterizer.context("no rasterizer state")?,
                blend: blend.context("no blend state")?,
                mix: mix.context("no blend state")?,
                alpha_mix: alpha_mix.context("no blend state")?,
                premul_mix: premul_mix.context("no blend state")?,
                sampler: sampler.context("no sampler")?,
                place: place.context("no constant buffer")?,
            })
        }
    }

    /// Draw `source` into `target` (`size` pixels) where `at` says: blended
    /// by its alpha, or (`opaque`) replacing what's there.
    pub(crate) fn draw(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, at: &Placement, opaque: bool) {
        self.run(gpu, target, size, source, at, if opaque { Shader::Opaque } else { Shader::Plain }, None);
    }

    /// Replace `target` with `source` where `at` says, keeping `source`'s
    /// alpha if `preserve_alpha`, else making it opaque.
    pub(crate) fn replace(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, at: &Placement, preserve_alpha: bool) {
        self.run(gpu, target, size, source, at, if preserve_alpha { Shader::Copy } else { Shader::Opaque }, None);
    }

    /// Draw all of `source` (sRGB) over `target` (a float texture, in light),
    /// as light, `weight` of it and the rest what's there: with weights 1,
    /// 1/2, 1/3 … the target is the average of the pictures' light, which is
    /// what a screen showing them in turn gives off. Both are `size`, and
    /// only `area` of it from the top left corner is drawn (a window's
    /// picture, in a texture with room for a display's).
    pub(crate) fn average_light(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, weight: f32, area: (u32, u32)) {
        self.run(gpu, target, size, source, &whole(size, area), Shader::ToLight, Some(weight));
    }

    /// Mix `src_area` of an sRGB view `source` (of texture size `src_size`)
    /// into `dst_area` of `target` (of texture size `dst_size`), letting the
    /// graphics card turn sRGB into light on sampling and shrinking if needed.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn average_light_srgb(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        dst_area: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: (u32, u32),
        weight: f32,
    ) {
        let at = scaled(dst_area, src_size, src_area);
        self.run(gpu, target, dst_size, source, &at, Shader::LinearMix(weight), Some(weight));
    }

    /// Mix `src_area` of `source` (a plain view, sRGB values) into `dst_area`
    /// of `target` (a float texture of premultiplied light and alpha), with
    /// alpha preserved. `premultiplied` says the source's colours are
    /// premultiplied already.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn average_light_alpha(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        dst_area: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: (u32, u32),
        weight: f32,
        premultiplied: bool,
    ) {
        let at = scaled(dst_area, src_size, src_area);
        self.run(gpu, target, dst_size, source, &at, Shader::ToLightAlpha(premultiplied), Some(weight));
    }

    /// Reads `src_area` of an sRGB view `source` once and mixes it into both
    /// `target0` (weight `w0`) and `target1` (weight `w1`) in a single draw
    /// (for soft blending's two open frames).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn average_light_srgb_dual(
        &self,
        gpu: &Gpu,
        target0: &ID3D11RenderTargetView,
        target1: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        dst_area: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: (u32, u32),
        w0: f32,
        w1: f32,
    ) {
        let at = scaled(dst_area, src_size, src_area);
        let (w, h) = (dst_size.0 as f32, dst_size.1 as f32);
        let [l, t, r, b] = at.dest;
        let place = [l / w * 2.0 - 1.0, 1.0 - t / h * 2.0, r / w * 2.0 - 1.0, 1.0 - b / h * 2.0, at.uv[0], at.uv[1], at.uv[2], at.uv[3], 0.0, 1.0, w0, w1];
        let _lock = gpu.exclusive();
        let ctx = &gpu.context;
        unsafe {
            ctx.UpdateSubresource(&self.place, 0, None, place.as_ptr().cast(), 0, 0);
            ctx.RSSetState(&self.rasterizer);
            ctx.RSSetScissorRects(Some(&[at.clip]));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.OMSetRenderTargets(Some(&[Some(target0.clone()), Some(target1.clone())]), None);
            ctx.OMSetBlendState(Some(&self.premul_mix), None, 0xffff_ffff);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
            ctx.PSSetShader(&self.ps_linear_mix_dual, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(source.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.Draw(4, 0);
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
    }

    /// Draw `source`, an HDR desktop's light (scRGB), where `at` says, as
    /// sRGB: `scale` of its light (80 nits over the SDR white level puts SDR
    /// white at white; brighter than that is clipped).
    pub(crate) fn draw_hdr(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, at: &Placement, scale: f32) {
        self.run(gpu, target, size, source, at, Shader::FromHdr(scale), None);
    }

    /// Draw all of `source` (light) into `target`, back as sRGB: both
    /// `size`, only `area` of it drawn (as `average_light`).
    pub(crate) fn from_light(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, area: (u32, u32)) {
        self.run(gpu, target, size, source, &whole(size, area), Shader::FromLight, None);
    }

    /// Draw `area` of `source` (light, in a texture of `src_size`) into the
    /// top-left `area` of `target` (of `dst_size`), back as sRGB.
    pub(crate) fn to_srgb_into(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        area: (u32, u32),
    ) {
        self.run(gpu, target, dst_size, source, &scaled(area, src_size, area), Shader::FromLight, None);
    }

    /// Draw `source` (premultiplied light and alpha in a float texture) back
    /// as straight sRGB with alpha.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn to_srgb_alpha_into(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        area: (u32, u32),
    ) {
        self.run(gpu, target, dst_size, source, &scaled(area, src_size, area), Shader::FromLightAlpha, None);
    }

    /// Draw `src_area` of an sRGB view `source` (of a texture of `src_size`)
    /// shrunk into the top-left `dst_area` of `target` (of `dst_size`), the
    /// way a blended frame is: the graphics card turns it into light as it
    /// samples, it's filtered as light and turned back into sRGB. A frame of
    /// one picture then matches the blended ones beside it.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn to_srgb_scaled(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        dst_area: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: (u32, u32),
    ) {
        self.run(gpu, target, dst_size, source, &scaled(dst_area, src_size, src_area), Shader::FromLight, None);
    }

    /// As [`Self::to_srgb_scaled`] for a transparent picture (a plain view,
    /// straight or premultiplied), keeping its alpha straight.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn to_srgb_scaled_alpha(
        &self,
        gpu: &Gpu,
        target: &ID3D11RenderTargetView,
        dst_size: (u32, u32),
        dst_area: (u32, u32),
        source: &ID3D11ShaderResourceView,
        src_size: (u32, u32),
        src_area: (u32, u32),
        premultiplied: bool,
    ) {
        self.run(gpu, target, dst_size, source, &scaled(dst_area, src_size, src_area), Shader::SrgbAlpha(premultiplied), None);
    }

    /// Whether `now` and `before` (both `size` valid, as big as their
    /// textures) differ: drawn into `target` (`out` pixels), each pixel the
    /// largest colour difference in a block of them, nonzero where they do.
    /// With `alpha`, alpha differences count too.
    pub(crate) fn difference(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, out: (u32, u32), now: &ID3D11ShaderResourceView, before: &ID3D11ShaderResourceView, size: (u32, u32), alpha: bool) {
        let block = size.0.div_ceil(out.0).max(size.1.div_ceil(out.1)).max(1);
        self.blocks(gpu, target, out, &self.ps_diff, now, Some(before), [size.0 as f32, size.1 as f32, block as f32, 0.0], alpha);
    }

    /// `source`'s signature (`size` of it valid) into `target` (`out` pixels,
    /// a float texture): see `ps_signature`. Reads one texel in `every`. With
    /// `alpha`, alpha changes show too.
    pub(crate) fn signature(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, out: (u32, u32), source: &ID3D11ShaderResourceView, size: (u32, u32), every: u32, alpha: bool) {
        let block = size.0.div_ceil(out.0).max(size.1.div_ceil(out.1)).max(1);
        self.blocks(gpu, target, out, &self.ps_signature, source, None, [size.0 as f32, size.1 as f32, block as f32, every.max(1) as f32], alpha);
    }

    /// Draws into `target` (`out` pixels, its contents of no use) only where
    /// signatures `now` and `before` differ: inside an occlusion predicate,
    /// that says whether they do.
    pub(crate) fn changed(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, out: (u32, u32), now: &ID3D11ShaderResourceView, before: &ID3D11ShaderResourceView) {
        self.blocks(gpu, target, out, &self.ps_changed, now, Some(before), [out.0 as f32, out.1 as f32, 1.0, 0.0], false);
    }

    /// One pixel shader over all of `target` (`out` pixels), reading `image`
    /// (and `other`), with `area` in its constant buffer.
    #[allow(clippy::too_many_arguments)]
    fn blocks(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, out: (u32, u32), ps: &ID3D11PixelShader, image: &ID3D11ShaderResourceView, other: Option<&ID3D11ShaderResourceView>, area: [f32; 4], alpha: bool) {
        let place = [-1.0f32, 1.0, 1.0, -1.0, 0.0, 0.0, 1.0, 1.0, 0.0, 0.0, 0.0, 0.0];
        let block = [area[0], area[1], area[2], area[3], if alpha { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0];
        let _lock = gpu.exclusive();
        let ctx = &gpu.context;
        unsafe {
            ctx.UpdateSubresource(&self.place, 0, None, place.as_ptr().cast(), 0, 0);
            ctx.UpdateSubresource(&self.block, 0, None, block.as_ptr().cast(), 0, 0);
            ctx.RSSetState(&self.rasterizer);
            ctx.RSSetScissorRects(Some(&[RECT { left: 0, top: 0, right: out.0 as i32, bottom: out.1 as i32 }]));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: out.0 as f32, Height: out.1 as f32, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            ctx.OMSetBlendState(None, None, 0xffff_ffff);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
            ctx.PSSetShader(ps, None);
            ctx.PSSetConstantBuffers(1, Some(&[Some(self.block.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(image.clone()), other.cloned()]));
            ctx.Draw(4, 0);
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None, None]));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run(&self, gpu: &Gpu, target: &ID3D11RenderTargetView, size: (u32, u32), source: &ID3D11ShaderResourceView, at: &Placement, shader: Shader, weight: Option<f32>) {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let [l, t, r, b] = at.dest;
        let scale = if let Shader::FromHdr(s) = shader { s } else { 1.0 };
        let w0 = if let Shader::LinearMix(w) = shader { w } else { 1.0 };
        let flag = match shader {
            Shader::ToLightAlpha(p) | Shader::SrgbAlpha(p) => if p { 1.0 } else { 0.0 },
            _ => 0.0,
        };
        let place = [l / w * 2.0 - 1.0, 1.0 - t / h * 2.0, r / w * 2.0 - 1.0, 1.0 - b / h * 2.0, at.uv[0], at.uv[1], at.uv[2], at.uv[3], (at.turns % 4) as f32, scale, w0, flag];
        let _lock = gpu.exclusive();
        let ctx = &gpu.context;
        unsafe {
            ctx.UpdateSubresource(&self.place, 0, None, place.as_ptr().cast(), 0, 0);
            ctx.RSSetState(&self.rasterizer);
            ctx.RSSetScissorRects(Some(&[at.clip]));
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: w, Height: h, MinDepth: 0.0, MaxDepth: 1.0 }]));
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            match shader {
                Shader::LinearMix(w) if w < 1.0 => ctx.OMSetBlendState(Some(&self.premul_mix), None, 0xffff_ffff),
                Shader::LinearMix(_) => ctx.OMSetBlendState(None, None, 0xffff_ffff),
                Shader::ToLightAlpha(_) => match weight {
                    Some(w) if w < 1.0 => ctx.OMSetBlendState(Some(&self.alpha_mix), Some(&[w; 4]), 0xffff_ffff),
                    _ => ctx.OMSetBlendState(None, None, 0xffff_ffff),
                },
                _ => match weight {
                    Some(w) if w < 1.0 => ctx.OMSetBlendState(Some(&self.mix), Some(&[w; 4]), 0xffff_ffff),
                    _ => ctx.OMSetBlendState(if shader == Shader::Plain { Some(&self.blend) } else { None }, None, 0xffff_ffff),
                },
            }
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            ctx.VSSetShader(&self.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
            let ps = match shader {
                Shader::Plain | Shader::Copy => &self.ps,
                Shader::Opaque => &self.ps_opaque,
                Shader::ToLight => &self.ps_to_light,
                Shader::ToLightAlpha(_) => &self.ps_to_light_alpha,
                Shader::LinearMix(_) => &self.ps_linear_mix,
                Shader::FromLight => &self.ps_from_light,
                Shader::FromLightAlpha => &self.ps_from_light_alpha,
                Shader::SrgbAlpha(_) => &self.ps_srgb_alpha,
                Shader::FromHdr(_) => &self.ps_from_hdr,
            };
            ctx.PSSetShader(ps, None);
            // The HDR scale is read there (`turn.y`).
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.place.clone())]));
            ctx.PSSetShaderResources(0, Some(&[Some(source.clone())]));
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.Draw(4, 0);
            // Leave nothing bound that others might trip over.
            ctx.OMSetRenderTargets(None, None);
            ctx.PSSetShaderResources(0, Some(&[None]));
        }
    }
}

/// `w`×`h` shrunk (keeping its shape) to fit in `max_w`×`max_h`, if it's bigger.
pub(crate) fn fit_within(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w <= max_w && h <= max_h {
        return (w, h);
    }
    let scale = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    (((w as f64 * scale) as u32).max(2) & !1, ((h as f64 * scale) as u32).max(2) & !1)
}

/// All of a source onto all of a target the same `size` (pixel for pixel),
/// only `area` of it from the top left corner drawn.
fn whole(size: (u32, u32), area: (u32, u32)) -> Placement {
    Placement {
        dest: [0.0, 0.0, size.0 as f32, size.1 as f32],
        uv: [0.0, 0.0, 1.0, 1.0],
        clip: RECT { left: 0, top: 0, right: area.0.min(size.0) as i32, bottom: area.1.min(size.1) as i32 },
        turns: 0,
    }
}

/// `src_area` of a source texture (`src_size`) mapped onto `dst_area` from the
/// top-left corner of the target.
pub(crate) fn scaled(dst_area: (u32, u32), src_size: (u32, u32), src_area: (u32, u32)) -> Placement {
    let u = src_area.0.min(src_size.0) as f32 / src_size.0.max(1) as f32;
    let v = src_area.1.min(src_size.1) as f32 / src_size.1.max(1) as f32;
    Placement {
        dest: [0.0, 0.0, dst_area.0 as f32, dst_area.1 as f32],
        uv: [0.0, 0.0, u, v],
        clip: RECT { left: 0, top: 0, right: dst_area.0 as i32, bottom: dst_area.1 as i32 },
        turns: 0,
    }
}

/// A view to sample a texture through (a typeless one read as plain colour).
pub(crate) fn shader_view(gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let format = match desc.Format {
        DXGI_FORMAT_B8G8R8A8_TYPELESS => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_B8G8R8X8_TYPELESS => DXGI_FORMAT_B8G8R8X8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        f => f,
    };
    let view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
    };
    let mut view = None;
    unsafe { gpu.device.CreateShaderResourceView(texture, Some(&view_desc), Some(&mut view)) }.context("can't read the picture")?;
    view.context("no shader view")
}

/// An sRGB view for a typeless BGRA/RGBA texture, so the graphics card turns
/// sRGB into linear light on sampling instead of in the shader.
pub(crate) fn shader_view_srgb(gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11ShaderResourceView> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let format = match desc.Format {
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        DXGI_FORMAT_B8G8R8X8_TYPELESS | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB => DXGI_FORMAT_B8G8R8X8_UNORM_SRGB,
        _ => return shader_view(gpu, texture),
    };
    let view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
    };
    let mut view = None;
    unsafe { gpu.device.CreateShaderResourceView(texture, Some(&view_desc), Some(&mut view)) }.context("can't read the picture as sRGB")?;
    view.context("no sRGB shader view")
}

/// A view to draw into a texture (handles `*_TYPELESS` BGRA/RGBA textures as `UNORM`).
pub(crate) fn target_view(gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let rtv_desc = match desc.Format {
        DXGI_FORMAT_B8G8R8A8_TYPELESS => Some(D3D11_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
        }),
        DXGI_FORMAT_R8G8B8A8_TYPELESS => Some(D3D11_RENDER_TARGET_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_RENDER_TARGET_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_RTV { MipSlice: 0 } },
        }),
        _ => None,
    };
    let mut view = None;
    unsafe { gpu.device.CreateRenderTargetView(texture, rtv_desc.as_ref().map(|d| d as *const _), Some(&mut view)) }?;
    view.context("no render target view")
}

#[cfg(test)]
mod tests {
    use super::fit_within;

    #[test]
    fn fits() {
        assert_eq!(fit_within(1920, 1080, 2560, 1440), (1920, 1080));
        assert_eq!(fit_within(3840, 2160, 1920, 1080), (1920, 1080));
        // A display whose mode grew past what was made for it: from
        // 1440×1080 to 1920×1080, and a portrait one from 1080×1440 to
        // 1080×1920 beside a 2560×1440 one.
        assert_eq!(fit_within(1920, 1080, 1440, 1080), (1440, 810));
        assert_eq!(fit_within(1080, 1920, 2560, 1440), (810, 1440));
    }
}
