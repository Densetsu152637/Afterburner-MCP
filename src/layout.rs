//! Parser for the MSI Afterburner hardware monitoring shared memory (MAHM v2.x),
//! as defined by `SDK/Include/MAHMSharedMemory.h`. Pure: works on a byte copy.

use std::fmt;

/// Name of the file mapping Afterburner publishes.
pub const MAPPING_NAME: &str = "MAHMSharedMemory";
/// Size of the v2.0 header in bytes.
pub const HEADER_LEN: usize = 32;

const SIGNATURE: u32 = 0x4D41_484D; // 'MAHM'
const DEALLOCATED: u32 = 0xDEAD;
const TEXT_LEN: usize = 260; // MAX_PATH
const ENTRY_MIN_LEN: usize = 1324;
const GPU_ENTRY_MIN_LEN: usize = 1304;
const MAX_ENTRIES: u32 = 4096;
const MAX_GPUS: u32 = 64;
/// `dwGpu` value for sources that belong to no GPU.
pub const NO_GPU: u32 = 0xFFFF_FFFF;

/// One monitoring source, as Afterburner last polled it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub units: String,
    /// `None` when Afterburner marks the value unavailable (`FLT_MAX`).
    pub value: Option<f32>,
    pub min_limit: f32,
    pub max_limit: f32,
    pub flags: u32,
    /// Raw `dwGpu`: a GPU index for GPU sources, an instance for plugin sources.
    pub gpu_field: u32,
    pub src_id: u32,
}

/// One GPU description.
#[derive(Debug, Clone, PartialEq)]
pub struct Gpu {
    pub id: String,
    pub family: String,
    pub device: String,
    pub driver: String,
    pub bios: String,
    /// On-board memory in KB; 0 when Afterburner does not report it.
    pub memory_kb: u32,
}

/// A consistent parse of the whole mapping.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub version: (u16, u16),
    /// Unix time (seconds) of Afterburner's last poll.
    pub poll_time: u32,
    pub entries: Vec<Entry>,
    pub gpus: Vec<Gpu>,
}

/// Why a mapping could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// The mapping exists but Afterburner has not initialised it yet.
    NotInitialized(u32),
    /// Afterburner is shutting down and marked the memory for deallocation.
    Deallocated,
    /// A header version this parser does not understand.
    UnsupportedVersion(u32),
    /// Header fields describe an impossible layout.
    BadLayout(&'static str),
    /// The buffer is shorter than the header says.
    Truncated { need: usize, have: usize },
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInitialized(sig) => {
                write!(
                    f,
                    "Afterburner shared memory is not initialised yet (signature {sig:#x})"
                )
            }
            Self::Deallocated => write!(
                f,
                "Afterburner is closing; its monitoring memory is being released"
            ),
            Self::UnsupportedVersion(v) => write!(f, "unsupported shared memory version {v:#x}"),
            Self::BadLayout(why) => write!(f, "invalid shared memory layout: {why}"),
            Self::Truncated { need, have } => {
                write!(f, "shared memory truncated: need {need} bytes, have {have}")
            }
        }
    }
}

impl std::error::Error for LayoutError {}

/// Sizes the header describes, validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub version: u32,
    pub header_len: usize,
    pub entries: usize,
    pub entry_len: usize,
    pub poll_time: u32,
    pub gpus: usize,
    pub gpu_entry_len: usize,
}

impl Header {
    /// Total bytes the header says the mapping holds.
    #[must_use]
    pub fn total_len(&self) -> usize {
        // Bounded by MAX_ENTRIES, MAX_GPUS and the size checks in parse_header.
        self.header_len + self.entries * self.entry_len + self.gpus * self.gpu_entry_len
    }
}

fn u32_at(buf: &[u8], at: usize) -> u32 {
    let mut word = [0u8; 4];
    word.copy_from_slice(&buf[at..at + 4]);
    u32::from_le_bytes(word)
}

fn f32_at(buf: &[u8], at: usize) -> f32 {
    f32::from_bits(u32_at(buf, at))
}

/// Decodes a NUL-terminated ANSI field. Afterburner writes the system code page;
/// Latin-1 maps the bytes it uses for units (0xB0 is the degree sign).
fn text_at(buf: &[u8], at: usize) -> String {
    let field = &buf[at..at + TEXT_LEN];
    let end = field.iter().position(|&b| b == 0).unwrap_or(TEXT_LEN);
    field[..end]
        .iter()
        .map(|&b| char::from(b))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Validates the 32-byte header.
pub fn parse_header(buf: &[u8]) -> Result<Header, LayoutError> {
    if buf.len() < HEADER_LEN {
        return Err(LayoutError::Truncated {
            need: HEADER_LEN,
            have: buf.len(),
        });
    }
    match u32_at(buf, 0) {
        SIGNATURE => {}
        DEALLOCATED => return Err(LayoutError::Deallocated),
        other => return Err(LayoutError::NotInitialized(other)),
    }
    let version = u32_at(buf, 4);
    if version >> 16 != 2 {
        return Err(LayoutError::UnsupportedVersion(version));
    }
    let [header_len, entries, entry_len] = [8, 12, 16].map(|at| u32_at(buf, at));
    let [poll_time, gpus, gpu_entry_len] = [20, 24, 28].map(|at| u32_at(buf, at));
    if (header_len as usize) < HEADER_LEN || header_len > 4096 {
        return Err(LayoutError::BadLayout("header size"));
    }
    if entries > MAX_ENTRIES || gpus > MAX_GPUS {
        return Err(LayoutError::BadLayout("entry count"));
    }
    let entry_ok = (ENTRY_MIN_LEN..=16_384).contains(&(entry_len as usize));
    let gpu_ok = gpus == 0 || (GPU_ENTRY_MIN_LEN..=16_384).contains(&(gpu_entry_len as usize));
    if !entry_ok || !gpu_ok {
        return Err(LayoutError::BadLayout("entry size"));
    }
    Ok(Header {
        version,
        header_len: header_len as usize,
        entries: entries as usize,
        entry_len: entry_len as usize,
        poll_time,
        gpus: gpus as usize,
        gpu_entry_len: gpu_entry_len as usize,
    })
}

fn parse_entry(buf: &[u8], at: usize) -> Entry {
    let data = f32_at(buf, at + 1300);
    Entry {
        name: text_at(buf, at),
        units: text_at(buf, at + TEXT_LEN),
        value: (data.is_finite() && data < f32::MAX).then_some(data),
        min_limit: f32_at(buf, at + 1304),
        max_limit: f32_at(buf, at + 1308),
        flags: u32_at(buf, at + 1312),
        gpu_field: u32_at(buf, at + 1316),
        src_id: u32_at(buf, at + 1320),
    }
}

fn parse_gpu(buf: &[u8], at: usize) -> Gpu {
    let [id, family, device, driver, bios] =
        [0, 1, 2, 3, 4].map(|k| text_at(buf, at + k * TEXT_LEN));
    Gpu {
        id,
        family,
        device,
        driver,
        bios,
        memory_kb: u32_at(buf, at + 1300),
    }
}

/// Parses a full copy of the mapping.
pub fn parse(buf: &[u8]) -> Result<Snapshot, LayoutError> {
    let header = parse_header(buf)?;
    let need = header.total_len();
    if buf.len() < need {
        return Err(LayoutError::Truncated {
            need,
            have: buf.len(),
        });
    }
    let gpu_base = header.header_len + header.entries * header.entry_len;
    Ok(Snapshot {
        version: (
            (header.version >> 16) as u16,
            (header.version & 0xFFFF) as u16,
        ),
        poll_time: header.poll_time,
        entries: (0..header.entries)
            .map(|i| parse_entry(buf, header.header_len + i * header.entry_len))
            .collect(),
        gpus: (0..header.gpus)
            .map(|i| parse_gpu(buf, gpu_base + i * header.gpu_entry_len))
            .collect(),
    })
}

#[cfg(test)]
pub(crate) mod fixture {
    //! Builds MAHM buffers for tests.

    /// One entry: `(name, units, value, gpu_field, src_id)`.
    pub type FixtureEntry<'a> = (&'a [u8], &'a [u8], f32, u32, u32);

    fn put_text(buf: &mut [u8], at: usize, text: &[u8]) {
        buf[at..at + text.len()].copy_from_slice(text);
    }

    /// A v2.0 buffer holding the entries and GPUs (device names) given.
    pub fn build(entries: &[FixtureEntry<'_>], gpus: &[&str], poll_time: u32) -> Vec<u8> {
        let (entry_len, gpu_len) = (1324usize, 1304usize);
        let mut buf = vec![0u8; 32 + entries.len() * entry_len + gpus.len() * gpu_len];
        let count = |n: usize| u32::try_from(n).expect("fixture size");
        let words = [
            0x4D41_484D,
            0x0002_0000,
            32,
            count(entries.len()),
            count(entry_len),
            poll_time,
            count(gpus.len()),
            count(gpu_len),
        ];
        for (k, w) in words.iter().enumerate() {
            buf[k * 4..k * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        for (i, (name, units, value, gpu, src)) in entries.iter().enumerate() {
            let at = 32 + i * entry_len;
            put_text(&mut buf, at, name);
            put_text(&mut buf, at + 260, units);
            buf[at + 1300..at + 1304].copy_from_slice(&value.to_le_bytes());
            buf[at + 1316..at + 1320].copy_from_slice(&gpu.to_le_bytes());
            buf[at + 1320..at + 1324].copy_from_slice(&src.to_le_bytes());
        }
        let base = 32 + entries.len() * entry_len;
        for (i, device) in gpus.iter().enumerate() {
            put_text(&mut buf, base + i * gpu_len + 520, device.as_bytes());
        }
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::build;
    use super::*;

    #[test]
    fn parses_entries_gpus_and_units() {
        let buf = build(
            &[
                (b"GPU temperature", b"\xB0C", 41.0, 0, 0x00),
                (b"Framerate", b"FPS", f32::MAX, NO_GPU, 0x50),
            ],
            &["NVIDIA GeForce RTX 5080"],
            1_700_000_000,
        );
        let snap = parse(&buf).expect("valid buffer");
        assert_eq!(snap.version, (2, 0));
        assert_eq!(snap.poll_time, 1_700_000_000);
        assert_eq!(snap.entries[0].name, "GPU temperature");
        assert_eq!(snap.entries[0].units, "\u{B0}C");
        assert_eq!(snap.entries[0].value, Some(41.0));
        assert_eq!(snap.entries[1].value, None, "FLT_MAX means unavailable");
        assert_eq!(snap.gpus[0].device, "NVIDIA GeForce RTX 5080");
    }

    #[test]
    fn rejects_uninitialised_and_closing_memory() {
        let mut buf = build(&[], &[], 0);
        buf[0..4].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse(&buf), Err(LayoutError::NotInitialized(0)));
        buf[0..4].copy_from_slice(&0xDEADu32.to_le_bytes());
        assert_eq!(parse(&buf), Err(LayoutError::Deallocated));
    }

    #[test]
    fn rejects_truncated_and_hostile_headers() {
        let buf = build(&[(b"GPU usage", b"%", 5.0, 0, 0x30)], &[], 0);
        assert!(matches!(
            parse(&buf[..100]),
            Err(LayoutError::Truncated { .. })
        ));
        assert!(matches!(
            parse(&buf[..10]),
            Err(LayoutError::Truncated { need: 32, .. })
        ));
        let mut huge = buf.clone();
        huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse(&huge), Err(LayoutError::BadLayout("entry count")));
        let mut small = buf.clone();
        small[16..20].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(parse(&small), Err(LayoutError::BadLayout("entry size")));
        let mut v3 = buf;
        v3[4..8].copy_from_slice(&0x0003_0000u32.to_le_bytes());
        assert_eq!(
            parse(&v3),
            Err(LayoutError::UnsupportedVersion(0x0003_0000))
        );
    }

    #[test]
    fn accepts_larger_future_entry_sizes() {
        let mut buf = build(&[(b"GPU usage", b"%", 5.0, 0, 0x30)], &[], 0);
        // Same data with a 1400-byte entry stride: the header says bigger, pad the buffer.
        buf[16..20].copy_from_slice(&1400u32.to_le_bytes());
        buf.resize(32 + 1400, 0);
        assert_eq!(
            parse(&buf).expect("larger stride").entries[0].value,
            Some(5.0)
        );
    }
}
