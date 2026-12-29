//! Bytes as hexadecimal text, for the crates that write or read it. It
//! writes two lowercase digits per byte, and reads digits of either case.

use std::fmt;

/// `bytes` as lowercase hexadecimal, two digits per byte.
pub fn hex(bytes: &[u8]) -> String {
    Hex(bytes).to_string()
}

/// Writes its bytes as [`hex()`] does, for a `Display` or `Debug` that should
/// not allocate.
#[derive(Clone, Copy)]
pub struct Hex<'a>(pub &'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

impl fmt::Debug for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// The bytes that `text` writes in hexadecimal, digits of either case, or
/// `None` when it has an odd length or anything other than a digit.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    (pairs.iter())
        .map(|&[high, low]| Some((digit(high)? << 4) | digit(low)?))
        .collect()
}

fn digit(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_lowercase_and_reads_both_cases() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff];
        assert_eq!(hex(&bytes), "000fa5ff");
        assert_eq!(format!("{}", Hex(&bytes)), "000fa5ff");
        assert_eq!(format!("{:?}", Hex(&bytes)), "000fa5ff");
        assert_eq!(hex(&[]), "");
        assert_eq!(unhex("000fa5ff"), Some(bytes.to_vec()));
        assert_eq!(unhex("000FA5FF"), Some(bytes.to_vec()));
        assert_eq!(unhex(""), Some(Vec::new()));
    }

    #[test]
    fn refuses_what_is_not_hex() {
        for bad in ["0", "abc", "0g", "+f", "-1", " 0", "é0", "é", "0x"] {
            assert_eq!(unhex(bad), None, "{bad}");
        }
    }
}
