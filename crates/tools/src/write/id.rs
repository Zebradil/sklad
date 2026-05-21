//! 12-char Crockford-style base32 identifier generator for `🆔` task markers.

const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

pub fn nanoid12() -> Result<String, getrandom::Error> {
    let mut buf = [0u8; 12];
    getrandom::getrandom(&mut buf)?;
    let mut out = String::with_capacity(12);
    for &b in &buf {
        out.push(ALPHABET[(b as usize) & 0b1_1111] as char);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanoid_is_12_chars() {
        let id = nanoid12().unwrap();
        assert_eq!(id.len(), 12);
        for c in id.chars() {
            assert!(ALPHABET.contains(&(c as u8)), "unexpected char {c}");
        }
    }

    #[test]
    fn nanoid_distinct() {
        let a = nanoid12().unwrap();
        let b = nanoid12().unwrap();
        assert_ne!(a, b);
    }
}
