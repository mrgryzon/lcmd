use std::io::Read;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How the local time zone differs from UTC at a Unix time, in seconds
/// (positive east of Greenwich). Core has no time zone database; the
/// application installs one with [`set_local_utc_offset`].
static LOCAL_UTC_OFFSET: std::sync::OnceLock<fn(i64) -> i32> = std::sync::OnceLock::new();

/// Installs the function that tells the local UTC offset at a Unix time.
///
/// ZIP stores times as MS-DOS date and time fields, which every other tool
/// (Info-ZIP, 7-Zip, Ark, file-roller) reads and writes as **local** time.
/// Without a provider the offset is zero, i.e. UTC, which is what the
/// headless tests and the Windows build of core use. Only the first call
/// has an effect.
pub fn set_local_utc_offset(provider: fn(i64) -> i32) {
    let _ = LOCAL_UTC_OFFSET.set(provider);
}

pub fn local_utc_offset(unix_seconds: i64) -> i64 {
    LOCAL_UTC_OFFSET
        .get()
        .map_or(0, |provider| i64::from(provider(unix_seconds)))
}

/// The time of MS-DOS date and time fields (as FAT directory entries store them:
/// local wall clock time, two-second resolution), or `None` for a zero or
/// impossible date.
pub fn dos_local_time(date: u16, time: u16) -> Option<SystemTime> {
    wall_time(dos_wall_seconds(date, time)?, local_utc_offset)
}

/// The time at which the clock of a zone showed `wall` (seconds since the Unix
/// epoch if it were UTC). `offset` tells the zone's offset at a Unix time; asking
/// twice covers a change between winter and summer time. `None` before 1970.
pub fn wall_time(wall: i64, offset: impl Fn(i64) -> i64) -> Option<SystemTime> {
    let guess = wall.saturating_sub(offset(wall));
    let seconds = wall.saturating_sub(offset(guess));
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}

/// The time of an exFAT timestamp: MS-DOS date and time fields in one 32-bit
/// value (date in the high half), a 10 ms increment (0–199, added to the
/// two-second time; larger values are ignored) and a UTC offset byte (bit 7
/// says it is valid; bits 0–6 are a signed count of 15-minute steps). With a
/// valid offset the fields are the wall clock time of that offset; without
/// one they are local time, as on FAT. `None` for a zero or impossible date.
pub fn exfat_time(timestamp: u32, ten_ms: u8, utc_offset: u8) -> Option<SystemTime> {
    let date = u16::try_from(timestamp >> 16).ok()?;
    let time = u16::try_from(timestamp & 0xFFFF).ok()?;
    let base = if utc_offset & 0x80 == 0 {
        dos_local_time(date, time)?
    } else {
        // Sign-extend the 7-bit offset.
        let steps = i64::from(((utc_offset << 1).cast_signed()) >> 1);
        let seconds = dos_wall_seconds(date, time)?.saturating_sub(steps * 15 * 60);
        UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))?
    };
    let extra = if ten_ms < 200 {
        Duration::from_millis(u64::from(ten_ms) * 10)
    } else {
        Duration::ZERO
    };
    base.checked_add(extra)
}

/// Seconds since the Unix epoch of MS-DOS date and time fields read as UTC
/// (the wall clock time), or `None` for a zero or impossible date.
pub fn dos_wall_seconds(date: u16, time: u16) -> Option<i64> {
    let year = 1980 + i64::from(date >> 9);
    let month = u8::try_from((date >> 5) & 0x0F).ok()?;
    let day = u8::try_from(date & 0x1F).ok()?;
    let hour = i64::from(time >> 11);
    let minute = i64::from((time >> 5) & 0x3F);
    let second = i64::from(time & 0x1F) * 2;
    if date == 0
        || !(1..=12).contains(&month)
        || day == 0
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    Some(
        days_from_civil(year, month, day)
            .saturating_mul(86_400)
            .saturating_add(hour * 3_600 + minute * 60 + second),
    )
}

/// The MS-DOS date and time fields of `time` in local wall clock time, as FAT
/// directory entries store them, with the hundredths of a second FAT keeps for
/// creation times (0–199: the odd second and the hundredths). The time field
/// has two-second resolution (truncated); times before 1980 become 1980-01-01
/// 00:00:00 and times after 2107 2107-12-31 23:59:58.
pub fn dos_local_fields(time: SystemTime) -> (u16, u16, u8) {
    dos_fields_at(time, local_utc_offset)
}

/// The exFAT timestamp fields of `time` as Windows writes them: the
/// timestamp (MS-DOS date in the high half, time in the low half) in the wall
/// clock time of the local zone, the 10 ms increment (0–199) and the UTC
/// offset byte of that zone with its valid bit (in 15-minute steps, the zone's
/// offset rounded down to one; clamped to −16:00…+15:45), so that
/// [`exfat_time`] reads `time` back to the hundredth of a second.
pub fn exfat_local_fields(time: SystemTime) -> (u32, u8, u8) {
    exfat_fields_at(time, local_utc_offset)
}

pub fn exfat_fields_at(time: SystemTime, offset: impl Fn(i64) -> i64) -> (u32, u8, u8) {
    let utc = time.duration_since(UNIX_EPOCH).map_or(0, |since| {
        i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
    });
    let steps = offset(utc).div_euclid(15 * 60).clamp(-64, 63);
    let (date, clock, hundredths) = dos_fields_at(time, |_| steps * 15 * 60);
    // `steps` fits in seven bits.
    let byte = 0x80 | (i8::try_from(steps).unwrap_or(0).cast_unsigned() & 0x7F);
    ((u32::from(date) << 16) | u32::from(clock), hundredths, byte)
}

pub const fn dos_date(year: u16, month: u16, day: u16) -> u16 {
    ((year - 1980) << 9) | (month << 5) | day
}

pub const fn dos_time(hour: u16, minute: u16, second: u16) -> u16 {
    (hour << 11) | (minute << 5) | (second / 2)
}

pub fn dos_fields_at(time: SystemTime, offset: impl Fn(i64) -> i64) -> (u16, u16, u8) {
    const FIRST: (u16, u16, u8) = (dos_date(1980, 1, 1), 0, 0);
    const LAST: (u16, u16, u8) = (dos_date(2107, 12, 31), dos_time(23, 59, 58), 199);
    let Ok(since) = time.duration_since(UNIX_EPOCH) else {
        return FIRST;
    };
    let utc = i64::try_from(since.as_secs()).unwrap_or(i64::MAX);
    let local = utc.saturating_add(offset(utc));
    if local < days_from_civil(1980, 1, 1) * 86_400 {
        return FIRST;
    }
    if local >= days_from_civil(2108, 1, 1) * 86_400 {
        return LAST;
    }
    let (year, month, day) = civil_from_days(local.div_euclid(86_400));
    let seconds = local.rem_euclid(86_400);
    let field = |value: i64| u16::try_from(value).unwrap_or(0);
    let date = dos_date(year, u16::from(month), u16::from(day));
    let time = dos_time(
        field(seconds / 3_600),
        field((seconds % 3_600) / 60),
        field(seconds % 60),
    );
    let odd = u8::try_from(local.rem_euclid(2)).unwrap_or(0);
    let hundredths = odd * 100 + u8::try_from(since.subsec_millis() / 10).unwrap_or(0);
    (date, time, hundredths)
}

pub fn zip_timestamp(time: SystemTime) -> zip::DateTime {
    zip_timestamp_at(time, local_utc_offset)
}

pub fn zip_timestamp_at(time: SystemTime, offset: impl Fn(i64) -> i64) -> zip::DateTime {
    let utc = i64::try_from(
        time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX);
    // The DOS fields hold the wall clock time of the local zone.
    let seconds = u64::try_from(utc.saturating_add(offset(utc))).unwrap_or(0);
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let seconds = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    zip::DateTime::from_date_and_time(
        year,
        month,
        day,
        (seconds / 3_600) as u8,
        ((seconds % 3_600) / 60) as u8,
        (seconds % 60) as u8,
    )
    .unwrap_or_default()
}

pub fn civil_from_days(days_since_epoch: i64) -> (u16, u8, u8) {
    let z = days_since_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    (
        u16::try_from(year).unwrap_or(1980),
        u8::try_from(month).unwrap_or(1),
        u8::try_from(day).unwrap_or(1),
    )
}

pub fn days_from_civil(year: i64, month: u8, day: u8) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = i64::from(month);
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The modification time of a ZIP member: the exact UTC time of the
/// extended timestamp field when there is one, else the DOS time read as local
/// time.
pub fn zip_item_modified<R: Read>(item: &zip::read::ZipFile<'_, R>) -> Option<SystemTime> {
    item.extra_data_fields()
        .find_map(|field| match field {
            zip::extra_fields::ExtraField::ExtendedTimestamp(stamp) => stamp.mod_time(),
            _ => None,
        })
        .map(|seconds| UNIX_EPOCH + Duration::from_secs(u64::from(seconds)))
        .or_else(|| item.last_modified().and_then(zip_datetime))
}

pub fn zip_datetime(datetime: zip::DateTime) -> Option<SystemTime> {
    zip_datetime_at(datetime, local_utc_offset)
}

pub fn zip_datetime_at(datetime: zip::DateTime, offset: impl Fn(i64) -> i64) -> Option<SystemTime> {
    let days = days_from_civil(i64::from(datetime.year()), datetime.month(), datetime.day());
    let local = days
        .saturating_mul(86_400)
        .saturating_add(i64::from(datetime.hour()) * 3_600)
        .saturating_add(i64::from(datetime.minute()) * 60)
        .saturating_add(i64::from(datetime.second()));
    // The fields are local wall clock time: find the UTC time it was in the
    // zone that was in effect then (one refinement step covers daylight
    // saving changes).
    let guess = local.saturating_sub(offset(local));
    let seconds = local.saturating_sub(offset(guess));
    if seconds < 0 {
        return UNIX_EPOCH.checked_sub(Duration::from_secs(seconds.unsigned_abs()));
    }
    UNIX_EPOCH.checked_add(Duration::from_secs(u64::try_from(seconds).ok()?))
}
