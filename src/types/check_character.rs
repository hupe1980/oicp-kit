//! The check characters of a contract id: ISO 15118-1 / eMI3 for the 14-character ISO body,
//! DIN SPEC 91286 for the 11-character DIN body.
//!
//! An algorithm of this shape is either exactly right or silently wrong, so the tests pin it to
//! the vectors two independent implementations publish (go-mobilityid, mobilityid) rather than to
//! a re-derivation.

const ALPHABET: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";

/// The ISO 15118-1 / eMI3 check character of a 14-character body, case-insensitive.
///
/// Each of `0–9A–Z` encodes a 2×2 matrix: one row over GF(2), one over GF(3). Position `i` is
/// multiplied by `P1^(i+1)` and `P2^(i+1)`; the GF(3) sum by `-P2^-15`; the result decodes back
/// to a character through the same table. `None` for a body of another length or alphabet.
pub(crate) fn iso(body: &[u8]) -> Option<char> {
    // Code `x` encodes (x & 1, x >> 1 & 1) over GF(2) and (x >> 2 & 3, x >> 4) over GF(3).
    const CODE: [u8; 36] = [
        0, 16, 32, 4, 20, 36, 8, 24, 40, 2, 18, 34, 6, 22, 38, 10, 26, 42, 1, 17, 33, 5, 21, 37, 9, 25, 41,
        3, 19, 35, 7, 23, 39, 11, 27, 43,
    ];
    const P1: [[u32; 2]; 2] = [[0, 1], [1, 1]];
    const P2: [[u32; 2]; 2] = [[0, 1], [1, 2]];
    const NEG_P2_INV_15: [[u32; 2]; 2] = [[0, 2], [2, 1]];

    fn times(v: [u32; 2], m: [[u32; 2]; 2], modulus: u32) -> [u32; 2] {
        [(v[0] * m[0][0] + v[1] * m[1][0]) % modulus, (v[0] * m[0][1] + v[1] * m[1][1]) % modulus]
    }

    if body.len() != 14 {
        return None;
    }
    let (mut p1, mut p2) = (P1, P2);
    let (mut t1, mut t2) = ([0u32; 2], [0u32; 2]);
    for &c in body {
        let x = u32::from(CODE[index(c)?]);
        let q = times([x & 1, (x >> 1) & 1], p1, 2);
        let r = times([(x >> 2) & 3, x >> 4], p2, 3);
        t1 = [(t1[0] + q[0]) % 2, (t1[1] + q[1]) % 2];
        t2 = [(t2[0] + r[0]) % 3, (t2[1] + r[1]) % 3];
        p1 = [times(p1[0], P1, 2), times(p1[1], P1, 2)];
        p2 = [times(p2[0], P2, 3), times(p2[1], P2, 3)];
    }
    let t2 = times(t2, NEG_P2_INV_15, 3);
    let code = t1[0] | t1[1] << 1 | t2[0] << 2 | t2[1] << 4;
    CODE.iter().position(|x| u32::from(*x) == code).map(|i| char::from(ALPHABET[i]))
}

/// The DIN SPEC 91286 check digit of an 11-character body, case-insensitive: digits weigh one
/// power of two, letters (10–35) two, summed mod 11, with `X` for 10.
pub(crate) fn din(body: &[u8]) -> Option<char> {
    if body.len() != 11 {
        return None;
    }
    let (mut sum, mut exponent) = (0u64, 0u32);
    for &c in body {
        let value = u64::try_from(index(c)?).ok()?;
        if value < 10 {
            sum += value << exponent;
            exponent += 1;
        } else {
            sum += ((value / 10) << exponent) + ((value % 10) << (exponent + 1));
            exponent += 2;
        }
    }
    match sum % 11 {
        10 => Some('X'),
        d => char::from_digit(u32::try_from(d).ok()?, 10),
    }
}

fn index(c: u8) -> Option<usize> {
    ALPHABET.iter().position(|a| *a == c.to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso_matches_the_published_vectors() {
        for (body, check) in [
            ("NN123ABCDEFGHI", 'T'),
            ("FRXYZ123456789", '2'),
            ("ITA1B2C3E4F5G6", '4'),
            ("ESZU8WOX834H1D", 'R'),
            ("PT73902837ABCZ", 'Z'),
            ("DE83DUIEN83QGZ", 'D'),
            ("DE83DUIEN83ZGQ", 'M'),
            ("DE8AA001234567", '0'),
            ("NLTNM000122045", 'U'),
            ("NLTNM000722345", 'X'),
            ("NLTNMC00122045", 'K'),
            ("DE8AACA2B3C4D5", 'L'),
        ] {
            assert_eq!(iso(body.as_bytes()), Some(check), "{body}");
            assert_eq!(iso(body.to_ascii_lowercase().as_bytes()), Some(check), "{body} lower case");
        }
    }

    #[test]
    fn iso_detects_a_transposition() {
        // What a weighted sum would miss, and why the algorithm is a matrix product.
        assert_ne!(iso(b"DE83DUIEN83QGZ"), iso(b"DE83DUIEN83ZGQ"));
    }

    #[test]
    fn din_matches_the_published_vectors() {
        for (body, check) in [
            ("INTNM000071", '9'),
            ("INTNM000110", 'X'),
            ("INTNM000124", '0'),
            ("INTNM000114", '6'),
            ("INTNM000191", '5'),
            ("NLTNM012204", '5'),
            ("NLTNM122045", '0'),
        ] {
            assert_eq!(din(body.as_bytes()), Some(check), "{body}");
        }
    }

    #[test]
    fn a_wrong_length_or_alphabet_has_no_check_character() {
        assert_eq!(iso(b"TOOSHORT"), None);
        assert_eq!(iso(b"DE8AA00123456!"), None);
        assert_eq!(din(b"SHORT"), None);
        assert_eq!(din(b"NLTNM01220!"), None);
    }
}
