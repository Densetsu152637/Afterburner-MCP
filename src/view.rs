//! Turns parsed entries into tool output: metric selection and JSON shapes.

use crate::layout::{Entry, Gpu, NO_GPU};
use crate::source::{kind, scope, Scope};
use serde_json::{json, Value};

/// A metric selector: matches a source name or kind, exactly or as a substring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector(String);

impl Selector {
    /// Case-insensitive selector.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(text.trim().to_lowercase())
    }

    fn exact(&self, name: &str, src_id: u32) -> bool {
        name.eq_ignore_ascii_case(&self.0) || kind(src_id) == self.0
    }

    fn partial(&self, name: &str, src_id: u32) -> bool {
        name.to_lowercase().contains(&self.0) || kind(src_id).contains(&self.0)
    }

    /// Indexes of `candidates` that any selector picks, in candidate order.
    /// A selector with exact matches picks only those; otherwise its substring
    /// matches. No selectors picks everything.
    #[must_use]
    pub fn choose<'a>(
        selectors: &[Selector],
        candidates: impl Iterator<Item = (&'a str, u32)> + Clone,
    ) -> Vec<usize> {
        if selectors.is_empty() {
            return (0..candidates.count()).collect();
        }
        let mut picked = vec![false; candidates.clone().count()];
        for selector in selectors {
            let exact: Vec<usize> = candidates
                .clone()
                .enumerate()
                .filter(|(_, (name, src))| selector.exact(name, *src))
                .map(|(i, _)| i)
                .collect();
            let hits = if exact.is_empty() {
                candidates
                    .clone()
                    .enumerate()
                    .filter(|(_, (name, src))| selector.partial(name, *src))
                    .map(|(i, _)| i)
                    .collect()
            } else {
                exact
            };
            hits.into_iter().for_each(|i| picked[i] = true);
        }
        picked
            .iter()
            .enumerate()
            .filter(|(_, &p)| p)
            .map(|(i, _)| i)
            .collect()
    }
}

/// GPU index or plugin instance an entry belongs to; `None` when machine-wide.
#[must_use]
pub fn series_index(entry: &Entry) -> Option<u32> {
    match scope(entry.src_id, entry.gpu_field) {
        Scope::Global => None,
        Scope::Gpu | Scope::Plugin => (entry.gpu_field != NO_GPU).then_some(entry.gpu_field),
    }
}

/// A metric's name, with its GPU when the machine has several.
#[must_use]
pub fn metric_label(entry: &Entry, several_gpus: bool) -> String {
    match (scope(entry.src_id, entry.gpu_field), series_index(entry)) {
        (Scope::Gpu, Some(i)) if several_gpus => format!("{} (GPU {i})", entry.name),
        _ => entry.name.clone(),
    }
}

/// Rounds for display without hiding small values (voltages, frametimes).
#[must_use]
pub fn round(value: f32) -> f64 {
    (f64::from(value) * 1000.0).round() / 1000.0
}

/// JSON for one current reading.
#[must_use]
pub fn entry_json(entry: &Entry) -> Value {
    let mut out = json!({
        "name": entry.name,
        "kind": kind(entry.src_id),
        "value": entry.value.map(round),
        "units": entry.units,
    });
    let index = series_index(entry);
    match (scope(entry.src_id, entry.gpu_field), index) {
        (Scope::Gpu, Some(i)) => out["gpu"] = json!(i),
        (Scope::Plugin, Some(i)) => out["instance"] = json!(i),
        _ => {}
    }
    if entry.max_limit > entry.min_limit {
        out["graph_range"] = json!([round(entry.min_limit), round(entry.max_limit)]);
    }
    out
}

/// JSON for one GPU description; omits fields Afterburner left empty.
#[must_use]
pub fn gpu_json(index: usize, gpu: &Gpu) -> Value {
    let mut out = json!({ "gpu": index });
    let fields = [
        ("device", &gpu.device),
        ("family", &gpu.family),
        ("driver", &gpu.driver),
        ("bios", &gpu.bios),
        ("id", &gpu.id),
    ];
    for (key, text) in fields.into_iter().filter(|(_, t)| !t.is_empty()) {
        out[key] = json!(text);
    }
    if gpu.memory_kb > 0 {
        out["vram_total_mb"] = json!(gpu.memory_kb / 1024);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, src_id: u32, gpu_field: u32) -> Entry {
        Entry {
            name: name.into(),
            units: String::new(),
            value: Some(1.0),
            min_limit: 0.0,
            max_limit: 100.0,
            flags: 0,
            gpu_field,
            src_id,
        }
    }

    fn names() -> Vec<(&'static str, u32)> {
        vec![
            ("GPU temperature", 0x00),
            ("CPU temperature", 0x80),
            ("GPU usage", 0x30),
            ("Memory usage", 0x31),
        ]
    }

    #[test]
    fn exact_matches_win_over_substrings() {
        let pick = |s: &str| Selector::choose(&[Selector::new(s)], names().into_iter());
        assert_eq!(pick("gpu temperature"), vec![0]);
        assert_eq!(pick("temperature"), vec![0, 1]);
        assert_eq!(pick("vram_usage"), vec![3], "kind names match too");
        assert_eq!(pick("nothing"), Vec::<usize>::new());
        assert_eq!(Selector::choose(&[], names().into_iter()), vec![0, 1, 2, 3]);
        let both = [Selector::new("GPU usage"), Selector::new("cpu")];
        assert_eq!(Selector::choose(&both, names().into_iter()), vec![1, 2]);
    }

    #[test]
    fn json_marks_gpu_instance_or_global() {
        assert_eq!(entry_json(&entry("GPU temperature", 0x00, 1))["gpu"], 1);
        assert_eq!(entry_json(&entry("HDD2 usage", 0xF4, 1))["instance"], 1);
        let ram = entry_json(&entry("RAM usage", 0x91, 0));
        assert!(ram.get("gpu").is_none() && ram.get("instance").is_none());
        assert_eq!(ram["graph_range"], json!([0.0, 100.0]));
    }

    #[test]
    fn gpu_json_omits_empty_fields_and_unknown_vram() {
        let gpu = Gpu {
            id: String::new(),
            family: "GB203-A".into(),
            device: "RTX".into(),
            driver: String::new(),
            bios: String::new(),
            memory_kb: 0,
        };
        let out = gpu_json(0, &gpu);
        assert_eq!(
            out,
            json!({ "gpu": 0, "device": "RTX", "family": "GB203-A" })
        );
        assert_eq!(
            gpu_json(
                0,
                &Gpu {
                    memory_kb: 16 * 1024 * 1024,
                    ..gpu
                }
            )["vram_total_mb"],
            16384
        );
    }
}
