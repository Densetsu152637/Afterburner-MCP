//! Reads the profile slots out of Afterburner's per-card profile file, an INI
//! file with one `[ProfileN]` section per slot. Clearing a slot leaves its keys
//! in place without values.

use std::fmt;

/// The profile format this parser knows, as the `Format` key gives it.
const FORMAT: &str = "2";

/// One of the five profile slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Slot(u8);

impl Slot {
    /// Number of slots Afterburner's hotkeys and this server offer.
    pub const COUNT: u8 = 5;

    /// The slot with that number, if there is one.
    #[must_use]
    pub fn new(number: u64) -> Option<Self> {
        u8::try_from(number)
            .ok()
            .filter(|n| (1..=Self::COUNT).contains(n))
            .map(Self)
    }

    /// Every slot, in order.
    pub fn all() -> impl Iterator<Item = Self> {
        (1..=Self::COUNT).map(Self)
    }

    #[must_use]
    pub fn number(self) -> u8 {
        self.0
    }
}

/// The main values of a saved slot; `None` where the card's profile has none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Saved {
    pub core_offset_khz: Option<i64>,
    pub memory_offset_khz: Option<i64>,
    pub power_limit_percent: Option<i64>,
}

/// What a slot holds for one card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotState {
    Empty,
    Saved(Saved),
}

/// Why a profile file or slot could not be understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    /// No INI section at all, or text in an encoding Afterburner does not use.
    NotAProfileFile,
    /// The slot is written in a format this server does not know.
    Format(String),
    /// A value that should be a whole number is not.
    Value { key: &'static str, value: String },
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAProfileFile => write!(f, "it is not an Afterburner profile file"),
            Self::Format(found) => {
                write!(f, "the profile format is \"{found}\", expected {FORMAT}")
            }
            Self::Value { key, value } => write!(f, "{key} is \"{value}\", not a whole number"),
        }
    }
}

impl std::error::Error for ProfileError {}

/// The section a line opens, if it is a section header.
fn section_name(line: &str) -> Option<&str> {
    line.strip_prefix('[')?.strip_suffix(']')
}

/// Keys and values of the first section called `name`, as Windows' own INI
/// functions pick it. `None` when the file has no such section.
fn section<'a>(text: &'a str, name: &str) -> Option<Vec<(&'a str, &'a str)>> {
    let mut lines = text
        .lines()
        .map(str::trim)
        .skip_while(|line| !section_name(line).is_some_and(|s| s.eq_ignore_ascii_case(name)));
    lines.next()?;
    Some(
        lines
            .take_while(|line| section_name(line).is_none())
            .filter_map(|line| line.split_once('='))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect(),
    )
}

/// Reads one slot from the bytes of a card's profile file.
pub fn slot_state(file: &[u8], slot: Slot) -> Result<SlotState, ProfileError> {
    // Keys and numbers are ASCII; Latin-1 keeps any other byte from failing the file.
    let text: String = file.iter().map(|&b| char::from(b)).collect();
    let has_section = text.lines().any(|line| section_name(line.trim()).is_some());
    if !has_section || file.contains(&0) {
        return Err(ProfileError::NotAProfileFile);
    }
    let Some(keys) = section(&text, &format!("Profile{}", slot.number())) else {
        return Ok(SlotState::Empty);
    };
    let value = |key: &str| {
        keys.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map_or("", |&(_, v)| v)
    };
    let holds_settings = keys
        .iter()
        .any(|(key, value)| !key.eq_ignore_ascii_case("Format") && !value.is_empty());
    if !holds_settings {
        return Ok(SlotState::Empty);
    }
    if value("Format") != FORMAT {
        return Err(ProfileError::Format(value("Format").into()));
    }
    let number = |key: &'static str| match value(key) {
        "" => Ok(None),
        text => text.parse().map(Some).map_err(|_| ProfileError::Value {
            key,
            value: text.into(),
        }),
    };
    Ok(SlotState::Saved(Saved {
        core_offset_khz: number("CoreClkBoost")?,
        memory_offset_khz: number("MemClkBoost")?,
        power_limit_percent: number("PowerLimit")?,
    }))
}

#[cfg(test)]
pub mod fixture {
    /// Slot 1 saved, slot 2 cleared, slot 3 never used, slot 4 in another
    /// format, slot 5 with a broken value. All numbers are made up.
    pub const CARD: &str = "[Startup]\r\nFormat=2\r\nPowerLimit=100\r\nCoreClkBoost=0\r\n\
        [Profile1]\r\nFormat=2\r\nCoreVoltageBoost=\r\nPowerLimit=90\r\nCoreClkBoost=-50000\r\n\
        VFCurve=0011\r\nMemClkBoost=12500\r\nFanMode=1\r\nFanSpeed=30\r\n\
        [Profile2]\r\nFormat=2\r\nCoreVoltageBoost=\r\nPowerLimit=\r\nCoreClkBoost=\r\n\
        VFCurve=\r\nMemClkBoost=\r\nFanMode=\r\nFanSpeed=\r\n\
        [Profile4]\r\nFormat=9\r\nPowerLimit=90\r\n\
        [Profile5]\r\nFormat=2\r\nPowerLimit=lots\r\n";
    /// A card whose five slots are all empty.
    pub const EMPTY_CARD: &str = "[Startup]\r\nFormat=2\r\nPowerLimit=\r\n";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(file: &str, number: u64) -> Result<SlotState, ProfileError> {
        slot_state(file.as_bytes(), Slot::new(number).expect("slot"))
    }

    #[test]
    fn only_slots_one_to_five_exist() {
        assert_eq!(Slot::new(0), None);
        assert_eq!(Slot::new(6), None);
        assert_eq!(Slot::new(257), None, "no wrap-around");
        let all: Vec<u8> = Slot::all().map(Slot::number).collect();
        assert_eq!(all, [1, 2, 3, 4, 5]);
    }

    #[test]
    fn saved_slot_gives_its_main_values() {
        assert_eq!(
            state(fixture::CARD, 1),
            Ok(SlotState::Saved(Saved {
                core_offset_khz: Some(-50_000),
                memory_offset_khz: Some(12_500),
                power_limit_percent: Some(90),
            }))
        );
    }

    #[test]
    fn saved_slot_without_a_known_value_is_still_saved() {
        let fan_only = "[Profile1]\nFormat=2\nPowerLimit=\nFanSpeed=40\n";
        assert_eq!(
            state(fan_only, 1),
            Ok(SlotState::Saved(Saved {
                core_offset_khz: None,
                memory_offset_khz: None,
                power_limit_percent: None,
            }))
        );
    }

    #[test]
    fn cleared_and_never_used_slots_are_empty() {
        assert_eq!(state(fixture::CARD, 2), Ok(SlotState::Empty));
        assert_eq!(state(fixture::CARD, 3), Ok(SlotState::Empty));
    }

    #[test]
    fn slots_that_cannot_be_understood_are_errors_not_empty() {
        assert_eq!(
            state(fixture::CARD, 4),
            Err(ProfileError::Format("9".into()))
        );
        assert_eq!(
            state(fixture::CARD, 5),
            Err(ProfileError::Value {
                key: "PowerLimit",
                value: "lots".into()
            })
        );
        for junk in ["", "hello", "[\0P\0"] {
            assert_eq!(state(junk, 1), Err(ProfileError::NotAProfileFile));
        }
    }
}
