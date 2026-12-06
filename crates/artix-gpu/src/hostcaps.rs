//! What the host card lacks of the D3D12 features the layer uses, and what the layer does
//! without each: asked once ([`of`]); the facts go in the start's "host GPU" line
//! (`crate::vendor`), then one warning a missing feature ("this card lacks ...: ..."). And `ARTIX_PRETEND_GPU=pascal`: this PC's card taken for a
//! GeForce GTX 1080 Ti, to run the paths such a card takes on a bigger one.
//!
//! A GTX 1080 Ti (Pascal, 11 GB) on NVIDIA's 555-582 drivers reports (d3d12infodb
//! submissions of GTX 10 cards): shader model 6.8, waves of 32, binding tier 3, tiled
//! resources tier 3, enhanced barriers, relaxed format casting, 64-bit atomics on typed and
//! heap resources, the depth bounds test, unaligned block textures; and none of: mesh shaders,
//! ray tracing tier 1.1 (1.0 only, the driver's emulation on the shader cores), barycentrics,
//! a pixel program's stencil reference, GPU upload heaps, byte-offset buffer views
//! (`D3D12_OPTIONS22`), resource heap tier 2, DLSS (no tensor cores).
//!
//! `ARTIX_PRETEND_GPU=pascal` hides those features of this card (and its DLSS and DLSS frame
//! generation), and holds the card budget to [`PASCAL_BUDGET_MB`] (`crate::cardmem`). It
//! cannot imitate the card's speed, or a driver that refuses something this card's accepts.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

/// The budget the system gives an 11 GB card (the share a 16 GB card shows, 93 %).
pub(crate) const PASCAL_BUDGET_MB: u64 = 10_496;

/// `ARTIX_PRETEND_GPU`'s value as a pretend card: only Pascal is known.
fn pretend_of(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("pascal" | "1080ti" | "gtx1080ti")
    )
}

/// Whether `ARTIX_PRETEND_GPU=pascal` is on; said once.
pub(crate) fn pretend_pascal() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let given = std::env::var("ARTIX_PRETEND_GPU").ok();
        let on = pretend_of(given.as_deref());
        if on {
            tracing::warn!(
                "ARTIX_PRETEND_GPU=pascal: this card is taken for a GeForce GTX 1080 Ti: no mesh shaders, no ray tracing \
                 tier 1.1, no barycentrics, no stencil reference output, no GPU upload heaps, no byte-offset views, \
                 resource heap tier 1, no DLSS, a card budget of at most {PASCAL_BUDGET_MB} MB. Not its speed"
            );
        } else if given.as_deref().is_some_and(|v| !v.trim().is_empty()) {
            tracing::warn!(value = given.as_deref().unwrap_or(""), "ARTIX_PRETEND_GPU: not a card the layer can imitate (pascal); ignored");
        }
        on
    })
}

/// `SFI0` feature bits of a DXIL container the layer checks against the card.
const SFI0_STENCIL_REF: u64 = 0x200;
const SFI0_BARYCENTRICS: u64 = 0x2_0000;
const SFI0_RAYTRACING_1_1: u64 = 0x10_0000;

/// What the layer asks of the card, as the card reports it (less what
/// `ARTIX_PRETEND_GPU` hides).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Caps {
    /// The highest shader model (`D3D_SHADER_MODEL`, 0x66: 6.6).
    pub(crate) shader_model: i32,
    /// Mesh shaders at shader model 6.6 (translated mesh shaders need both).
    pub(crate) mesh: bool,
    /// `D3D12_RAYTRACING_TIER` (10: 1.0, 11: 1.1).
    pub(crate) rt_tier: i32,
    pub(crate) barycentrics: bool,
    pub(crate) stencil_ref: bool,
    pub(crate) upload_heaps: bool,
    /// `D3D12_RESOURCE_HEAP_TIER` (1 or 2).
    pub(crate) heap_tier: i32,
    /// The narrowest and widest wave (`WaveLaneCountMin`, `WaveLaneCountMax`).
    pub(crate) waves: (u32, u32),
    /// 64-bit integers in shaders.
    pub(crate) int64: bool,
    /// Resource binding tier 3: heaps indexed from shaders.
    pub(crate) binding_tier3: bool,
    /// Wave operations.
    pub(crate) wave_ops: bool,
    /// Typed unordered-access loads of the additional formats.
    pub(crate) typed_uav_loads: bool,
}

impl Caps {
    /// Everything the layer uses (the card `pretend` hides from).
    #[cfg(test)]
    fn full() -> Caps {
        Caps {
            shader_model: D3D_SHADER_MODEL_6_8.0,
            mesh: true,
            rt_tier: D3D12_RAYTRACING_TIER_1_1.0,
            barycentrics: true,
            stencil_ref: true,
            upload_heaps: true,
            heap_tier: 2,
            waves: (32, 32),
            int64: true,
            binding_tier3: true,
            wave_ops: true,
            typed_uav_loads: true,
        }
    }

    /// The same with what a GTX 1080 Ti lacks taken away.
    fn into_pascal(self) -> Caps {
        Caps {
            mesh: false,
            rt_tier: self.rt_tier.min(D3D12_RAYTRACING_TIER_1_0.0),
            barycentrics: false,
            stencil_ref: false,
            upload_heaps: false,
            heap_tier: 1,
            ..self
        }
    }

    /// Why a program whose container declares the `SFI0` bits `features` cannot run on this
    /// card; `None` when it can, as far as the layer checks.
    pub(crate) fn lacks(&self, features: u64) -> Option<&'static str> {
        if features & SFI0_RAYTRACING_1_1 != 0 && self.rt_tier < D3D12_RAYTRACING_TIER_1_1.0 {
            return Some(
                "its program traces rays (inline ray queries), which need ray tracing tier 1.1",
            );
        }
        if features & SFI0_BARYCENTRICS != 0 && !self.barycentrics {
            return Some(
                "its program reads barycentrics (SV_Barycentrics), which the host GPU lacks",
            );
        }
        if features & SFI0_STENCIL_REF != 0 && !self.stencil_ref {
            return Some(
                "its program writes the stencil reference (SV_StencilRef), which the host GPU lacks",
            );
        }
        None
    }

    /// The features every translated program uses that the device lacks: a card without
    /// one refuses every pipeline whose program uses it (the driver answers `E_INVALIDARG`).
    pub(crate) fn missing(&self) -> Vec<&'static str> {
        [
            (self.shader_model >= D3D_SHADER_MODEL_6_6.0, "shader model 6.6"),
            (self.binding_tier3, "resource binding tier 3 (heaps indexed from shaders)"),
            (self.int64, "64-bit integer shader operations"),
            (self.wave_ops, "wave operations"),
            (self.typed_uav_loads, "typed unordered-access loads of additional formats"),
        ]
        .into_iter()
        .filter(|(has, _)| !has)
        .map(|(_, what)| what)
        .collect()
    }

    fn query(device: &ID3D12Device) -> Caps {
        fn ask<T: Default>(device: &ID3D12Device, feature: D3D12_FEATURE, mut data: T) -> T {
            // SAFETY: a feature structure of the asked kind and its size, into a local.
            let asked = unsafe {
                device.CheckFeatureSupport(feature, (&raw mut data).cast(), size_of::<T>() as u32)
            };
            if asked.is_ok() { data } else { T::default() }
        }
        let shader_model = [
            D3D_SHADER_MODEL_6_8,
            D3D_SHADER_MODEL_6_7,
            D3D_SHADER_MODEL_6_6,
        ]
        .into_iter()
        .map(|m| {
            ask(
                device,
                D3D12_FEATURE_SHADER_MODEL,
                D3D12_FEATURE_DATA_SHADER_MODEL {
                    HighestShaderModel: m,
                },
            )
        })
        .map(|m| m.HighestShaderModel.0)
        .find(|&m| m != 0)
        .unwrap_or(0);
        let o = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS,
            D3D12_FEATURE_DATA_D3D12_OPTIONS::default(),
        );
        let o1 = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS1,
            D3D12_FEATURE_DATA_D3D12_OPTIONS1::default(),
        );
        let o3 = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS3,
            D3D12_FEATURE_DATA_D3D12_OPTIONS3::default(),
        );
        let o5 = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS5,
            D3D12_FEATURE_DATA_D3D12_OPTIONS5::default(),
        );
        let o7 = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS7,
            D3D12_FEATURE_DATA_D3D12_OPTIONS7::default(),
        );
        let o16 = ask(
            device,
            D3D12_FEATURE_D3D12_OPTIONS16,
            D3D12_FEATURE_DATA_D3D12_OPTIONS16::default(),
        );
        Caps {
            shader_model,
            mesh: o7.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && shader_model >= D3D_SHADER_MODEL_6_6.0,
            rt_tier: o5.RaytracingTier.0,
            barycentrics: o3.BarycentricsSupported.as_bool(),
            stencil_ref: o.PSSpecifiedStencilRefSupported.as_bool(),
            upload_heaps: o16.GPUUploadHeapSupported.as_bool(),
            heap_tier: o.ResourceHeapTier.0,
            waves: (o1.WaveLaneCountMin, o1.WaveLaneCountMax),
            int64: o1.Int64ShaderOps.as_bool(),
            binding_tier3: o.ResourceBindingTier.0 >= D3D12_RESOURCE_BINDING_TIER_3.0,
            wave_ops: o1.WaveOps.as_bool(),
            typed_uav_loads: o.TypedUAVLoadAdditionalFormats.as_bool(),
        }
    }

    /// A warning for each feature the card lacks; the facts are in the start's "host GPU"
    /// line (`crate::vendor::at_device`), which calls this.
    pub(crate) fn warn_missing(&self) {
        let missing = self.missing();
        if !missing.is_empty() {
            tracing::error!(
                ?missing,
                "host card: lacks what the translated programs use; every pipeline whose program uses it is refused \
                 (update the graphics driver: a newer one may add it)"
            );
        }
        let lacks: [(bool, &str); 5] = [
            (
                self.mesh,
                "mesh shaders: every mesh draw is dropped, most of the world is not drawn (no fallback yet)",
            ),
            (
                self.rt_tier >= D3D12_RAYTRACING_TIER_1_1.0,
                "ray tracing tier 1.1: host ray tracing is off, the programs that trace rays are not run",
            ),
            (
                self.barycentrics,
                "barycentrics: pixel programs that read them are not run",
            ),
            (
                self.stencil_ref,
                "a pixel program's stencil reference: programs that write it are not run",
            ),
            (
                self.upload_heaps,
                "GPU upload heaps (Resizable BAR): scratch memory is in the PC's memory, read over the bus",
            ),
        ];
        for (_, what) in lacks.iter().filter(|(has, _)| !has) {
            tracing::warn!("this card lacks {what}");
        }
    }
}

/// The card's features, asked once of the first device given (the host's).
pub(crate) fn of(device: &ID3D12Device) -> &'static Caps {
    static CAPS: OnceLock<Caps> = OnceLock::new();
    CAPS.get_or_init(|| {
        let caps = Caps::query(device);
        if pretend_pascal() { caps.into_pascal() } else { caps }
    })
}

/// The `SFI0` feature bits of DXIL container `dxil` (0 where it has none).
pub(crate) fn features(dxil: &[u8]) -> u64 {
    artix_shader::Container::parse(dxil)
        .ok()
        .and_then(|c| {
            c.part(artix_shader::FourCC::SFI0)
                .and_then(|p| p.data.get(..8)?.try_into().ok())
        })
        .map_or(0, u64::from_le_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_with_everything_misses_nothing() {
        let all = Caps::full();
        assert!(all.missing().is_empty());
        assert!(all.clone().into_pascal().missing().is_empty(), "a GTX 1080 Ti has them all");
        let old = Caps { shader_model: D3D_SHADER_MODEL_6_5.0, int64: false, ..all };
        assert_eq!(old.missing(), ["shader model 6.6", "64-bit integer shader operations"]);
    }

    #[test]
    fn pretend_values() {
        assert!(pretend_of(Some("pascal")));
        assert!(pretend_of(Some(" GTX1080Ti ")));
        assert!(!pretend_of(Some("turing")));
        assert!(!pretend_of(None));
    }

    #[test]
    fn pascal_lacks_what_it_should() {
        let p = Caps::full().into_pascal();
        assert!(!p.mesh && !p.barycentrics && !p.stencil_ref && !p.upload_heaps);
        assert_eq!(p.rt_tier, D3D12_RAYTRACING_TIER_1_0.0);
        assert_eq!(p.heap_tier, 1);
        // A card without ray tracing keeps none.
        let none = Caps {
            rt_tier: 0,
            ..Caps::full()
        }
        .into_pascal();
        assert_eq!(none.rt_tier, 0);
    }

    #[test]
    fn programs_refused_by_their_features() {
        let full = Caps::full();
        let pascal = Caps::full().into_pascal();
        for bits in [SFI0_RAYTRACING_1_1, SFI0_BARYCENTRICS, SFI0_STENCIL_REF] {
            assert_eq!(full.lacks(bits), None);
            assert!(pascal.lacks(bits | 0x1).is_some(), "{bits:#x}");
        }
        // Wave ops, int64, 64-bit atomics, heap indexing: a GTX 1080 Ti has them.
        assert_eq!(
            pascal.lacks(0x4000 | 0x8000 | 0x40_0000 | 0x1000_0000 | 0x200_0000 | 0x400_0000),
            None
        );
    }
}
