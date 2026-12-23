//! The X authority file (`Xauthority`), read so a resolved login's display can be opened with that
//! login's cookie without changing this process's environment. Plain code, tested on every OS.
//!
//! The file is a list of entries, each five fields: a big-endian `u16` family, then four
//! length-prefixed byte strings (address, display number, auth name, auth data).

/// `FamilyLocal`: a Unix-socket display on this host (address = host name).
pub const FAMILY_LOCAL: u16 = 256;
/// `FamilyWild`: matches any address.
pub const FAMILY_WILD: u16 = 65535;

/// One entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub family: u16,
    pub address: Vec<u8>,
    /// The display number as text (`"0"`), or empty for any display.
    pub number: Vec<u8>,
    pub name: Vec<u8>,
    pub data: Vec<u8>,
}

/// Every whole entry in `bytes`; a truncated last entry is ignored.
#[must_use]
pub fn parse(bytes: &[u8]) -> Vec<Entry> {
    fn take<'a>(b: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (b.get(..n)?, b.get(n..)?);
        *b = rest;
        Some(head)
    }
    fn u16_be(b: &mut &[u8]) -> Option<u16> {
        take(b, 2).map(|h| u16::from_be_bytes([h[0], h[1]]))
    }
    fn field(b: &mut &[u8]) -> Option<Vec<u8>> {
        let n = u16_be(b)?;
        take(b, usize::from(n)).map(<[u8]>::to_vec)
    }
    let mut b = bytes;
    let mut out = Vec::new();
    while !b.is_empty() {
        let entry = (|| {
            Some(Entry {
                family: u16_be(&mut b)?,
                address: field(&mut b)?,
                number: field(&mut b)?,
                name: field(&mut b)?,
                data: field(&mut b)?,
            })
        })();
        match entry {
            Some(e) => out.push(e),
            None => break,
        }
    }
    out
}

/// The `(name, data)` of the first entry for this display: the same family and address (or a
/// wildcard), the same display number (or any), and a protocol the server takes
/// (`MIT-MAGIC-COOKIE-1`).
#[must_use]
pub fn find(entries: &[Entry], family: u16, address: &[u8], display: u16) -> Option<(Vec<u8>, Vec<u8>)> {
    let number = display.to_string().into_bytes();
    entries
        .iter()
        .find(|e| {
            (e.family == FAMILY_WILD || (e.family == family && e.address == address))
                && (e.number.is_empty() || e.number == number)
                && e.name == b"MIT-MAGIC-COOKIE-1"
        })
        .map(|e| (e.name.clone(), e.data.clone()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn entry(family: u16, address: &[u8], number: &[u8], name: &[u8], data: &[u8]) -> Vec<u8> {
        let mut out = family.to_be_bytes().to_vec();
        for f in [address, number, name, data] {
            out.extend(u16::try_from(f.len()).unwrap().to_be_bytes());
            out.extend(f);
        }
        out
    }

    #[test]
    fn entries_parse_and_the_right_cookie_is_found() {
        let mut file = entry(FAMILY_LOCAL, b"other-host", b"0", b"MIT-MAGIC-COOKIE-1", &[1; 16]);
        file.extend(entry(FAMILY_LOCAL, b"vm", b"1", b"MIT-MAGIC-COOKIE-1", &[2; 16]));
        file.extend(entry(FAMILY_LOCAL, b"vm", b"0", b"XDM-AUTHORIZATION-1", &[3; 16]));
        file.extend(entry(FAMILY_LOCAL, b"vm", b"0", b"MIT-MAGIC-COOKIE-1", &[4; 16]));
        file.extend([0, 1, 0]); // a truncated tail is ignored
        let entries = parse(&file);
        assert_eq!(entries.len(), 4);
        assert_eq!(find(&entries, FAMILY_LOCAL, b"vm", 0), Some((b"MIT-MAGIC-COOKIE-1".to_vec(), vec![4; 16])));
        assert_eq!(find(&entries, FAMILY_LOCAL, b"vm", 1).map(|(_, d)| d), Some(vec![2; 16]));
        assert_eq!(find(&entries, FAMILY_LOCAL, b"vm", 2), None);
    }

    #[test]
    fn a_wildcard_entry_matches_any_address_and_display() {
        let entries = parse(&entry(FAMILY_WILD, b"", b"", b"MIT-MAGIC-COOKIE-1", &[9; 16]));
        assert_eq!(find(&entries, FAMILY_LOCAL, b"anything", 7).map(|(_, d)| d), Some(vec![9; 16]));
        assert_eq!(parse(&[]), Vec::new());
    }
}
