//! Data source IDs from `MAHMSharedMemory.h`: a stable kind name for each, and
//! what the entry's `dwGpu` field means for it.

/// What an entry's index field refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Belongs to the GPU at `dwGpu`.
    Gpu,
    /// Machine-wide (CPU, RAM, framerate); `dwGpu` carries no meaning.
    Global,
    /// A monitoring plugin source; `dwGpu` is the plugin's instance number.
    Plugin,
}

const KINDS: &[(u32, &str)] = &[
    (0x00, "gpu_temperature"),
    (0x01, "pcb_temperature"),
    (0x02, "memory_temperature"),
    (0x03, "vrm_temperature"),
    (0x10, "fan_speed"),
    (0x11, "fan_tachometer"),
    (0x12, "fan_speed2"),
    (0x13, "fan_tachometer2"),
    (0x14, "fan_speed3"),
    (0x15, "fan_tachometer3"),
    (0x20, "core_clock"),
    (0x21, "shader_clock"),
    (0x22, "memory_clock"),
    (0x30, "gpu_usage"),
    (0x31, "vram_usage"),
    (0x32, "framebuffer_usage"),
    (0x33, "video_engine_usage"),
    (0x34, "bus_usage"),
    (0x35, "vram_usage_process"),
    (0x40, "gpu_voltage"),
    (0x41, "aux_voltage"),
    (0x42, "memory_voltage"),
    (0x43, "aux2_voltage"),
    (0x50, "framerate"),
    (0x51, "frametime"),
    (0x52, "framerate_min"),
    (0x53, "framerate_avg"),
    (0x54, "framerate_max"),
    (0x55, "framerate_1pct_low"),
    (0x56, "framerate_0_1pct_low"),
    (0x60, "power_percent"),
    (0x61, "power"),
    (0x70, "temperature_limit"),
    (0x71, "power_limit"),
    (0x72, "voltage_limit"),
    (0x74, "no_load_limit"),
    (0x75, "sli_sync_limit"),
    (0x80, "cpu_temperature"),
    (0x90, "cpu_usage"),
    (0x91, "ram_usage"),
    (0x92, "pagefile_usage"),
    (0x93, "ram_usage_process"),
    (0xA0, "cpu_clock"),
    (0xB0, "gpu_temperature2"),
    (0xB1, "pcb_temperature2"),
    (0xB2, "memory_temperature2"),
    (0xB3, "vrm_temperature2"),
    (0xC0, "gpu_temperature3"),
    (0xC1, "pcb_temperature3"),
    (0xC2, "memory_temperature3"),
    (0xC3, "vrm_temperature3"),
    (0xD0, "gpu_temperature4"),
    (0xD1, "pcb_temperature4"),
    (0xD2, "memory_temperature4"),
    (0xD3, "vrm_temperature4"),
    (0xE0, "gpu_temperature5"),
    (0xE1, "pcb_temperature5"),
    (0xE2, "memory_temperature5"),
    (0xE3, "vrm_temperature5"),
    (0xF0, "plugin_gpu"),
    (0xF1, "plugin_cpu"),
    (0xF2, "plugin_motherboard"),
    (0xF3, "plugin_ram"),
    (0xF4, "plugin_disk"),
    (0xF5, "plugin_network"),
    (0xF6, "plugin_psu"),
    (0xF7, "plugin_ups"),
    (0xFF, "plugin_misc"),
    (0x100, "cpu_power"),
];

/// Stable kind name for a source ID, or `"unknown"`.
#[must_use]
pub fn kind(src_id: u32) -> &'static str {
    KINDS
        .binary_search_by_key(&src_id, |&(id, _)| id)
        .map_or("unknown", |at| KINDS[at].1)
}

/// What `dwGpu` means for a source. Decided by source ID, because Afterburner
/// fills `dwGpu` with 0 for some machine-wide sources (RAM usage, for one).
#[must_use]
pub fn scope(src_id: u32, gpu_field: u32) -> Scope {
    match src_id {
        0x50..=0x56 | 0x80..=0xAF | 0x100 => Scope::Global,
        0xF0..=0xFF => Scope::Plugin,
        0x00..=0x7F | 0xB0..=0xEF => Scope::Gpu,
        _ if gpu_field == crate::layout::NO_GPU => Scope::Global,
        _ => Scope::Gpu,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::NO_GPU;

    #[test]
    fn kinds_table_is_sorted_for_binary_search() {
        assert!(KINDS.windows(2).all(|w| w[0].0 < w[1].0));
    }

    #[test]
    fn names_known_and_unknown_sources() {
        assert_eq!(kind(0x00), "gpu_temperature");
        assert_eq!(kind(0x100), "cpu_power");
        assert_eq!(kind(0x73), "unknown");
    }

    #[test]
    fn scope_follows_source_not_the_gpu_field() {
        assert_eq!(
            scope(0x91, 0),
            Scope::Global,
            "RAM usage arrives with dwGpu = 0"
        );
        assert_eq!(scope(0x50, NO_GPU), Scope::Global);
        assert_eq!(scope(0x00, 1), Scope::Gpu);
        assert_eq!(scope(0xF4, 2), Scope::Plugin);
        assert_eq!(scope(0x999, NO_GPU), Scope::Global);
        assert_eq!(scope(0x999, 0), Scope::Gpu);
    }
}
