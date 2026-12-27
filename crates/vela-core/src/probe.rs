use crate::config::{CachedProbe, GraphicsConfig, HardwareTier, RendererBackend};

/// Ordered fallback chain used during adapter selection and Crash Guard recovery.
pub const FALLBACK_CHAIN: [&str; 4] = ["dx12", "vulkan", "gl", "dx12_warp"];

const LOW_RAM_MB: u64 = 8 * 1024;
const LOW_VRAM_MB: u64 = 4 * 1024;
const HIGH_RAM_MB: u64 = 16 * 1024;
const HIGH_VRAM_MB: u64 = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeDeviceType {
    DiscreteGpu,
    IntegratedGpu,
    VirtualGpu,
    Cpu,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeBackend {
    Dx12,
    Vulkan,
    Gl,
}

impl ProbeBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dx12 => "dx12",
            Self::Vulkan => "vulkan",
            Self::Gl => "gl",
        }
    }

    pub fn matches_renderer(self, renderer: RendererBackend) -> bool {
        matches!(
            (self, renderer),
            (_, RendererBackend::Auto)
                | (Self::Dx12, RendererBackend::Dx12)
                | (Self::Vulkan, RendererBackend::Vulkan)
                | (Self::Gl, RendererBackend::Gl)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdapterCandidate {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub device_type: ProbeDeviceType,
    pub backend: ProbeBackend,
    pub driver_info: String,
}

impl AdapterCandidate {
    /// Returns the `config.toml` backend identifier (`dx12`, `vulkan`, `gl`, or `dx12_warp`).
    pub fn resolved_backend_key(&self) -> &'static str {
        match (self.backend, self.device_type) {
            (ProbeBackend::Dx12, ProbeDeviceType::Cpu) => "dx12_warp",
            _ => self.backend.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeSelection {
    pub candidate: AdapterCandidate,
    pub resolved_backend: String,
    pub tier: HardwareTier,
    pub used_fallback: bool,
    pub fallback_reason: Option<String>,
}

/// Maps a configured `RendererBackend` to the corresponding `wgpu::Backends` bitmask.
pub fn renderer_to_wgpu_backends(renderer: RendererBackend) -> wgpu::Backends {
    match renderer {
        RendererBackend::Auto => wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL,
        RendererBackend::Dx12 => wgpu::Backends::DX12,
        RendererBackend::Vulkan => wgpu::Backends::VULKAN,
        RendererBackend::Gl => wgpu::Backends::GL,
    }
}

/// Enumerates adapters via `wgpu`.
///
/// `wgpu` 31 exposes DX12, Vulkan, GL, Metal, and WebGPU; there is no native DX11 backend.
pub fn enumerate_adapters() -> Vec<AdapterCandidate> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });

    let adapters = pollster::block_on(
        instance
            .enumerate_adapters(wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL),
    );

    adapters
        .into_iter()
        .filter_map(|adapter| {
            let info = adapter.get_info();
            let backend = match info.backend {
                wgpu::Backend::Dx12 => ProbeBackend::Dx12,
                wgpu::Backend::Vulkan => ProbeBackend::Vulkan,
                wgpu::Backend::Gl => ProbeBackend::Gl,
                _ => return None,
            };
            let device_type = match info.device_type {
                wgpu::DeviceType::DiscreteGpu => ProbeDeviceType::DiscreteGpu,
                wgpu::DeviceType::IntegratedGpu => ProbeDeviceType::IntegratedGpu,
                wgpu::DeviceType::VirtualGpu => ProbeDeviceType::VirtualGpu,
                wgpu::DeviceType::Cpu => ProbeDeviceType::Cpu,
                wgpu::DeviceType::Other => ProbeDeviceType::Other,
            };

            Some(AdapterCandidate {
                name: info.name,
                vendor_id: info.vendor,
                device_id: info.device,
                device_type,
                backend,
                driver_info: info.driver_info,
            })
        })
        .collect()
}

/// Determines tier according to `docs/SPEC.md` without fabricating VRAM from `AdapterInfo`.
///
/// When `ram_mb` or `vram_mb` is `None`, tiering falls back conservatively by `device_type`.
pub fn determine_tier(
    device_type: ProbeDeviceType,
    ram_mb: Option<u64>,
    vram_mb: Option<u64>,
) -> HardwareTier {
    let is_low_memory =
        ram_mb.is_some_and(|mb| mb <= LOW_RAM_MB) || vram_mb.is_some_and(|mb| mb <= LOW_VRAM_MB);
    if is_low_memory || device_type != ProbeDeviceType::DiscreteGpu {
        return HardwareTier::Low;
    }

    let is_high_memory =
        ram_mb.is_some_and(|mb| mb >= HIGH_RAM_MB) && vram_mb.is_some_and(|mb| mb >= HIGH_VRAM_MB);
    if is_high_memory {
        HardwareTier::High
    } else {
        HardwareTier::Medium
    }
}

/// Returns true only when the cached GPU identity, driver info, and backend match a live adapter.
pub fn is_cache_valid(cached: &CachedProbe, candidates: &[AdapterCandidate]) -> bool {
    if cached.resolved_backend.is_empty() || cached.adapter_name.is_empty() {
        return false;
    }

    candidates.iter().any(|candidate| {
        candidate.vendor_id == cached.vendor_id
            && candidate.device_id == cached.device_id
            && candidate.driver_info == cached.driver_info
            && candidate.name == cached.adapter_name
            && candidate.resolved_backend_key() == cached.resolved_backend
    })
}

/// Returns the remaining fallback backends after `current` for Crash Guard recovery.
pub fn fallback_backends_after(current: &str) -> Vec<&'static str> {
    let normalized = current.trim().to_ascii_lowercase();
    match FALLBACK_CHAIN.iter().position(|entry| *entry == normalized) {
        Some(idx) => FALLBACK_CHAIN[idx + 1..].to_vec(),
        None => FALLBACK_CHAIN.to_vec(),
    }
}

/// Selects the best adapter according to user overrides, laptop/desktop preference, and fallback.
pub fn select_adapter(
    candidates: &[AdapterCandidate],
    graphics: &GraphicsConfig,
    is_laptop: bool,
    ram_mb: Option<u64>,
    vram_mb: Option<u64>,
) -> Option<ProbeSelection> {
    if candidates.is_empty() {
        return None;
    }

    let pref = graphics.gpu_preference.trim();
    let pref_lower = pref.to_ascii_lowercase();
    let prefer_low_power = match pref_lower.as_str() {
        "low_power" => true,
        "high_performance" => false,
        _ => is_laptop,
    };

    let wants_specific_name = !pref_lower.is_empty()
        && !matches!(
            pref_lower.as_str(),
            "auto" | "low_power" | "high_performance"
        );

    let filtered: Vec<&AdapterCandidate> = candidates
        .iter()
        .filter(|candidate| {
            let backend_ok = candidate.backend.matches_renderer(graphics.renderer);
            let name_ok =
                !wants_specific_name || candidate.name.to_ascii_lowercase().contains(&pref_lower);
            backend_ok && name_ok
        })
        .collect();

    if let Some(best) = filtered
        .into_iter()
        .max_by_key(|candidate| score_candidate(candidate, prefer_low_power))
    {
        let resolved_backend = best.resolved_backend_key().to_string();
        let tier = determine_tier(best.device_type, ram_mb, vram_mb);
        let used_cpu_only = best.device_type == ProbeDeviceType::Cpu
            && graphics.renderer == RendererBackend::Auto
            && !wants_specific_name;
        return Some(ProbeSelection {
            candidate: best.clone(),
            resolved_backend,
            tier,
            used_fallback: used_cpu_only,
            fallback_reason: used_cpu_only
                .then(|| "no hardware GPU adapter available; using software WARP".to_string()),
        });
    }

    let best_fallback = candidates
        .iter()
        .max_by_key(|candidate| score_candidate(candidate, prefer_low_power))?;
    let reason = format!(
        "requested renderer={:?} gpu_preference={:?} not available; fell back to {} ({})",
        graphics.renderer,
        pref,
        best_fallback.resolved_backend_key(),
        best_fallback.name
    );

    Some(ProbeSelection {
        resolved_backend: best_fallback.resolved_backend_key().to_string(),
        tier: determine_tier(best_fallback.device_type, ram_mb, vram_mb),
        candidate: best_fallback.clone(),
        used_fallback: true,
        fallback_reason: Some(reason),
    })
}

pub fn to_cached_probe(selection: &ProbeSelection) -> CachedProbe {
    CachedProbe {
        resolved_backend: selection.resolved_backend.clone(),
        adapter_name: selection.candidate.name.clone(),
        vendor_id: selection.candidate.vendor_id,
        device_id: selection.candidate.device_id,
        driver_info: selection.candidate.driver_info.clone(),
        tier: selection.tier,
    }
}

fn score_candidate(candidate: &AdapterCandidate, prefer_low_power: bool) -> i32 {
    let device_score = match (candidate.device_type, prefer_low_power) {
        (ProbeDeviceType::DiscreteGpu, false) => 400,
        (ProbeDeviceType::IntegratedGpu, false) => 300,
        (ProbeDeviceType::IntegratedGpu, true) => 400,
        (ProbeDeviceType::DiscreteGpu, true) => 300,
        (ProbeDeviceType::VirtualGpu, _) => 200,
        (ProbeDeviceType::Other, _) => 150,
        (ProbeDeviceType::Cpu, _) => 100,
    };

    let backend_score = match candidate.backend {
        ProbeBackend::Dx12 => 30,
        ProbeBackend::Vulkan => 20,
        ProbeBackend::Gl => 10,
    };

    device_score + backend_score
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(
        name: &str,
        vendor_id: u32,
        device_id: u32,
        device_type: ProbeDeviceType,
        backend: ProbeBackend,
        driver_info: &str,
    ) -> AdapterCandidate {
        AdapterCandidate {
            name: name.to_string(),
            vendor_id,
            device_id,
            device_type,
            backend,
            driver_info: driver_info.to_string(),
        }
    }

    #[test]
    fn desktop_prefers_discrete_gpu_while_laptop_prefers_integrated_gpu() {
        let candidates = vec![
            mk(
                "Intel Iris Xe",
                0x8086,
                0x9A49,
                ProbeDeviceType::IntegratedGpu,
                ProbeBackend::Dx12,
                "31.0",
            ),
            mk(
                "RTX 4070",
                0x10DE,
                0x2786,
                ProbeDeviceType::DiscreteGpu,
                ProbeBackend::Dx12,
                "560.94",
            ),
        ];

        let desktop =
            select_adapter(&candidates, &GraphicsConfig::default(), false, None, None).unwrap();
        assert_eq!(desktop.candidate.name, "RTX 4070");
        assert!(!desktop.used_fallback);

        let laptop =
            select_adapter(&candidates, &GraphicsConfig::default(), true, None, None).unwrap();
        assert_eq!(laptop.candidate.name, "Intel Iris Xe");
        assert!(!laptop.used_fallback);
    }

    #[test]
    fn backend_priority_is_dx12_then_vulkan_then_gl_then_warp() {
        let all = vec![
            mk(
                "WARP",
                0x1414,
                0x008C,
                ProbeDeviceType::Cpu,
                ProbeBackend::Dx12,
                "10.0",
            ),
            mk(
                "GPU GL",
                0x10DE,
                0x1,
                ProbeDeviceType::DiscreteGpu,
                ProbeBackend::Gl,
                "1.0",
            ),
            mk(
                "GPU VK",
                0x10DE,
                0x1,
                ProbeDeviceType::DiscreteGpu,
                ProbeBackend::Vulkan,
                "1.0",
            ),
            mk(
                "GPU DX12",
                0x10DE,
                0x1,
                ProbeDeviceType::DiscreteGpu,
                ProbeBackend::Dx12,
                "1.0",
            ),
        ];

        assert_eq!(
            select_adapter(&all, &GraphicsConfig::default(), false, None, None)
                .unwrap()
                .resolved_backend,
            "dx12"
        );
        assert_eq!(
            select_adapter(&all[..3], &GraphicsConfig::default(), false, None, None)
                .unwrap()
                .resolved_backend,
            "vulkan"
        );
        assert_eq!(
            select_adapter(&all[..2], &GraphicsConfig::default(), false, None, None)
                .unwrap()
                .resolved_backend,
            "gl"
        );

        let warp_only =
            select_adapter(&all[..1], &GraphicsConfig::default(), false, None, None).unwrap();
        assert_eq!(warp_only.resolved_backend, "dx12_warp");
        assert!(warp_only.used_fallback);
    }

    #[test]
    fn supports_manual_overrides_and_falls_back_when_unavailable() {
        let candidates = vec![
            mk(
                "Intel UHD",
                0x8086,
                0x100,
                ProbeDeviceType::IntegratedGpu,
                ProbeBackend::Vulkan,
                "1.0",
            ),
            mk(
                "AMD RX 7800",
                0x1002,
                0x200,
                ProbeDeviceType::DiscreteGpu,
                ProbeBackend::Dx12,
                "24.1",
            ),
        ];

        let manual_ok = GraphicsConfig {
            renderer: RendererBackend::Vulkan,
            gpu_preference: "high_performance".to_string(),
            cached_probe: None,
        };
        let picked = select_adapter(&candidates, &manual_ok, false, None, None).unwrap();
        assert_eq!(picked.resolved_backend, "vulkan");
        assert!(!picked.used_fallback);

        let manual_missing = GraphicsConfig {
            renderer: RendererBackend::Gl,
            gpu_preference: "NonExistent GPU".to_string(),
            cached_probe: None,
        };
        let fallback = select_adapter(&candidates, &manual_missing, false, None, None).unwrap();
        assert_eq!(fallback.candidate.name, "AMD RX 7800");
        assert!(fallback.used_fallback);
        assert!(fallback.fallback_reason.is_some());

        let low_power = GraphicsConfig {
            renderer: RendererBackend::Auto,
            gpu_preference: "low_power".to_string(),
            cached_probe: None,
        };
        let picked_low = select_adapter(&candidates, &low_power, false, None, None).unwrap();
        assert_eq!(picked_low.candidate.name, "Intel UHD");
    }

    #[test]
    fn cache_validation_detects_hit_driver_change_and_device_change() {
        let candidates = vec![mk(
            "RTX 4070",
            0x10DE,
            0x2786,
            ProbeDeviceType::DiscreteGpu,
            ProbeBackend::Dx12,
            "560.94",
        )];

        let sel =
            select_adapter(&candidates, &GraphicsConfig::default(), false, None, None).unwrap();
        let cached = to_cached_probe(&sel);
        assert!(is_cache_valid(&cached, &candidates));

        let mut driver_changed = cached.clone();
        driver_changed.driver_info = "561.00".to_string();
        assert!(!is_cache_valid(&driver_changed, &candidates));

        let mut device_changed = cached.clone();
        device_changed.device_id = 0x9999;
        assert!(!is_cache_valid(&device_changed, &candidates));

        let mut backend_changed = cached;
        backend_changed.resolved_backend = "vulkan".to_string();
        assert!(!is_cache_valid(&backend_changed, &candidates));
    }

    #[test]
    fn determines_tier_conservatively_with_and_without_memory_info() {
        assert_eq!(
            determine_tier(ProbeDeviceType::IntegratedGpu, Some(32768), Some(8192)),
            HardwareTier::Low
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::DiscreteGpu, Some(8192), Some(8192)),
            HardwareTier::Low
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::DiscreteGpu, Some(16384), Some(4096)),
            HardwareTier::Low
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::DiscreteGpu, Some(16384), Some(6144)),
            HardwareTier::Medium
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::DiscreteGpu, Some(16384), Some(8192)),
            HardwareTier::High
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::DiscreteGpu, None, None),
            HardwareTier::Medium
        );
        assert_eq!(
            determine_tier(ProbeDeviceType::Cpu, None, None),
            HardwareTier::Low
        );
    }

    #[test]
    fn fallback_backends_follow_recovery_order() {
        assert_eq!(
            fallback_backends_after("dx12"),
            vec!["vulkan", "gl", "dx12_warp"]
        );
        assert_eq!(fallback_backends_after("vulkan"), vec!["gl", "dx12_warp"]);
        assert_eq!(fallback_backends_after("gl"), vec!["dx12_warp"]);
        assert!(fallback_backends_after("dx12_warp").is_empty());
        assert_eq!(
            fallback_backends_after("unknown"),
            vec!["dx12", "vulkan", "gl", "dx12_warp"]
        );
    }

    #[test]
    fn renderer_to_wgpu_backends_maps_all_variants() {
        assert_eq!(
            renderer_to_wgpu_backends(RendererBackend::Auto),
            wgpu::Backends::DX12 | wgpu::Backends::VULKAN | wgpu::Backends::GL
        );
        assert_eq!(
            renderer_to_wgpu_backends(RendererBackend::Dx12),
            wgpu::Backends::DX12
        );
        assert_eq!(
            renderer_to_wgpu_backends(RendererBackend::Vulkan),
            wgpu::Backends::VULKAN
        );
        assert_eq!(
            renderer_to_wgpu_backends(RendererBackend::Gl),
            wgpu::Backends::GL
        );
    }
}
