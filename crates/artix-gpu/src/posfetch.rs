//! (`ARTIX_RT_POSITION_FETCH=1`, dev only, off by default) Replacement shaders read the hit
//! triangle's positions from the bottom level (`RayQuery::CommittedTriangleObjectPositions`,
//! shader model 6.10 preview) in place of the layer's copies of them (`crate::rt`, `Range`).
//! Ported from DropItLikeItsHot's prototype (`dilih-gpu` `hwrt/posfetch.rs`).
//!
//! Before the device ([`before_device`]): the preview runtime (Agility SDK 1.722.0-preview's
//! `D3D12Core.dll`, copied to `<exe dir>\D3D12-sm610\` from [`sdk_dir`] the first time) through
//! `ID3D12SDKConfiguration::SetSDKVersion`, in place of the 620 runtime `apps/artix`'s exports
//! name, then the experimental features `D3D12ExperimentalShaderModels` and
//! `D3D12RaytracingPreview`. Both need Windows Developer Mode. After it ([`after_device`]): the
//! card must say shader model 6.10 and ray tracing tier 1.1, or the switch is dropped (one line
//! says why) and the run goes on as without it (on the preview runtime, which is in by then).
//!
//! On: every bottom level is built with `ALLOW_DATA_ACCESS` ([`blas_flag`]; its cost in
//! structure bytes from the prebuild sizes, [`note_prebuild`]); the replacements come from the
//! 6.10 folder first (`crate::shader_replace`, built from `ARTIX_SHADERS_610_DIR`); and, where
//! every replacement that reads the copies has a 6.10 variant there ([`set_covered`]), the
//! bottom levels' copies are not written ([`skip_copies`], [`skipped`]).

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, Interface};

/// The Agility SDK the preview features need (`D3D12_PREVIEW_SDK_VERSION` of 1.722.0-preview).
const SDK_VERSION: u32 = 722;
/// Where, from the executable, its `D3D12Core.dll` is loaded (the path must be relative).
const SDK_SUBDIR: &str = "D3D12-sm610";
/// `D3D12RaytracingPreview` (`d3d12.h` of 1.722.0-preview; not in the `windows` crate).
const RAYTRACING_PREVIEW: GUID = GUID::from_u128(0xb56e238b_e886_46d8_9be1_341030314509);
/// `D3D_SHADER_MODEL_6_10`.
const SM_6_10: i32 = 0x6a;
/// `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_DATA_ACCESS` (1.722.0-preview).
pub(crate) const ALLOW_DATA_ACCESS: u32 = 0x100;

static ON: AtomicBool = AtomicBool::new(false);
/// Every replacement that reads the copies has a 6.10 variant (`crate::shader_replace::open`).
static COVERED: AtomicBool = AtomicBool::new(false);
/// Why [`before_device`] could not set up (said by [`after_device`]).
static SETUP: Mutex<Option<String>> = Mutex::new(None);
/// Bottom levels measured, their prebuild bytes with and without [`ALLOW_DATA_ACCESS`].
static MEASURED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The builds measured at most: the second prebuild query costs CPU on the build path.
const MEASURE_MOST: u64 = 4096;
/// After this many, the cost is said once.
const SAY_AT: u64 = 512;
/// Copies not written since the last report: copies, bytes, triangles.
static SKIPPED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `ARTIX_RT_POSITION_FETCH=1`.
pub(crate) fn asked() -> bool {
    std::env::var("ARTIX_RT_POSITION_FETCH").is_ok_and(|v| v.trim() == "1")
}

/// Where the preview package's runtime is: `ARTIX_SM610_SDK`, else
/// `%LOCALAPPDATA%\dilih\sm610-preview\agility\build\native\bin\x64` (DropItLikeItsHot's
/// `scripts/get-sm610-preview.ps1` unpacks it there).
fn sdk_dir() -> Option<PathBuf> {
    std::env::var_os("ARTIX_SM610_SDK").map(PathBuf::from).or_else(|| {
        std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join(r"dilih\sm610-preview\agility\build\native\bin\x64"))
    })
}

/// The preview runtime next to the executable, copied there if missing.
// shortcut: a copy already there is kept as is; delete `<exe dir>\D3D12-sm610` after fetching a newer preview.
fn place_runtime() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("no executable path: {e}"))?;
    let to = exe.parent().ok_or("no executable folder")?.join(SDK_SUBDIR);
    for dll in ["D3D12Core.dll", "d3d12SDKLayers.dll"] {
        if to.join(dll).exists() {
            continue;
        }
        let from = sdk_dir().ok_or("no ARTIX_SM610_SDK or LOCALAPPDATA")?.join(dll);
        std::fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
        std::fs::copy(&from, to.join(dll)).map_err(|e| format!("{}: {e} (the preview package: ARTIX_SM610_SDK)", from.display()))?;
    }
    Ok(())
}

/// First thing, before any D3D12 device of the process (`crate::host` `create`): with the
/// switch, the preview runtime and the experimental features. Without it nothing is touched.
pub(crate) fn before_device() {
    if !asked() {
        return;
    }
    let setup = (|| -> Result<(), String> {
        place_runtime()?;
        // SAFETY: global D3D12 configuration before any device exists.
        unsafe {
            let mut config: Option<ID3D12SDKConfiguration> = None;
            D3D12GetInterface(&CLSID_D3D12SDKConfiguration, &mut config).map_err(|e| format!("no SDK configuration: {e}"))?;
            let config = config.ok_or("no SDK configuration")?;
            let path = format!(".\\{SDK_SUBDIR}\\\0");
            config
                .SetSDKVersion(SDK_VERSION, windows::core::PCSTR(path.as_ptr()))
                .map_err(|e| format!("SetSDKVersion({SDK_VERSION}) refused (Developer Mode off?): {e}"))?;
            let features = [D3D12ExperimentalShaderModels, RAYTRACING_PREVIEW];
            D3D12EnableExperimentalFeatures(features.len() as u32, features.as_ptr(), None, None)
                .map_err(|e| format!("experimental features refused (Developer Mode off, or the driver has none): {e}"))?;
        }
        Ok(())
    })();
    *SETUP.lock().unwrap_or_else(|e| e.into_inner()) = setup.err();
}

/// With the device made: whether the switch holds, said in one line either way.
pub(crate) fn after_device(device: &ID3D12Device) {
    if !asked() {
        tracing::info!("ray tracing position fetch: off (ARTIX_RT_POSITION_FETCH=1 asks for it)");
        return;
    }
    let setup = SETUP.lock().unwrap_or_else(|e| e.into_inner()).take();
    // SAFETY: feature queries with correctly sized outputs.
    let (sdk, experimental, sm, tier) = unsafe {
        let desc = device.cast::<ID3D12DeviceConfiguration>().map(|c| c.GetDesc()).unwrap_or_default();
        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL(SM_6_10) };
        if device.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32).is_err() {
            sm.HighestShaderModel = D3D_SHADER_MODEL(0);
        }
        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        let _ = device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32);
        (desc.SDKVersion, desc.NumEnabledExperimentalFeatures, sm.HighestShaderModel.0, o5.RaytracingTier.0)
    };
    let why = verdict(setup.as_deref(), sdk, sm, tier);
    ON.store(why.is_none(), Relaxed);
    let sm = format!("{}.{}", sm >> 4, sm & 0xf);
    match why {
        None => tracing::info!(
            sdk,
            experimental,
            sm,
            tier,
            "ray tracing position fetch: on (ARTIX_RT_POSITION_FETCH=1, preview runtime): bottom levels with \
             ALLOW_DATA_ACCESS, replacements from the 6.10 folder"
        ),
        Some(why) => tracing::warn!(
            sdk,
            experimental,
            sm,
            tier,
            why,
            "ray tracing position fetch: off, not supported here; the run goes on as without ARTIX_RT_POSITION_FETCH \
             (the copies of positions, the 6.6 replacements)"
        ),
    }
}

/// `None` when position fetch can run; else why not.
fn verdict(setup: Option<&str>, sdk: u32, sm: i32, tier: i32) -> Option<String> {
    if let Some(e) = setup {
        return Some(e.to_owned());
    }
    if sdk < SDK_VERSION {
        return Some(format!("the device runs D3D12 SDK {sdk}, not the preview {SDK_VERSION}"));
    }
    if sm < SM_6_10 {
        return Some(format!("no shader model 6.10 (highest {sm:#x}): driver or experimental shader models"));
    }
    (tier < D3D12_RAYTRACING_TIER_1_1.0).then(|| format!("ray tracing tier {tier} below 1.1"))
}

/// Whether the switch holds on this device ([`after_device`]).
pub(crate) fn on() -> bool {
    ON.load(Relaxed)
}

/// What a bottom level's build flags gain: [`ALLOW_DATA_ACCESS`] when on, else nothing.
pub(crate) fn blas_flag() -> u32 {
    if on() { ALLOW_DATA_ACCESS } else { 0 }
}

/// Said by `crate::shader_replace::open`: whether every replacement that reads the copies of
/// positions has a 6.10 variant.
pub(crate) fn set_covered(covered: bool) {
    COVERED.store(covered, Relaxed);
}

/// Whether the bottom levels' copies of positions are left out: on, and no replacement in use
/// reads them.
pub(crate) fn skip_copies() -> bool {
    on() && COVERED.load(Relaxed)
}

/// A bottom level's copy of `bytes` with `triangles` not written ([`skip_copies`]).
pub(crate) fn skipped(bytes: u64, triangles: u64) {
    SKIPPED[0].fetch_add(1, Relaxed);
    SKIPPED[1].fetch_add(bytes, Relaxed);
    SKIPPED[2].fetch_add(triangles, Relaxed);
}

/// When on, a bottom level's prebuild `info` (asked with [`ALLOW_DATA_ACCESS`]) against the same
/// inputs without it, for the first [`MEASURE_MOST`] builds; said once at [`SAY_AT`].
pub(crate) fn note_prebuild(
    device: &ID3D12Device5,
    inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS,
    info: &D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO,
) {
    if !on() || MEASURED[0].load(Relaxed) >= MEASURE_MOST {
        return;
    }
    let mut plain = *inputs;
    plain.Flags.0 &= !(ALLOW_DATA_ACCESS as i32);
    let mut without = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: the caller's valid inputs, one flag less.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(&plain, &mut without) };
    MEASURED[1].fetch_add(info.ResultDataMaxSizeInBytes, Relaxed);
    MEASURED[2].fetch_add(without.ResultDataMaxSizeInBytes, Relaxed);
    if MEASURED[0].fetch_add(1, Relaxed) + 1 == SAY_AT {
        tracing::info!(cost = %cost(), "ray tracing position fetch: BLAS size with ALLOW_DATA_ACCESS");
    }
}

fn cost() -> String {
    cost_text(MEASURED[0].load(Relaxed), MEASURED[1].load(Relaxed), MEASURED[2].load(Relaxed))
}

fn cost_text(n: u64, with: u64, without: u64) -> String {
    let mib = |b: u64| b as f64 / f64::from(1 << 20);
    let pct = if without == 0 { 0.0 } else { (with as f64 / without as f64 - 1.0) * 100.0 };
    format!("{n} BLAS (prebuild max): {:.1} MiB with, {:.1} without, {:+.1} MiB ({pct:+.1}%)", mib(with), mib(without), mib(with) - mib(without))
}

/// The report line (`crate::host`, every few seconds): what the copies left out saved per frame, and the
/// BLAS cost so far.
pub(crate) fn report(frames: f64) {
    if !on() {
        return;
    }
    let [copies, bytes, triangles] = SKIPPED.each_ref().map(|v| v.swap(0, Relaxed) as f64 / frames);
    tracing::info!(
        "  ray tracing position fetch: copies of positions not written per frame {copies:.2} ({:.2} MB, {triangles:.0} \
         triangles){}; {}",
        bytes / f64::from(1 << 20),
        if skip_copies() { "" } else { " (copies kept: a replacement in use has no 6.10 variant)" },
        cost(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_without_the_switch() {
        // The tests run without ARTIX_RT_POSITION_FETCH: nothing set up, nothing added.
        before_device();
        assert!(!on());
        assert_eq!(blas_flag(), 0);
        set_covered(true);
        assert!(!skip_copies());
        set_covered(false);
    }

    #[test]
    fn falls_back_with_a_reason() {
        assert_eq!(verdict(None, 722, SM_6_10, 11), None);
        assert!(verdict(Some("SetSDKVersion refused"), 722, SM_6_10, 11).is_some_and(|w| w.contains("SetSDKVersion")));
        assert!(verdict(None, 620, SM_6_10, 11).is_some_and(|w| w.contains("620")));
        assert!(verdict(None, 722, 0x69, 11).is_some_and(|w| w.contains("6.10")));
        assert!(verdict(None, 722, SM_6_10, 10).is_some_and(|w| w.contains("tier")));
    }

    #[test]
    fn the_cost_line_reads() {
        assert_eq!(cost_text(2, 3 << 20, 2 << 20), "2 BLAS (prebuild max): 3.0 MiB with, 2.0 without, +1.0 MiB (+50.0%)");
        assert!(cost_text(0, 0, 0).contains("+0.0%"));
    }

    /// The flag sits clear of the D3D12 build flags the title's descriptions carry (0x3f).
    #[test]
    fn the_data_access_flag_is_its_own_bit() {
        assert_eq!(ALLOW_DATA_ACCESS & 0x3f, 0);
    }
}
