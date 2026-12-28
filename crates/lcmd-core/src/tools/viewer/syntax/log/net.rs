//! IPv4, IPv6 and MAC addresses.

use super::super::scan::is_word;

/// The end of an address starting at `at`, if one does.
pub(crate) fn address(bytes: &[u8], at: usize) -> Option<usize> {
    let first = *bytes.get(at)?;
    if !(first.is_ascii_hexdigit() || first == b':') {
        return None;
    }
    let stop = address_end(bytes, at);
    (stop > at && is_address(&bytes[at..stop])).then_some(stop)
}

fn is_address_byte(byte: u8) -> bool {
    byte.is_ascii_hexdigit() || matches!(byte, b'.' | b':' | b'/')
}

/// The end of a run of address characters: hex digits, `.`, `:`, `/` (a
/// prefix length) and, after a colon, a port.
fn address_end(bytes: &[u8], from: usize) -> usize {
    // No address is longer than this (IPv6 with a prefix); bounds the work.
    let limit = bytes.len().min(from + 48);
    let mut at = from;
    while at < limit && is_address_byte(bytes[at]) {
        at += 1;
    }
    if at == limit && at < bytes.len() && is_address_byte(bytes[at]) {
        return from;
    }
    // A sentence's last dot or colon is not part of the address.
    while at > from && matches!(bytes[at - 1], b'.' | b':' | b'/') {
        at -= 1;
    }
    // The run must end at a word boundary.
    if at < bytes.len() && is_word(bytes[at]) {
        return from;
    }
    at
}

/// An IPv4 address (optionally with `:port` or `/prefix`), an IPv6 address
/// or a MAC address.
fn is_address(token: &[u8]) -> bool {
    let main_end = token
        .iter()
        .position(|&byte| byte == b'/')
        .unwrap_or(token.len());
    let (main, prefix) = token.split_at(main_end);
    if !prefix.is_empty()
        && (prefix.len() < 2 || prefix.len() > 4 || !prefix[1..].iter().all(u8::is_ascii_digit))
    {
        return false;
    }
    let dots = main.iter().copied().filter(|&byte| byte == b'.').count();
    let colons = main.iter().copied().filter(|&byte| byte == b':').count();
    if dots == 3 && colons <= 1 {
        let (host, port) = main
            .iter()
            .position(|&byte| byte == b':')
            .map_or((main, &[][..]), |colon| {
                (&main[..colon], &main[colon + 1..])
            });
        let mut groups = 0;
        let valid = host.split(|&byte| byte == b'.').all(|group| {
            groups += 1;
            !group.is_empty()
                && group.len() <= 3
                && group.iter().all(u8::is_ascii_digit)
                && group
                    .iter()
                    .fold(0_u16, |value, &digit| value * 10 + u16::from(digit - b'0'))
                    <= 255
        });
        return valid
            && groups == 4
            && (colons == 0 || (!port.is_empty() && port.iter().all(u8::is_ascii_digit)));
    }
    let hex = || {
        main.iter()
            .all(|&byte| byte.is_ascii_hexdigit() || byte == b':')
    };
    if dots == 0 && colons >= 5 {
        // IPv6 or MAC: hex groups; plain digits-only "12:34:56:..." is a time at most.
        return hex() && !main.ends_with(b":");
    }
    if dots == 0 && (2..=7).contains(&colons) {
        // Short IPv6 such as `::1` or `fe80::1`: needs `::`.
        return main.windows(2).any(|pair| pair == b"::") && hex();
    }
    false
}
