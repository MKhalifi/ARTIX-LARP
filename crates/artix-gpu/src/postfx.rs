//! artix's picture pass after the title's final composite: luma sharpening
//! (`ARTIX_LUMASHARPEN`) and vibrance (`ARTIX_VIBRANCE`), both off by default.
//!
//! # Where
//!
//! The title's final composite pixel program (`PS_Composite` and its eleven
//! variants, the programs `ARTIX_NO_VIGNETTE` changes: `artix-shader`'s
//! `by_hash/no_vignette.rs`) writes the tone mapped, display-referred
//! picture: grading, LUTs, vignette and grain are in it; the interface is
//! not (it is drawn later, into the same target or a plane of its own,
//! `crate::planes`). Those programs are known by hash ([`COMPOSITE`],
//! `crate::pipeline::Shader::composite`); right after each draw of one
//! (`crate::draw::State::after_composite`) this pass is recorded on the
//! draw's first target, in the title's list, so the interface drawn after
//! it is left as it is.
//!
//! # The pass ([`record`])
//!
//! A pixel shader of ours over the whole target (one triangle): the target
//! is copied into a texture of ours (made for its size and format, again
//! when they change), which the shader reads, and the shader writes the
//! target through a render target view, so the target needs no unordered
//! access. The target is bound, so in the render target layout: it is
//! taken to the copy's layout and back around the copy; our texture rests
//! in the common layout, which holds the shader's read. Root signature,
//! pipeline (one for each target format) and the shader-visible heap of
//! the view are ours; the title's next draw or dispatch sets its own again
//! and its targets, viewports and scissors are set again
//! (`crate::draw::State::after_foreign`).
//!
//! The shader is ours, written from the published algorithms (no
//! ReShade or SweetFX source):
//! - Luma sharpening, an unsharp mask on luma (Rec. 709 weights): the
//!   3 x 3 binomial blur (1 2 1 / 2 4 2 / 1 2 1, / 16) of the luma, the
//!   pixel's luma less that, times the strength, clamped to +- the clamp,
//!   added to each channel alike (so the hue stays). A flat picture is
//!   unchanged; the clamp bounds the halo.
//! - Vibrance, after it: each channel's distance from the luma scaled by
//!   `1 + vibrance * balance * (1 - saturation)`, the saturation
//!   `max - min` of the channels (clamped to [0, 1]). A grey pixel stays
//!   grey; a dull colour moves more than a saturated one; with an even
//!   balance the luma is kept. Below 0 it takes colour away, dull colours
//!   first.
//!
//! Results are kept at or above 0 and not clamped at 1 (the target's format
//! clamps where it is a normalised one). Alpha is the target's. The maths
//! is the target's encoding as its view reads it: gamma-encoded for an
//! 8- or 10-bit SDR target, PQ under an HDR output (`crate::hdr`), linear
//! for an sRGB view. shortcut: no decode to a common space; upgrade if the
//! picture under HDR or an sRGB view needs other settings than SDR.
//!
//! A failure (the compiler, the host's objects, a target the pass cannot
//! read or draw) is said once and gives the pass up for the run: the
//! picture stays as the title made it.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::barriers::{ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, LAYOUT_COMMON, LAYOUT_RENDER_TARGET};
use crate::host::HostList;

/// The title's final composite pixel programs, by the hash the layer logs:
/// `PS_Composite`, `DM`, `NMB`, `NMBDM`, `Noise`, `NoiseDM`, `NMBNoise`,
/// `NMBNoiseDM`, `MaskedLUTs`, `DMMaskedLUTs`, `NMBMaskedLUTs`,
/// `NMBDMMaskedLUTs` (as `no_vignette.rs` lists them).
const COMPOSITE: [&str; 12] = [
    "7c649c422f6208e4",
    "bfd618d6a92d6fbd",
    "6318f669e4f17d65",
    "04162eaed327d750",
    "21da915f3071c7a5",
    "0d516ef9c316e80e",
    "5970ee6dbc47ec61",
    "edc1d860ca8cdb6f",
    "be9c4e3519c1360a",
    "7e423c68e6346a24",
    "31d25b75128c30a0",
    "7a5b7c591df68abf",
];

/// Whether a `stage` program of hash `hash` is one of the title's final
/// composites.
pub(crate) fn is_composite(stage: &str, hash: &str) -> bool {
    stage == "pixel" && COMPOSITE.contains(&hash)
}

/// The switches, read once.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Settings {
    /// `ARTIX_LUMASHARPEN`: 0 (off) to 3.
    sharpen: f32,
    /// `ARTIX_LUMASHARPEN_CLAMP`: the most the luma moves, above 0 to 1.
    clamp: f32,
    /// `ARTIX_VIBRANCE`: -1 to 1, 0 off.
    vibrance: f32,
    /// `ARTIX_VIBRANCE_BALANCE=r,g,b`: vibrance's weight per channel, 0 to 4
    /// each.
    balance: [f32; 3],
}

const DEFAULT: Settings = Settings { sharpen: 0.0, clamp: 0.035, vibrance: 0.0, balance: [1.0; 3] };

impl Settings {
    /// Whether the pass runs at all.
    fn on(&self) -> bool {
        self.sharpen > 0.0 || self.vibrance != 0.0
    }
}

/// A number in `range` from `name`'s `text`: unset, `default`; not a
/// number, `default` and said; outside the range, its nearest end and said.
fn number(name: &str, text: Option<&str>, range: std::ops::RangeInclusive<f32>, default: f32) -> f32 {
    let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else { return default };
    match text.parse::<f32>() {
        Ok(v) if v.is_finite() => {
            let clamped = v.clamp(*range.start(), *range.end());
            if clamped != v {
                tracing::warn!("{name}={text}: takes {} to {}; {clamped} is used", range.start(), range.end());
            }
            clamped
        }
        _ => {
            tracing::warn!("{name}={text}: not a number; {default} is used");
            default
        }
    }
}

/// The settings from the variables `var` gives.
fn parse(var: impl Fn(&str) -> Option<String>) -> Settings {
    let get = |name: &str, range, default| number(name, var(name).as_deref(), range, default);
    let mut balance = DEFAULT.balance;
    if let Some(text) = var("ARTIX_VIBRANCE_BALANCE").filter(|t| !t.trim().is_empty()) {
        let parts: Vec<&str> = text.split(',').collect();
        if parts.len() == 3 {
            for (b, part) in balance.iter_mut().zip(parts) {
                *b = number("ARTIX_VIBRANCE_BALANCE", Some(part), 0.0..=4.0, 1.0);
            }
        } else {
            tracing::warn!("ARTIX_VIBRANCE_BALANCE={text}: takes r,g,b; 1,1,1 is used");
        }
    }
    Settings {
        sharpen: get("ARTIX_LUMASHARPEN", 0.0..=3.0, DEFAULT.sharpen),
        // (0 would sharpen nothing: the least taken is a thousandth)
        clamp: get("ARTIX_LUMASHARPEN_CLAMP", 0.001..=1.0, DEFAULT.clamp),
        vibrance: get("ARTIX_VIBRANCE", -1.0..=1.0, DEFAULT.vibrance),
        balance,
    }
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let s = parse(|name| std::env::var(name).ok());
        if s.on() {
            tracing::info!(
                luma_sharpen = s.sharpen,
                clamp = s.clamp,
                vibrance = s.vibrance,
                balance = ?s.balance,
                "picture pass after the title's composite: luma sharpening, then vibrance"
            );
        }
        s
    })
}

/// Whether the pass is asked for (and not given up).
pub(crate) fn on() -> bool {
    settings().on() && GIVEN_UP.get().is_none()
}

const SOURCE: &str = r#"
cbuffer Constants : register(b0) {
    float sharp_strength;
    float sharp_clamp;
    float vibrance;
    float pad;
    float3 balance;
    float pad2;
    int2 last;
};
Texture2D<float4> picture : register(t0);

static const float3 LUMA = float3(0.2126, 0.7152, 0.0722);

void vs(uint id : SV_VertexID, out float4 position : SV_Position) {
    // One triangle over the whole target.
    float2 at = float2((id << 1) & 2, id & 2);
    position = float4(at * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}

float luma_at(int2 p) {
    return dot(picture.Load(int3(clamp(p, int2(0, 0), last), 0)).rgb, LUMA);
}

float4 ps(float4 position : SV_Position) : SV_Target {
    int2 p = int2(position.xy);
    float4 colour = picture.Load(int3(p, 0));
    float3 rgb = colour.rgb;
    if (sharp_strength > 0.0) {
        float corners = luma_at(p + int2(-1, -1)) + luma_at(p + int2(1, -1)) + luma_at(p + int2(-1, 1)) + luma_at(p + int2(1, 1));
        float edges = luma_at(p + int2(0, -1)) + luma_at(p + int2(-1, 0)) + luma_at(p + int2(1, 0)) + luma_at(p + int2(0, 1));
        float luma = dot(rgb, LUMA);
        float blur = (corners + 2.0 * edges + 4.0 * luma) / 16.0;
        rgb += clamp((luma - blur) * sharp_strength, -sharp_clamp, sharp_clamp);
    }
    if (vibrance != 0.0) {
        float luma = dot(rgb, LUMA);
        float saturation = max(rgb.r, max(rgb.g, rgb.b)) - min(rgb.r, min(rgb.g, rgb.b));
        rgb = luma + (rgb - luma) * (1.0 + vibrance * balance * (1.0 - saturate(saturation)));
    }
    return float4(max(rgb, 0.0), colour.a);
}
"#;

/// The shader's constants: strength, clamp, vibrance, (pad), balance,
/// (pad), the last pixel.
const CONSTANTS: u32 = 10;

fn constants(s: &Settings, width: u32, height: u32) -> [u32; CONSTANTS as usize] {
    let f = f32::to_bits;
    [
        f(s.sharpen),
        f(s.clamp),
        f(s.vibrance),
        0,
        f(s.balance[0]),
        f(s.balance[1]),
        f(s.balance[2]),
        0,
        width.saturating_sub(1),
        height.saturating_sub(1),
    ]
}

/// Views in our heap, used as a ring: a pass writes one, which lasts until
/// its list has run.
const VIEWS: u32 = 16;

/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];

/// Why the pass was given up for the run.
static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// Passes recorded since the start; copies of the target made.
static PASSES: AtomicU64 = AtomicU64::new(0);
static MADE: AtomicU64 = AtomicU64::new(0);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("picture pass after the composite (luma sharpening, vibrance) given up for the run: {why}");
    }
}

/// What the pass records with: the heap of its views, the root signature,
/// a pipeline for each target format (None: the host refused), our copy.
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    root: ID3D12RootSignature,
    made: Mutex<Vec<(i32, Option<ID3D12PipelineState>)>>,
    copy: Mutex<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        };
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE { NumDescriptorRanges: 1, pDescriptorRanges: &range },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
            },
        ];
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters and range;
        // the blob's bytes are used before it is dropped; plain heap
        // creation and queries.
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
                copy: Mutex::new(None),
            })
        }
    }

    /// The pipeline that draws into a target of `format`.
    fn pipeline(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> Option<ID3D12PipelineState> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, pipeline)) = made.iter().find(|m| m.0 == format.0) {
            return pipeline.clone();
        }
        let pipeline = self.make(device, format).map_err(|e| give_up(format!("its pipeline, format {} ({e})", format.0))).ok();
        made.push((format.0, pipeline.clone()));
        pipeline
    }

    fn make(&self, device: &ID3D12Device, format: DXGI_FORMAT) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let vs = crate::host::compile(SOURCE, s!("vs"), s!("vs_5_1"))?;
        let ps = crate::host::compile(SOURCE, s!("ps"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() };
        let mut blending = D3D12_BLEND_DESC::default();
        blending.RenderTarget[0].RenderTargetWriteMask = D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8;
        let mut targets = [DXGI_FORMAT_UNKNOWN; 8];
        targets[0] = format;
        // SAFETY: the description points at live data through the call.
        unsafe {
            device.CreateGraphicsPipelineState(&D3D12_GRAPHICS_PIPELINE_STATE_DESC {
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
            })
        }
    }

    /// Our texture for a target of `desc`: the one there is if it has the
    /// target's size and format, else a new one in the common layout.
    fn copy(&self, device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> Option<ID3D12Resource> {
        let mut copy = self.copy.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = copy.as_ref() {
            // SAFETY: a live resource.
            let d = unsafe { c.GetDesc() };
            if (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format) {
                return Some(c.clone());
            }
        }
        let made_desc = D3D12_RESOURCE_DESC {
            MipLevels: 1,
            DepthOrArraySize: 1,
            Alignment: 0,
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_NONE,
            ..*desc
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; the common state is the
        // common layout.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &made_desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
        };
        let made = match (result, made) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                give_up(format!("a copy of the target ({}x{}, format {}: {result:?})", desc.Width, desc.Height, desc.Format.0));
                return None;
            }
        };
        crate::hostmem::committed(crate::hostmem::Pool::Sharpen, &heap, &made);
        MADE.fetch_add(1, Relaxed);
        let s = settings();
        tracing::info!(
            size = format_args!("{}x{}", desc.Width, desc.Height),
            format = desc.Format.0,
            luma_sharpen = s.sharpen,
            vibrance = s.vibrance,
            "picture pass after the title's composite: a copy of its target made for its size and format"
        );
        *copy = Some(made.clone());
        Some(made)
    }
}

/// Whether pixel shaders on the host can load `format` and draw into it.
fn usable(device: &ID3D12Device, format: DXGI_FORMAT) -> bool {
    let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
    // SAFETY: a plain query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, (&raw mut support).cast(), size_of_val(&support) as u32)
    };
    asked.is_ok()
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_SHADER_LOAD.0 != 0
        && support.Support1.0 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 != 0
}

/// A draw of the title's composite into `target` (the host texture of its
/// first target, viewed as `view`) was recorded into `list`: the pass is
/// recorded behind it (module comment). True if it was: the caller sets
/// the title's state again (`crate::draw::State::after_foreign`).
pub(crate) fn record(list: &HostList, target: &ID3D12Resource, view: Option<D3D12_RENDER_TARGET_VIEW_DESC>) -> bool {
    if !on() {
        return false;
    }
    let Some(host) = crate::host::host() else { return false };
    let Some(pass) = pass(&host.device) else { return false };
    // SAFETY: a live resource.
    let desc = unsafe { target.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1 {
        give_up(format!("the composite's target is no plain 2D texture ({desc:?})"));
        return false;
    }
    // The view's format (a typeless texture's typed view), of mip 0 and
    // slice 0 alone: what the copy holds.
    let format = view.map_or(desc.Format, |v| if v.Format.0 == 0 { desc.Format } else { v.Format });
    let first = view.is_none_or(|v| {
        v.ViewDimension == D3D12_RTV_DIMENSION_TEXTURE2D
            // SAFETY: the union's member for a 2D view, read where it is one.
            && unsafe { v.Anonymous.Texture2D }.MipSlice == 0
    });
    if !first {
        give_up(format!("the composite draws into a view other than the first of a 2D texture ({:?})", view.map(|v| v.ViewDimension)));
        return false;
    }
    if !usable(&host.device, format) {
        give_up(format!("the composite's target format {} cannot be loaded and drawn by shaders on this host", format.0));
        return false;
    }
    let Some(pipeline) = pass.pipeline(&host.device, format) else { return false };
    let Some(copy) = pass.copy(&host.device, &desc) else { return false };
    let (width, height) = (desc.Width as u32, desc.Height);
    let constants = constants(settings(), width, height);
    let slot = pass.next.fetch_add(1, Relaxed) % VIEWS;
    let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (slot * pass.step) as usize };
    let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + u64::from(slot * pass.step) };
    let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let [target_there, target_back] = crate::barriers::around(target, FIRST, LAYOUT_RENDER_TARGET, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] = crate::barriers::around(&copy, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    let rtv = host.rtv(0, Some(target), view.as_ref());
    crate::cardzones::own(list, "layer: luma sharpening and vibrance after the composite");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "luma sharpening, vibrance (ours): the composite's target copied, drawn back into it".to_owned());
    let l = &list.list;
    // SAFETY: an open list; a slot of our heap; the target, live, and our
    // texture, which the list keeps; our heap, root signature and pipeline,
    // live as long as the process; constants of the root signature's count.
    unsafe {
        host.device.CreateShaderResourceView(&copy, Some(&read), cpu);
        crate::shows::wrote(cpu, Some(&copy), "as the picture pass's view of its copy of the composite");
        crate::barriers::record_textures(l, &[target_there, copy_there]);
        l.CopyTextureRegion(&location(&copy), 0, 0, 0, &location(target), None);
        crate::barriers::record_textures(l, &[target_back, copy_back]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetGraphicsRootSignature(&pass.root);
        l.SetPipelineState(&pipeline);
        l.SetGraphicsRoot32BitConstants(0, CONSTANTS, constants.as_ptr().cast(), 0);
        l.SetGraphicsRootDescriptorTable(1, gpu);
        l.OMSetRenderTargets(1, Some(&rtv), false, None);
        l.RSSetViewports(&[D3D12_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: width as f32,
            Height: height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        }]);
        l.RSSetScissorRects(&[RECT { left: 0, top: 0, right: width as i32, bottom: height as i32 }]);
        l.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        l.DrawInstanced(3, 1, 0, 0);
    }
    list.keep(&copy);
    PASSES.fetch_add(1, Relaxed);
    true
}

/// The report's line (diagnostics builds), once the pass has run.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    let passes = PASSES.swap(0, Relaxed);
    if passes == 0 && GIVEN_UP.get().is_none() {
        return;
    }
    tracing::debug!(
        "  picture pass after the composite per frame: {:.2} passes; since the start {} copies of the target made{}",
        passes as f64 / frames,
        MADE.load(Relaxed),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

    fn luma(c: [f32; 3]) -> f32 {
        c.iter().zip(LUMA).map(|(c, w)| c * w).sum()
    }

    /// The shader's luma sharpening of the centre of a 3 x 3 neighbourhood
    /// (rows top to bottom).
    fn luma_sharpen(n: [[[f32; 3]; 3]; 3], strength: f32, clamp: f32) -> [f32; 3] {
        let l = |y: usize, x: usize| luma(n[y][x]);
        let corners = l(0, 0) + l(0, 2) + l(2, 0) + l(2, 2);
        let edges = l(0, 1) + l(1, 0) + l(1, 2) + l(2, 1);
        let blur = (corners + 2.0 * edges + 4.0 * l(1, 1)) / 16.0;
        let sharp = ((l(1, 1) - blur) * strength).clamp(-clamp, clamp);
        n[1][1].map(|c| (c + sharp).max(0.0))
    }

    /// The shader's vibrance of one pixel.
    fn vibrance(c: [f32; 3], v: f32, balance: [f32; 3]) -> [f32; 3] {
        let l = luma(c);
        let max = c.iter().copied().fold(f32::MIN, f32::max);
        let min = c.iter().copied().fold(f32::MAX, f32::min);
        let k = 1.0 - (max - min).clamp(0.0, 1.0);
        [0usize, 1, 2].map(|i| (l + (c[i] - l) * (1.0 + v * balance[i] * k)).max(0.0))
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-5)
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name: &str| pairs.iter().find(|(n, _)| *n == name).map(|(_, v)| (*v).to_owned())
    }

    #[test]
    fn settings_default_off() {
        let s = parse(env(&[]));
        assert_eq!(s, DEFAULT);
        assert!(!s.on());
        assert!(!parse(env(&[("ARTIX_LUMASHARPEN", "0"), ("ARTIX_VIBRANCE", "0")])).on());
    }

    #[test]
    fn settings_parse_and_clamp() {
        let s = parse(env(&[
            ("ARTIX_LUMASHARPEN", " 1.5 "),
            ("ARTIX_LUMASHARPEN_CLAMP", "0.05"),
            ("ARTIX_VIBRANCE", "-0.25"),
            ("ARTIX_VIBRANCE_BALANCE", "1,0.5,2"),
        ]));
        assert_eq!(s, Settings { sharpen: 1.5, clamp: 0.05, vibrance: -0.25, balance: [1.0, 0.5, 2.0] });
        assert!(s.on());
        let s = parse(env(&[("ARTIX_LUMASHARPEN", "9"), ("ARTIX_VIBRANCE", "-3"), ("ARTIX_LUMASHARPEN_CLAMP", "0")]));
        assert_eq!((s.sharpen, s.vibrance, s.clamp), (3.0, -1.0, 0.001));
        let s = parse(env(&[("ARTIX_LUMASHARPEN", "lots"), ("ARTIX_VIBRANCE", "NaN"), ("ARTIX_VIBRANCE_BALANCE", "1,2")]));
        assert_eq!(s, DEFAULT);
        assert!(parse(env(&[("ARTIX_VIBRANCE", "0.3")])).on(), "vibrance alone runs the pass");
        assert!(parse(env(&[("ARTIX_LUMASHARPEN", "0.6")])).on(), "luma sharpening alone runs the pass");
    }

    #[test]
    fn composite_by_pixel_hash() {
        assert!(is_composite("pixel", "7c649c422f6208e4"));
        assert!(is_composite("pixel", "7a5b7c591df68abf"));
        assert!(!is_composite("vertex", "7c649c422f6208e4"));
        assert!(!is_composite("pixel", "7c649c422f6208e4-quad-mask"));
        assert!(COMPOSITE.iter().all(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit())));
        assert!(COMPOSITE.iter().enumerate().all(|(i, h)| !COMPOSITE[..i].contains(h)));
    }

    #[test]
    fn constants_layout() {
        let s = Settings { sharpen: 0.65, clamp: 0.035, vibrance: 0.15, balance: [1.0, 2.0, 3.0] };
        let c = constants(&s, 2560, 1440);
        let f = f32::from_bits;
        assert_eq!((f(c[0]), f(c[1]), f(c[2])), (0.65, 0.035, 0.15));
        assert_eq!((f(c[4]), f(c[5]), f(c[6])), (1.0, 2.0, 3.0));
        assert_eq!((c[8], c[9]), (2559, 1439));
    }

    #[test]
    fn luma_sharpen_flat_is_unchanged_and_clamped() {
        let grey = [0.4, 0.5, 0.6];
        assert!(close(luma_sharpen([[grey; 3]; 3], 3.0, 0.035), grey), "a flat picture is unchanged");
        // A bright pixel on a dark field: the change is the clamp at most,
        // and the same on each channel.
        let mut dot = [[[0.1; 3]; 3]; 3];
        dot[1][1] = [0.9, 0.8, 0.7];
        let out = luma_sharpen(dot, 3.0, 0.035);
        assert!(close(out, [0.935, 0.835, 0.735]), "{out:?}");
        let weak = luma_sharpen(dot, 0.01, 0.035);
        let unclamped = (luma([0.9, 0.8, 0.7]) - (12.0 * 0.1 + 4.0 * luma([0.9, 0.8, 0.7])) / 16.0) * 0.01;
        assert!(unclamped < 0.035 && close(weak, [0.9 + unclamped, 0.8 + unclamped, 0.7 + unclamped]));
        // A dark pixel on a bright field goes down by the clamp.
        let mut pit = [[[0.9; 3]; 3]; 3];
        pit[1][1] = [0.2; 3];
        assert!(close(luma_sharpen(pit, 3.0, 0.035), [0.165; 3]));
    }

    #[test]
    fn vibrance_spares_grey_and_saturated() {
        for v in [-1.0, -0.3, 0.5, 1.0] {
            assert!(close(vibrance([0.5; 3], v, [1.0; 3]), [0.5; 3]), "grey is unchanged at {v}");
        }
        let dull = [0.5, 0.45, 0.4];
        let vivid = [0.9, 0.2, 0.1];
        let spread = |c: [f32; 3]| c.iter().copied().fold(f32::MIN, f32::max) - c.iter().copied().fold(f32::MAX, f32::min);
        let gain = |c| spread(vibrance(c, 0.5, [1.0; 3])) / spread(c);
        assert!(gain(dull) > gain(vivid) && gain(vivid) > 1.0, "{} {}", gain(dull), gain(vivid));
        for c in [dull, vivid] {
            assert!((luma(vibrance(c, 0.8, [1.0; 3])) - luma(c)).abs() < 1e-5, "luma kept");
        }
        assert!(spread(vibrance(dull, -0.5, [1.0; 3])) < spread(dull), "below 0 takes colour away");
        assert!(close(vibrance(vivid, 0.0, [1.0; 3]), vivid));
    }

    #[test]
    fn shader_compiles() {
        use windows::core::s;
        crate::host::compile(SOURCE, s!("vs"), s!("vs_5_1")).expect("vertex shader compiles");
        crate::host::compile(SOURCE, s!("ps"), s!("ps_5_1")).expect("pixel shader compiles");
    }
}
