//! Setup carries the app at its end: [setup program][app bytes][app length: u64 little-endian][MAGIC].
//! Used by Setup to install and by the app to update itself from a downloaded Setup.

pub const MAGIC: &[u8; 8] = b"PTRUSTPL";

/// The app inside a Setup file, or None if it doesn't carry one.
pub fn app_in(setup: &[u8]) -> Option<&[u8]> {
    let end = setup.len().checked_sub(16)?;
    if &setup[setup.len() - 8..] != MAGIC {
        return None;
    }
    let len = u64::from_le_bytes(setup[end..end + 8].try_into().ok()?) as usize;
    (len > 0 && len <= end).then(|| &setup[end - len..end])
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_the_app() {
        let mut s = b"setup-program".to_vec();
        s.extend_from_slice(b"APP");
        s.extend_from_slice(&3u64.to_le_bytes());
        s.extend_from_slice(super::MAGIC);
        assert_eq!(super::app_in(&s), Some(&b"APP"[..]));
        assert_eq!(super::app_in(b"too short"), None);
        s[5] ^= 1;                                   // the setup part may be anything
        assert_eq!(super::app_in(&s), Some(&b"APP"[..]));
        let n = s.len();
        s[n - 9] = 0xff;                             // a length longer than the file
        assert_eq!(super::app_in(&s), None);
    }
}
