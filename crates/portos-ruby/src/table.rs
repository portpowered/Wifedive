//! A generated table searched in place: one header line, then lines of
//! `key\tvalue` sorted by the key's bytes. A lookup is a binary search over
//! byte offsets, so it touches a few pages of read-only data and copies nothing.

use std::cmp::Ordering;

/// The table bytes are not what the generator writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Corrupt;

#[derive(Debug)]
pub(crate) struct Table {
    body: &'static [u8],
    longest: usize,
}

impl Table {
    /// Checks the header `#echo-ruby <name> 1 <entries> <longest key>` and
    /// that the body ends a line. The body itself is read only by lookups.
    pub(crate) fn parse(name: &str, data: &'static [u8]) -> Result<Self, Corrupt> {
        let end = data.iter().position(|&byte| byte == b'\n').ok_or(Corrupt)?;
        let header = std::str::from_utf8(data.get(..end).ok_or(Corrupt)?).map_err(|_| Corrupt)?;
        let fields: Vec<&str> = header.split(' ').collect();
        let [magic, table, version, entries, longest] = fields.as_slice() else {
            return Err(Corrupt);
        };
        if *magic != "#echo-ruby" || *table != name || *version != "1" {
            return Err(Corrupt);
        }
        entries.parse::<usize>().map_err(|_| Corrupt)?;
        let longest = longest.parse::<usize>().map_err(|_| Corrupt)?;
        let body = data.get(end + 1..).ok_or(Corrupt)?;
        if body.last().is_some_and(|&byte| byte != b'\n') {
            return Err(Corrupt);
        }
        Ok(Self { body, longest })
    }

    /// The most characters any key has.
    pub(crate) fn longest(&self) -> usize {
        self.longest
    }

    /// The value stored for `key`, if the table has it.
    pub(crate) fn get(&self, key: &[u8]) -> Result<Option<&'static [u8]>, Corrupt> {
        let body = self.body;
        let (mut low, mut high) = (0, body.len());
        while low < high {
            let middle = low + (high - low) / 2;
            let start = body
                .get(low..middle)
                .and_then(|before| before.iter().rposition(|&byte| byte == b'\n'))
                .map_or(low, |offset| low + offset + 1);
            let end = body
                .get(start..high)
                .and_then(|rest| rest.iter().position(|&byte| byte == b'\n'))
                .map(|offset| start + offset)
                .ok_or(Corrupt)?;
            let line = body.get(start..end).ok_or(Corrupt)?;
            let tab = line.iter().position(|&byte| byte == b'\t').ok_or(Corrupt)?;
            let (candidate, value) = line.split_at(tab);
            match candidate.cmp(key) {
                Ordering::Less => low = end + 1,
                Ordering::Greater => high = start,
                Ordering::Equal => return value.get(1..).map(Some).ok_or(Corrupt),
            }
        }
        Ok(None)
    }

    /// The value for `key` as UTF-8 text.
    pub(crate) fn get_str(&self, key: &str) -> Result<Option<&'static str>, Corrupt> {
        match self.get(key.as_bytes())? {
            Some(value) => std::str::from_utf8(value).map(Some).map_err(|_| Corrupt),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Corrupt, Table};

    const SAMPLE: &[u8] = "#echo-ruby t 1 4 2\na\t1\nab\t2\nb\t3\n寿司\t4\n".as_bytes();

    #[test]
    fn finds_every_key_and_nothing_else() {
        let table = Table::parse("t", SAMPLE).unwrap();
        assert_eq!(table.longest(), 2);
        for (key, value) in [("a", "1"), ("ab", "2"), ("b", "3"), ("寿司", "4")] {
            assert_eq!(table.get_str(key), Ok(Some(value)), "{key}");
        }
        for key in ["", "0", "aa", "abc", "c", "寿", "寿司屋"] {
            assert_eq!(table.get_str(key), Ok(None), "{key}");
        }
    }

    #[test]
    fn bad_headers_and_lines_are_corrupt() {
        for data in [
            &b"#echo-ruby t 2 1 1\na\t1\n"[..],
            b"#echo-ruby u 1 1 1\na\t1\n",
            b"#echo-ruby t 1 1\na\t1\n",
            b"#echo-ruby t 1 1 x\na\t1\n",
            b"#echo-ruby t 1 1 1\na\t1",
            b"no header",
        ] {
            assert_eq!(Table::parse("t", data).map(|_| ()), Err(Corrupt));
        }
        let table = Table::parse("t", b"#echo-ruby t 1 1 1\na\n").unwrap();
        assert_eq!(table.get(b"a"), Err(Corrupt));
        let table = Table::parse("t", b"#echo-ruby t 1 1 1\na\t\xff\n").unwrap();
        assert_eq!(table.get_str("a"), Err(Corrupt));
        let empty = Table::parse("t", b"#echo-ruby t 1 0 0\n").unwrap();
        assert_eq!(empty.get(b"a"), Ok(None));
    }
}
