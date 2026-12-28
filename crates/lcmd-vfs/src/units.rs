//! Human-readable byte sizes and the `general.size_units` setting.

use std::sync::atomic::{AtomicU32, Ordering};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The decimal separator of numbers written for people, see
/// [`set_decimal_separator`].
static DECIMAL_SEPARATOR: AtomicU32 = AtomicU32::new('.' as u32);

/// Registers the decimal separator of the user's locale for numbers. It is for
/// what people read: files, exports, scripts, configuration and commands keep
/// `.` (see [`SizeFormat::format_plain`]).
pub fn set_decimal_separator(separator: char) {
    DECIMAL_SEPARATOR.store(u32::from(separator), Ordering::Relaxed);
}

/// The separator of [`set_decimal_separator`]; `.` before.
#[must_use]
pub fn decimal_separator() -> char {
    char::from_u32(DECIMAL_SEPARATOR.load(Ordering::Relaxed)).unwrap_or('.')
}

/// A number written with `.`, with the user's decimal separator instead. Only
/// for a text whose only dot is that of the number (not one with a name in it).
#[must_use]
pub fn localize_decimal(text: String) -> String {
    with_separator(text, decimal_separator())
}

fn with_separator(text: String, separator: char) -> String {
    if separator == '.' || !text.contains('.') {
        text
    } else {
        text.replace('.', separator.encode_utf8(&mut [0; 4]))
    }
}

/// Separator between digit groups of [`SizeFormat::Bytes`] and of large fixed-unit
/// values: U+202F NARROW NO-BREAK SPACE. It is locale independent, never wraps and
/// cannot be confused with the space before the unit.
pub const GROUP_SEPARATOR: char = '\u{202f}';

/// Sizes up to here (1 PiB) are what the width samples are measured for.
const MAX_SHOWN: u64 = 1 << 50;

/// How byte sizes are shown everywhere in the UI (`general.size_units`).
///
/// Unknown values in the config file fall back to [`SizeFormat::AutoIec`]; the
/// former values `iec` and `si` are still read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SizeFormat {
    /// Binary units chosen by magnitude: B, KiB, MiB, GiB, TiB, PiB. Also the
    /// fallback for unknown values.
    #[default]
    AutoIec,
    /// Decimal units chosen by magnitude: B, kB, MB, GB, TB, PB.
    AutoSi,
    /// The exact byte count with grouped digits: "1 234 567 B".
    Bytes,
    /// Always KiB.
    FixedKib,
    /// Always MiB.
    FixedMib,
    /// Always GiB.
    FixedGib,
}

impl SizeFormat {
    /// Every format, in the order of the settings choice list.
    pub const ALL: [Self; 6] = [
        Self::AutoIec,
        Self::AutoSi,
        Self::Bytes,
        Self::FixedKib,
        Self::FixedMib,
        Self::FixedGib,
    ];

    /// The value stored in the config file.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AutoIec => "auto_iec",
            Self::AutoSi => "auto_si",
            Self::Bytes => "bytes",
            Self::FixedKib => "fixed_kib",
            Self::FixedMib => "fixed_mib",
            Self::FixedGib => "fixed_gib",
        }
    }

    /// Parses a config value; the former `iec` and `si` are accepted, anything
    /// unknown is `None`.
    pub fn from_config_str(value: &str) -> Option<Self> {
        Some(match value {
            "auto_iec" | "iec" => Self::AutoIec,
            "auto_si" | "si" => Self::AutoSi,
            "bytes" => Self::Bytes,
            "fixed_kib" => Self::FixedKib,
            "fixed_mib" => Self::FixedMib,
            "fixed_gib" => Self::FixedGib,
            _ => return None,
        })
    }

    /// Render `bytes`.
    ///
    /// * Automatic formats pick the largest unit that keeps the value at 1 or
    ///   more, with 3 significant digits (`1.43 MiB`, `14.3 MiB`, `143 MiB`).
    /// * [`Self::Bytes`] groups the digits by three: `1 234 567 B`.
    /// * Fixed formats always use their unit: 2 decimals below 100, 1 decimal from
    ///   100 on, digit groups from 1000 on (`0.01 GiB`, `1 234.5 MiB`). A non-zero
    ///   size that would show as 0.00 is written `<0.01 MiB`; zero is `0 MiB`.
    pub fn format(self, bytes: u64) -> String {
        self.format_with(bytes, decimal_separator())
    }

    /// [`SizeFormat::format`] with the given decimal separator.
    #[must_use]
    pub fn format_with(self, bytes: u64, separator: char) -> String {
        with_separator(self.format_plain(bytes), separator)
    }

    /// [`SizeFormat::format`] with `.`, for what programs and files read.
    #[must_use]
    pub fn format_plain(self, bytes: u64) -> String {
        match self {
            Self::AutoIec => format_human(bytes, 1024, &["B", "KiB", "MiB", "GiB", "TiB", "PiB"]),
            Self::AutoSi => format_human(bytes, 1000, &["B", "kB", "MB", "GB", "TB", "PB"]),
            Self::Bytes => format!("{} B", group_digits(&bytes.to_string())),
            Self::FixedKib => format_fixed(bytes, 1 << 10, "KiB"),
            Self::FixedMib => format_fixed(bytes, 1 << 20, "MiB"),
            Self::FixedGib => format_fixed(bytes, 1 << 30, "GiB"),
        }
    }

    /// Widest texts this format produces for sizes below 1 PiB, to size
    /// fixed-width columns (without folder-size decorations).
    pub fn width_samples(self) -> Vec<String> {
        match self {
            Self::AutoIec => ["888 B", "8.88 MiB", "88.8 MiB", "888 KiB", "1023 PiB"]
                .map(str::to_owned)
                .to_vec(),
            Self::AutoSi => ["888 B", "8.88 MB", "88.8 MB", "888 kB", "999 PB"]
                .map(str::to_owned)
                .to_vec(),
            Self::Bytes => vec![self.format(MAX_SHOWN), self.format(888_888_888)],
            Self::FixedKib => vec![self.format(MAX_SHOWN), self.format(888 << 10)],
            Self::FixedMib => vec![self.format(MAX_SHOWN), self.format(888 << 20)],
            Self::FixedGib => vec![self.format(MAX_SHOWN), self.format(888 << 30)],
        }
    }
}

impl Serialize for SizeFormat {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SizeFormat {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from_config_str(&value).unwrap_or_default())
    }
}

/// Binary units; the same as `SizeFormat::AutoIec.format`.
pub fn format_size(bytes: u64) -> String {
    SizeFormat::AutoIec.format(bytes)
}

/// Decimal units (`kB`, `MB`); the same as `SizeFormat::AutoSi.format`.
pub fn format_size_si(bytes: u64) -> String {
    SizeFormat::AutoSi.format(bytes)
}

/// Binary units; the same as `SizeFormat::AutoIec.format`.
pub fn format_size_iec(bytes: u64) -> String {
    SizeFormat::AutoIec.format(bytes)
}

#[allow(clippy::cast_precision_loss)]
fn format_human(bytes: u64, base: u64, units: &[&str]) -> String {
    if bytes < base {
        return format!("{bytes} {}", units[0]);
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= base as f64 && unit + 1 < units.len() {
        value /= base as f64;
        unit += 1;
    }
    if value >= 100.0 {
        format!("{value:.0} {}", units[unit])
    } else if value >= 10.0 {
        format!("{value:.1} {}", units[unit])
    } else {
        format!("{value:.2} {}", units[unit])
    }
}

#[allow(clippy::cast_precision_loss)]
fn format_fixed(bytes: u64, unit_bytes: u64, unit: &str) -> String {
    if bytes == 0 {
        return format!("0 {unit}");
    }
    let value = bytes as f64 / unit_bytes as f64;
    let two = format!("{value:.2}");
    if two == "0.00" {
        return format!("<0.01 {unit}");
    }
    // "99.996" rounds to "100.00": decide on the rounded text.
    let text = if two.starts_with("100.") || value >= 100.0 {
        format!("{value:.1}")
    } else {
        two
    };
    let (int, frac) = text.split_once('.').unwrap_or((&text, ""));
    format!("{}.{frac} {unit}", group_digits(int))
}

fn group_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(GROUP_SEPARATOR);
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: char = GROUP_SEPARATOR;

    fn sep(text: &str) -> String {
        text.replace('_', &S.to_string())
    }

    #[test]
    fn auto_iec_boundaries() {
        let f = |b| SizeFormat::AutoIec.format(b);
        assert_eq!(f(0), "0 B");
        assert_eq!(f(1023), "1023 B");
        assert_eq!(f(1024), "1.00 KiB");
        assert_eq!(f(1500), "1.46 KiB");
        assert_eq!(f(10 * 1024), "10.0 KiB");
        assert_eq!(f(100 * 1024), "100 KiB");
        assert_eq!(f(1_500_000), "1.43 MiB");
        assert_eq!(f(1 << 30), "1.00 GiB");
        assert_eq!(f(1 << 50), "1.00 PiB");
        assert_eq!(f(u64::MAX), "16384 PiB");
    }

    #[test]
    fn auto_si_boundaries() {
        let f = |b| SizeFormat::AutoSi.format(b);
        assert_eq!(f(999), "999 B");
        assert_eq!(f(1000), "1.00 kB");
        assert_eq!(f(1_500_000), "1.50 MB");
        assert_eq!(f(12_345_678), "12.3 MB");
        assert_eq!(f(999_000_000_000), "999 GB");
        assert_eq!(f(u64::MAX), "18447 PB");
    }

    #[test]
    fn bytes_groups_digits() {
        let f = |b| SizeFormat::Bytes.format(b);
        assert_eq!(f(0), "0 B");
        assert_eq!(f(999), "999 B");
        assert_eq!(f(1000), sep("1_000 B"));
        assert_eq!(f(1_500_000), sep("1_500_000 B"));
        assert_eq!(f(1_234_567), sep("1_234_567 B"));
        assert_eq!(f(u64::MAX), sep("18_446_744_073_709_551_615 B"));
    }

    #[test]
    fn fixed_units_rounding_and_boundaries() {
        let mib = |b| SizeFormat::FixedMib.format(b);
        assert_eq!(mib(0), "0 MiB");
        assert_eq!(mib(1), "<0.01 MiB");
        assert_eq!(mib(5_242), "<0.01 MiB");
        assert_eq!(mib(10_486), "0.01 MiB");
        assert_eq!(mib(1_500_000), "1.43 MiB");
        assert_eq!(mib(1 << 20), "1.00 MiB");
        assert_eq!(mib(99 << 20), "99.00 MiB");
        assert_eq!(mib(100 << 20), "100.0 MiB");
        // 99.996 MiB rounds up to 100: one decimal, not "100.00".
        assert_eq!(mib((100 << 20) - 1000), "100.0 MiB");
        assert_eq!(mib(999 << 20), "999.0 MiB");
        assert_eq!(mib((1234 << 20) + (1 << 19)), sep("1_234.5 MiB"));
        let gib = |b| SizeFormat::FixedGib.format(b);
        assert_eq!(gib(1_500_000), "<0.01 GiB");
        assert_eq!(gib(10_737_419), "0.01 GiB");
        assert_eq!(gib(3 << 30), "3.00 GiB");
        let kib = |b| SizeFormat::FixedKib.format(b);
        assert_eq!(kib(1), "<0.01 KiB");
        assert_eq!(kib(1500), "1.46 KiB");
        assert_eq!(kib(1 << 30), sep("1_048_576.0 KiB"));
    }

    #[test]
    fn fixed_units_u64_max() {
        assert_eq!(
            SizeFormat::FixedGib.format(u64::MAX),
            sep("17_179_869_184.0 GiB")
        );
        assert_eq!(
            SizeFormat::FixedMib.format(u64::MAX),
            sep("17_592_186_044_416.0 MiB")
        );
        assert_eq!(
            SizeFormat::FixedKib.format(u64::MAX),
            sep("18_014_398_509_481_984.0 KiB")
        );
    }

    #[test]
    fn sizes_take_the_decimal_separator_and_keep_the_groups() {
        assert_eq!(SizeFormat::AutoIec.format_with(1500, ','), "1,46 KiB");
        assert_eq!(SizeFormat::AutoIec.format_with(12, ','), "12 B");
        assert_eq!(SizeFormat::FixedMib.format_with(1, ','), "<0,01 MiB");
        assert_eq!(
            SizeFormat::FixedKib.format_with(1 << 30, ','),
            sep("1_048_576,0 KiB")
        );
        assert_eq!(
            SizeFormat::Bytes.format_with(1_234_567, ','),
            sep("1_234_567 B")
        );
        assert_eq!(SizeFormat::AutoIec.format_plain(1500), "1.46 KiB");
    }

    #[test]
    fn width_samples_cover_the_widest_output() {
        for format in SizeFormat::ALL {
            let samples = format.width_samples();
            for bytes in [0, 1, 999, 1 << 20, 1_234_567_890, (1 << 50) - 1] {
                let text = format.format(bytes);
                let widest = samples.iter().map(|s| s.chars().count()).max().unwrap_or(0);
                assert!(text.chars().count() <= widest, "{format:?} {bytes}: {text}");
            }
        }
    }

    #[test]
    fn group_digits_edges() {
        assert_eq!(group_digits("1"), "1");
        assert_eq!(group_digits("123"), "123");
        assert_eq!(group_digits("1234"), sep("1_234"));
        assert_eq!(group_digits("123456"), sep("123_456"));
    }

    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct Holder {
        units: SizeFormat,
    }

    #[test]
    fn serde_accepts_old_values_and_falls_back() {
        let read = |v: &str| {
            toml::from_str::<Holder>(&format!("units = \"{v}\""))
                .unwrap()
                .units
        };
        assert_eq!(read("iec"), SizeFormat::AutoIec);
        assert_eq!(read("si"), SizeFormat::AutoSi);
        assert_eq!(read("bytes"), SizeFormat::Bytes);
        assert_eq!(read("fixed_mib"), SizeFormat::FixedMib);
        assert_eq!(read("nonsense"), SizeFormat::AutoIec);
    }

    #[test]
    fn toml_round_trip_and_as_str_match_serde() {
        for format in SizeFormat::ALL {
            let text = toml::to_string(&Holder { units: format }).unwrap();
            assert_eq!(text.trim(), format!("units = \"{}\"", format.as_str()));
            assert_eq!(toml::from_str::<Holder>(&text).unwrap().units, format);
        }
    }
}
