//! The display planes of a present, drawn into the window's back buffer.
//!
//! The title hands the display one or two planes with each present
//! (`frame_end`): its back buffer, and, where its video settings ask for a
//! user interface of its own size (its Series S preset does), a second
//! back buffer that its HUD phase draws the whole interface into: start
//! screen, menus, map, HUD (`pass_rphase_hud_postfx_q`; with one plane it
//! draws the interface into a target of its own and lays that over its
//! back buffer itself). Each plane covers the whole screen (the placement
//! it passes is the constant 0, 0, 1, 1) whatever its size, and the
//! console's display lays them over each other.
//!
//! Here the window's back buffer is the screen: every plane is drawn over
//! all of it, stretched if it is of another size, in the order the title
//! gives them, the first as it is and each later one blended over what is
//! there by its alpha. The blend takes the plane's colours as already
//! weighted by its alpha (one, one minus alpha): that is what blending
//! interface elements into a cleared target leaves in it.
//!
//! Not read in the title: the blend its own one-plane path uses for the
//! same picture, and the order under an HDR output mode, where `frame_end`
//! gives the interface first (the layer reports no such mode).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

const SOURCE: &str = r#"
Texture2D<float4> plane : register(t0);
Texture2D<float4> scene : register(t1);
SamplerState stretch : register(s0);
cbuffer Place : register(b0) {
    float4 place;
    uint sides;
    float exposure_mul;
    float paper_white_nits;
    uint flags;
};
struct Corner {
    float4 at : SV_Position;
    float2 uv : TEXCOORD0;
};
Corner corner(uint i : SV_VertexID) {
    Corner c;
    c.uv = float2(float(i & 1), float(i >> 1)) * 2.0;
    c.at = float4(c.uv.x * 2.0 - 1.0, 1.0 - c.uv.y * 2.0, 0.0, 1.0);
    return c;
}
float3 pq_to_linear(float3 pq) {
    float3 p = pow(max(pq, 0.0), 1.0 / 78.84375);
    float3 num = max(p - 0.8359375, 0.0);
    float3 den = max(18.8515625 - 18.6875 * p, 1e-6);
    return pow(num / den, 1.0 / 0.1593017578125) * 10000.0;
}
float3 linear_to_pq(float3 nits) {
    float3 y = saturate(nits / 10000.0);
    float3 p = pow(y, 0.1593017578125);
    return pow((0.8359375 + 18.8515625 * p) / (1.0 + 18.6875 * p), 78.84375);
}
float4 clean(float4 v) { return isfinite(v) ? max(v, 0.0) : 0.0; }
// The plane at screen position `uv`: stretched over its place, nothing
// outside it.
float4 at_plane(float2 uv) {
    float2 f = (uv - place.xy) / (place.zw - place.xy);
    if (any(f < 0.0) || any(f > 1.0)) return 0.0;
    return clean(plane.SampleLevel(stretch, f, 0));
}
float3 at_scene(float2 uv) { return clean(scene.SampleLevel(stretch, uv, 0)).rgb; }

// From Darner (crates/darner-gpu/src/compose.rs, GPL-3.0-or-later): the
// picture beside a full-screen menu blurred and darkened, the menu's free
// edges faded into it, and a cutscene's letterbox carried to the edges.
bool opaque_black(float4 o) { return o.a > 0.98 && max(o.r, max(o.g, o.b)) < 0.02; }
bool black_row(float y) {
    [unroll]
    for (uint i = 0; i < 5; ++i) {
        float x = lerp(place.x, place.z, (i + 0.5) / 5.0);
        if (!opaque_black(at_plane(float2(x, y)))) return false;
    }
    return true;
}
bool inset_x() { return place.x > 0.002; }
bool inset_y() { return place.y > 0.002; }
// All four edges covered: a full-screen menu (the map, the pause menu). The
// HUD leaves them clear; a letterbox covers only the top and bottom.
bool menu_open() {
    float covered = 0;
    float w = place.z - place.x;
    float h = place.w - place.y;
    [unroll]
    for (uint i = 0; i < 6; ++i) {
        float t = 0.2 + 0.12 * i;
        float y = lerp(place.y, place.w, t);
        float x = lerp(place.x, place.z, t);
        covered += at_plane(float2(place.x + 0.004 * w, y)).a + at_plane(float2(place.z - 0.004 * w, y)).a
            + at_plane(float2(x, place.y + 0.004 * h)).a + at_plane(float2(x, place.w - 0.004 * h)).a;
    }
    return covered >= 24 * 0.9;
}
bool letterbox() {
    float h = place.w - place.y;
    return black_row(place.y + 0.004 * h) && black_row(place.w - 0.004 * h) && !black_row(lerp(place.y, place.w, 0.5));
}
// An even disc of 64 taps (a radius of 1.5% of the width), darkened.
float3 menu_background(float2 uv) {
    uint width, height;
    scene.GetDimensions(width, height);
    float aspect = float(width) / max(float(height), 1.0);
    float3 sum = 0;
    [loop]
    for (uint i = 0; i < 64; ++i) {
        float r = 0.015 * sqrt((i + 0.5) / 64.0);
        float a = i * 2.39996323;
        sum += at_scene(clamp(uv + float2(cos(a), sin(a) * aspect) * r, 0.0005, 0.9995));
    }
    return sum / 64.0 * 0.4;
}
// How far `uv` is inside the plane's free edges, in widths of the output.
float edge_distance(float2 uv) {
    if (inset_x()) return min(uv.x - place.x, place.z - uv.x);
    uint width, height;
    scene.GetDimensions(width, height);
    return min(uv.y - place.y, place.w - uv.y) * float(height) / max(float(width), 1.0);
}

float4 texel_place(Corner c) {
    float4 o = at_plane(c.uv);
    static const float FADE = 0.0075;
    [branch]
    if (sides != 0 && (inset_x() || inset_y())) {
        float d = edge_distance(c.uv);
        [branch]
        if (d < FADE && menu_open()) {
            float3 under = o.rgb + at_scene(c.uv) * (1.0 - saturate(o.a));
            return float4(lerp(menu_background(c.uv), under, smoothstep(0.0, FADE, d)), 1.0);
        }
        [branch]
        if (d < 0 && letterbox() && (inset_y() || black_row(c.uv.y))) return float4(0, 0, 0, 1);
    }
    return o;
}
float4 texel(Corner c) : SV_Target {
    float4 col = texel_place(c);
    // flags & 2: SDR UI plane over HDR10 PQ back buffer
    if ((flags & 2u) != 0u) {
        float3 lin709 = pow(saturate(col.rgb), 2.2);
        float3 lin2020 = float3(
            0.6274039 * lin709.r + 0.3292830 * lin709.g + 0.0433131 * lin709.b,
            0.0690973 * lin709.r + 0.9195404 * lin709.g + 0.0113623 * lin709.b,
            0.0163914 * lin709.r + 0.0880133 * lin709.g + 0.8955953 * lin709.b
        );
        col.rgb = linear_to_pq(lin2020 * paper_white_nits);
        return col;
    }
    if (exposure_mul != 1.0) {
        if ((flags & 1u) != 0u) {
            col.rgb = linear_to_pq(pq_to_linear(col.rgb) * exposure_mul);
        } else {
            float3 lin = pow(max(col.rgb, 0.0), 2.2) * exposure_mul;
            col.rgb = pow(saturate(lin), 1.0 / 2.2);
        }
    }
    return col;}
"#;

/// Live exposure offset in EV (`ARTIX_EXPOSURE`, -2.0 to +2.0, 0.0 = off), stored as f32 bits.
static EXPOSURE_EV: AtomicU32 = AtomicU32::new(0);

/// Sets the live exposure offset in EV (clamped to `-2.0..=2.0`, 0.0 = off).
pub fn ask_exposure(ev: f64) {
    let clamped = if ev.is_finite() { (ev as f32).clamp(-2.0, 2.0) } else { 0.0 };
    EXPOSURE_EV.store(clamped.to_bits(), Ordering::Relaxed);
}

/// Current exposure offset in EV.
pub fn exposure_ev() -> f32 {
    f32::from_bits(EXPOSURE_EV.load(Ordering::Relaxed))
}

/// Whether a non-zero exposure offset is currently active.
pub(crate) fn exposure_active() -> bool {
    exposure_ev().abs() > 1e-4
}

/// Status string for the F10 settings menu.
pub fn exposure_status() -> String {
    let ev = exposure_ev();
    if ev.abs() <= 1e-4 {
        String::new()
    } else {
        format!("Active: {ev:+.2} EV ({:.2}x linear brightness).", ev.exp2())
    }
}

/// Views of planes, in a heap of ours used as a ring: a view lasts until
/// its list has run, and a present records two (the plane and the picture
/// under it) for each plane it draws.
const VIEWS: u32 = 128;

/// `ARTIX_MENU_SIDES`: on (the default) a full-screen menu (the map, the pause
/// menu) in an interface narrower than the window has the picture beside it
/// blurred and darkened, its edges faded into that, and a cutscene's
/// letterbox carried to the window's edges (Darner's menu sides); `0` shows
/// the picture beside it as it is.
fn menu_sides() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("ARTIX_MENU_SIDES").map_or(true, |v| v.trim() != "0"))
}

/// Where a plane of `plane` pixels goes in a target of `size`: all of it,
/// unless its shape differs from the target's by more than 1%; then centred
/// at its own shape (an interface laid out at 16:9 in a 21:9 window keeps
/// its proportions, as the console shows it on a 16:9 screen).
fn place(plane: [u64; 2], size: [u32; 2]) -> [f32; 4] {
    let (pw, ph) = (plane[0] as f64, plane[1] as f64);
    let (w, h) = (f64::from(size[0]), f64::from(size[1]));
    if pw <= 0.0 || ph <= 0.0 || w <= 0.0 || h <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    let ratio = (pw / ph) / (w / h);
    if (ratio - 1.0).abs() <= 0.01 {
        [0.0, 0.0, 1.0, 1.0]
    } else if ratio < 1.0 {
        let x = ((1.0 - ratio) / 2.0) as f32;
        [x, 0.0, 1.0 - x, 1.0]
    } else {
        let y = ((1.0 - 1.0 / ratio) / 2.0) as f32;
        [0.0, y, 1.0, 1.0 - y]
    }
}

/// What the planes are drawn with: the heap of their views, the root
/// signature, and a pipeline for each back buffer format, blending or not
/// (`None`: the host refused).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, bool, Option<ID3D12PipelineState>)>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| match Pass::new(device) {
        Ok(pass) => Some(pass),
        Err(e) => {
            tracing::warn!(error = %e, "present planes: nothing to draw them with, only the first is shown, if it has the window's size");
            None
        }
    })
    .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 2,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
        };
        let params = [
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
            // The plane's place (x0, y0, x1, y1 in the target's 0..1) and
            // whether the picture beside it is treated (`menu_sides`).
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: 8 },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameter, range and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: VIEWS,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                root,
                made: Mutex::default(),
            })
        }
    }

    /// The pipeline that draws into a target of `format`, blending over it
    /// (`blend`) or not.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (format.0, blend)) {
            return pipeline.clone();
        }
        let pipeline = match self.make(device, format, blend) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(error = %e, format = format.0, blend, "present planes: no pipeline to draw one, it is not shown");
                None
            }
        };
        made.push((format.0, blend, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT, blend: bool) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("corner"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("texel"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0] = D3D12_RENDER_TARGET_BLEND_DESC {
            BlendEnable: blend.into(),
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                BlendState: blending,
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                NumRenderTargets: 1,
                RTVFormats: targets,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                ..Default::default()
            };
            device.CreateGraphicsPipelineState(&desc)
        }
    }
}

/// Whether a plane of `plane` pixels is centred in a target of `size`
/// rather than covering it ([`place`]).
pub(crate) fn centred(plane: [u32; 2], size: [u32; 2]) -> bool {
    place([u64::from(plane[0]), u64::from(plane[1])], size) != [0.0, 0.0, 1.0, 1.0]
}

/// Records into `list`, a list of the layer's own, the draw of `plane`
/// over `back`: `back` a render target of `size` and `format`, `plane`
/// readable by pixel shaders and viewed as `viewed`; blended over what
/// `back` holds (`blend`) or in place of it. A plane of the target's shape
/// covers all of it; another is centred at its own shape ([`place`]), and
/// with `under` (the picture drawn below it, readable by pixel shaders, and
/// its view format) the picture beside it is treated ([`menu_sides`]). The
/// draw sets the list's descriptor heap, root signature, pipeline, target,
/// viewport, scissor and topology and puts none of them back. False if
/// nothing was drawn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn record(
    host: &crate::host::Host,
    list: &ID3D12GraphicsCommandList,
    back: &ID3D12Resource,
    size: [u32; 2],
    format: DXGI_FORMAT,
    plane: &ID3D12Resource,
    viewed: DXGI_FORMAT,
    blend: bool,
    under: Option<(&ID3D12Resource, DXGI_FORMAT)>,
) -> bool {
    let Some(pass) = pass(&host.device) else { return false };
    let Some(pipeline) = pass.pipeline(&host.device, format, blend) else { return false };
    let slot = (pass.next.fetch_add(1, Ordering::Relaxed) % (VIEWS / 2)) * 2;
    let view = |format: DXGI_FORMAT| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let cpu = |i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + ((slot + i) * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    // SAFETY: a live resource.
    let desc = unsafe { plane.GetDesc() };
    let at = place([desc.Width, u64::from(desc.Height)], size);
    let sides = under.is_some() && blend && at != [0.0, 0.0, 1.0, 1.0] && menu_sides();
    let mut constants = [0u32; 8];
    for (c, v) in constants.iter_mut().zip(at) {
        *c = v.to_bits();
    }
    constants[4] = u32::from(sides);
    // Exposure and HDR (GIMZZY): constants 5..8.
    let hdr = crate::hdr::hdr_active();
    let exposure_mul = if blend { 1.0f32 } else { exposure_ev().exp2() };
    constants[5] = exposure_mul.to_bits();
    constants[6] = crate::hdr::paper_white().to_bits();
    constants[7] = if hdr && blend { 2 } else if hdr { 1 } else { 0 };
    let (below, below_viewed) = under.unwrap_or((plane, viewed));
    let target = host.rtv(0, Some(back), None);
    // SAFETY: an open list; slots of our heap; live resources and objects
    // (the pass's own live as long as the process).
    unsafe {
        host.device.CreateShaderResourceView(plane, Some(&view(viewed)), cpu(0));
        crate::shows::wrote(cpu(0), Some(plane), "as a pass's view of a plane");
        host.device.CreateShaderResourceView(below, Some(&view(below_viewed)), cpu(1));
        crate::shows::wrote(cpu(1), Some(below), "as a pass's view of the picture under a plane");
        list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        list.SetGraphicsRootSignature(&pass.root);
        list.SetPipelineState(&pipeline);
        list.SetGraphicsRootDescriptorTable(0, gpu);
        list.SetGraphicsRoot32BitConstants(1, constants.len() as u32, constants.as_ptr().cast(), 0);
        list.OMSetRenderTargets(1, Some(&target), false, None);
        list.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size[0] as f32,
            Height: size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        list.RSSetScissorRects(&[RECT { left: 0, top: 0, right: size[0] as i32, bottom: size[1] as i32 }]);
        list.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4));
        list.DrawInstanced(3, 1, 0, 0);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn a_16_9_interface_is_centred_in_21_9() {
        let [x0, y0, x1, y1] = place([3840, 2160], [3440, 1440]);
        assert_eq!((y0, y1), (0.0, 1.0));
        // 2560 of 3440 pixels wide, 440 beside it on each side.
        assert!((x0 - 440.0 / 3440.0).abs() < 1e-6 && (x1 - 3000.0 / 3440.0).abs() < 1e-6);
    }

    #[test]
    fn a_plane_of_the_window_shape_covers_it() {
        assert_eq!(place([3840, 2160], [2560, 1440]), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(place([3440, 1440], [3440, 1440]), [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(place([1920, 1080], [1366, 768]), [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn a_16_9_interface_is_letterboxed_in_16_10() {
        let [x0, y0, x1, y1] = place([3840, 2160], [1920, 1200]);
        assert_eq!((x0, x1), (0.0, 1.0));
        assert!((y0 - 60.0 / 1200.0).abs() < 1e-6 && (y1 - 1140.0 / 1200.0).abs() < 1e-6);
    }
}
