//! Geometry values, which the databases send as well-known binary, as readable text.

use std::fmt::Write;

/// `bytes` as well-known text (`POINT(1.5 2)`), or `None` when they are not a whole geometry.
/// MySQL puts the SRID in the four bytes before it; one that is not 0 is written first, as
/// `SRID=4326;POINT(…)`.
pub fn geometry_text(bytes: &[u8]) -> Option<String> {
    let whole = |bytes: &[u8]| {
        let mut reader = Reader { bytes, srid: None };
        let mut out = String::new();
        reader.geometry(&mut out, true, 0)?;
        reader.bytes.is_empty().then_some((reader.srid, out))
    };
    let (srid, text) = whole(bytes).or_else(|| {
        let (srid, rest) = bytes.split_first_chunk::<4>()?;
        let (inner, text) = whole(rest)?;
        Some((inner.or(Some(u32::from_le_bytes(*srid))), text))
    })?;
    Some(match srid {
        None | Some(0) => text,
        Some(srid) => format!("SRID={srid};{text}"),
    })
}

/// Whether `bytes` are a geometry with MySQL's SRID before it.
pub fn geometry_has_srid_first(bytes: &[u8]) -> bool {
    let mut reader = Reader { bytes, srid: None };
    let whole = reader.geometry(&mut String::new(), true, 0).is_some() && reader.bytes.is_empty();
    !whole && geometry_text(bytes).is_some()
}

/// The bytes of a geometry written as [`geometry_text`] shows it, or `None` when `text` is not
/// one. The SRID goes before it as MySQL wants it when `srid_first`, and otherwise inside it.
pub fn geometry_bytes(text: &str, srid_first: bool) -> Option<Vec<u8>> {
    let text = text.trim();
    let (srid, text) = match text.get(..5) {
        Some(head) if head.eq_ignore_ascii_case("SRID=") => {
            let (srid, rest) = text[5..].split_once(';')?;
            (srid.trim().parse().ok()?, rest)
        }
        _ => (0u32, text),
    };
    let mut out = if srid_first {
        srid.to_le_bytes().to_vec()
    } else {
        Vec::new()
    };
    let mut writer = Writer { text };
    writer.geometry(&mut out, 0, (srid != 0 && !srid_first).then_some(srid))?;
    writer.text.trim().is_empty().then_some(out)
}

/// Reads well-known text and writes little-endian binary.
struct Writer<'a> {
    text: &'a str,
}

impl Writer<'_> {
    fn geometry(&mut self, out: &mut Vec<u8>, depth: usize, srid: Option<u32>) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let name = self.word().to_ascii_uppercase();
        let mut kind = [
            "POINT",
            "LINESTRING",
            "POLYGON",
            "MULTIPOINT",
            "MULTILINESTRING",
            "MULTIPOLYGON",
            "GEOMETRYCOLLECTION",
        ]
        .iter()
        .zip(1u32..)
        .find_map(|(n, kind)| (*n == name).then_some(kind))?;
        let mut numbers = 2;
        let before = self.text;
        match self.word().to_ascii_uppercase().as_str() {
            "Z" => (kind, numbers) = (kind + 1000, 3),
            "M" => (kind, numbers) = (kind + 2000, 3),
            "ZM" => (kind, numbers) = (kind + 3000, 4),
            _ => self.text = before,
        }
        self.body(out, kind, numbers, depth, srid)
    }

    /// The part in parentheses of a geometry whose type is known.
    fn body(
        &mut self,
        out: &mut Vec<u8>,
        kind: u32,
        numbers: usize,
        depth: usize,
        srid: Option<u32>,
    ) -> Option<()> {
        out.push(1);
        let flag = if srid.is_some() { 0x2000_0000 } else { 0 };
        out.extend((kind | flag).to_le_bytes());
        out.extend(srid.map(u32::to_le_bytes).into_iter().flatten());
        match kind % 1000 {
            1 => {
                self.expect('(')?;
                self.point(out, numbers)?;
                self.expect(')')
            }
            2 => self.list(out, |w, out| w.point(out, numbers)),
            3 => self.list(out, |w, out| w.list(out, |w, out| w.point(out, numbers))),
            7 => self.list(out, |w, out| w.geometry(out, depth + 1, None)),
            // The parts of a MULTI… are not named; a point may go without its parentheses.
            4 => self.list(out, |w, out| {
                if w.text.trim_start().starts_with('(') {
                    return w.body(out, kind - 3, numbers, depth, None);
                }
                out.push(1);
                out.extend((kind - 3).to_le_bytes());
                w.point(out, numbers)
            }),
            _ => self.list(out, |w, out| w.body(out, kind - 3, numbers, depth, None)),
        }
    }

    fn point(&mut self, out: &mut Vec<u8>, numbers: usize) -> Option<()> {
        for _ in 0..numbers {
            self.text = self.text.trim_start();
            let end = self
                .text
                .find(|c: char| !(c.is_ascii_alphanumeric() || "+-.".contains(c)))
                .unwrap_or(self.text.len());
            let number: f64 = self.text[..end].parse().ok()?;
            self.text = &self.text[end..];
            out.extend(number.is_finite().then_some(number)?.to_le_bytes());
        }
        Some(())
    }

    /// `(item, item, …)` or `EMPTY`, after its count.
    fn list(
        &mut self,
        out: &mut Vec<u8>,
        mut item: impl FnMut(&mut Self, &mut Vec<u8>) -> Option<()>,
    ) -> Option<()> {
        let at = out.len();
        out.extend(0u32.to_le_bytes());
        let before = self.text;
        if self.word().eq_ignore_ascii_case("EMPTY") {
            return Some(());
        }
        self.text = before;
        self.expect('(')?;
        let mut count = 0u32;
        loop {
            item(self, out)?;
            count += 1;
            if self.expect(',').is_none() {
                break;
            }
        }
        out[at..at + 4].copy_from_slice(&count.to_le_bytes());
        self.expect(')')
    }

    fn word(&mut self) -> String {
        self.text = self.text.trim_start();
        let end = self
            .text
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(self.text.len());
        let (word, rest) = self.text.split_at(end);
        self.text = rest;
        word.to_string()
    }

    fn expect(&mut self, c: char) -> Option<()> {
        self.text = self.text.trim_start().strip_prefix(c)?;
        Some(())
    }
}

/// Collections inside collections, at most.
const MAX_DEPTH: usize = 16;

struct Reader<'a> {
    bytes: &'a [u8],
    srid: Option<u32>,
}

impl Reader<'_> {
    fn u32(&mut self, little: bool) -> Option<u32> {
        let (head, rest) = self.bytes.split_first_chunk::<4>()?;
        self.bytes = rest;
        Some(if little {
            u32::from_le_bytes(*head)
        } else {
            u32::from_be_bytes(*head)
        })
    }

    fn f64(&mut self, little: bool) -> Option<f64> {
        let (head, rest) = self.bytes.split_first_chunk::<8>()?;
        self.bytes = rest;
        Some(if little {
            f64::from_le_bytes(*head)
        } else {
            f64::from_be_bytes(*head)
        })
    }

    /// Writes the geometry at the cursor, with its type's name when `named`.
    fn geometry(&mut self, out: &mut String, named: bool, depth: usize) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        let (order, rest) = self.bytes.split_first()?;
        self.bytes = rest;
        let little = match order {
            0 => false,
            1 => true,
            _ => return None,
        };
        // The dimensions are thousands in ISO's codes and flags in PostGIS's.
        let code = self.u32(little)?;
        if code & 0x2000_0000 != 0 {
            self.srid = Some(self.u32(little)?);
        }
        let iso = (code & 0xffff) / 1000;
        let z = code & 0x8000_0000 != 0 || iso == 1 || iso == 3;
        let m = code & 0x4000_0000 != 0 || iso == 2 || iso == 3;
        let numbers = 2 + usize::from(z) + usize::from(m);
        let (name, kind) = match (code & 0xffff) % 1000 {
            1 => ("POINT", 1),
            2 => ("LINESTRING", 2),
            3 => ("POLYGON", 3),
            4 => ("MULTIPOINT", 4),
            5 => ("MULTILINESTRING", 5),
            6 => ("MULTIPOLYGON", 6),
            7 => ("GEOMETRYCOLLECTION", 7),
            _ => return None,
        };
        if iso > 3 {
            return None;
        }
        if named {
            out.push_str(name);
            out.push_str(match (z, m) {
                (true, true) => " ZM",
                (true, false) => " Z",
                (false, true) => " M",
                (false, false) => "",
            });
        }
        match kind {
            1 => {
                out.push('(');
                self.point(out, little, numbers)?;
                out.push(')');
            }
            2 => self.points(out, little, numbers)?,
            3 => self.list(out, little, |r, out| r.points(out, little, numbers))?,
            _ => self.list(out, little, |r, out| r.geometry(out, kind == 7, depth + 1))?,
        }
        Some(())
    }

    fn point(&mut self, out: &mut String, little: bool, numbers: usize) -> Option<()> {
        for i in 0..numbers {
            let number = self.f64(little)?;
            let space = if i > 0 { " " } else { "" };
            write!(out, "{space}{number}").ok()?;
        }
        Some(())
    }

    fn points(&mut self, out: &mut String, little: bool, numbers: usize) -> Option<()> {
        self.list(out, little, |r, out| r.point(out, little, numbers))
    }

    /// `(item,item,…)`, as many as the count at the cursor.
    fn list(
        &mut self,
        out: &mut String,
        little: bool,
        item: impl Fn(&mut Self, &mut String) -> Option<()>,
    ) -> Option<()> {
        let count = self.u32(little)?;
        if count == 0 {
            out.push_str(" EMPTY");
            return Some(());
        }
        out.push('(');
        for i in 0..count {
            if i > 0 {
                out.push(',');
            }
            item(self, out)?;
        }
        out.push(')');
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(hex: &str) -> Option<String> {
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        geometry_text(&bytes)
    }

    #[test]
    fn well_known_text_writes_the_bytes_it_was_read_from() {
        for text in [
            "POINT(1.5 -2)",
            "LINESTRING(0 0,1 1)",
            "POLYGON((0 0,4 0,4 4,0 0),(1 1,2 1,2 2,1 1))",
            "MULTIPOINT((0 0),(1 2))",
            "MULTILINESTRING((0 0,1 1),(2 2,3 3))",
            "MULTIPOLYGON(((0 0,4 0,4 4,0 0)))",
            "GEOMETRYCOLLECTION(POINT(1 2),LINESTRING(0 0,1 1))",
            "GEOMETRYCOLLECTION EMPTY",
            "POINT Z(1 2 3)",
            "SRID=4326;POINT(1 2)",
        ] {
            for srid_first in [true, false] {
                let bytes = geometry_bytes(text, srid_first).expect(text);
                assert_eq!(geometry_text(&bytes).as_deref(), Some(text));
                assert_eq!(geometry_has_srid_first(&bytes), srid_first, "{text}");
            }
        }
        assert_eq!(
            geometry_bytes(" point ( 1  2 ) ", true),
            geometry_bytes("POINT(1 2)", true)
        );
        assert_eq!(
            geometry_bytes("MULTIPOINT(0 0, 1 2)", true),
            geometry_bytes("MULTIPOINT((0 0),(1 2))", true)
        );
        for wrong in [
            "",
            "POINT",
            "POINT(1)",
            "POINT(1 2",
            "POINT(1 2) x",
            "CIRCLE(1 2)",
            "POINT(1 nan)",
        ] {
            assert_eq!(geometry_bytes(wrong, true), None, "{wrong}");
        }
    }

    const POINT: &str = "0101000000000000000000f83f0000000000000040";

    #[test]
    fn a_geometry_reads_as_well_known_text() {
        assert_eq!(text(POINT).unwrap(), "POINT(1.5 2)");
        // With MySQL's SRID in front.
        assert_eq!(text(&format!("00000000{POINT}")).unwrap(), "POINT(1.5 2)");
        assert_eq!(
            text(&format!("e6100000{POINT}")).unwrap(),
            "SRID=4326;POINT(1.5 2)"
        );
        // Big-endian, and PostGIS's flag for a third number.
        assert_eq!(
            text(
                "0080000001 3ff0000000000000 4000000000000000 4008000000000000"
                    .replace(' ', "")
                    .as_str()
            )
            .unwrap(),
            "POINT Z(1 2 3)"
        );
        let polygon = format!(
            "010300000001000000 04000000 {z}{z} {f}{z} {f}{f} {z}{z}",
            z = "0000000000000000",
            f = "0000000000001040"
        )
        .replace(' ', "");
        assert_eq!(text(&polygon).unwrap(), "POLYGON((0 0,4 0,4 4,0 0))");
        assert_eq!(
            text(&format!("010400000001000000{POINT}")).unwrap(),
            "MULTIPOINT((1.5 2))"
        );
        assert_eq!(
            text(&format!("010700000002000000{POINT}{polygon}")).unwrap(),
            "GEOMETRYCOLLECTION(POINT(1.5 2),POLYGON((0 0,4 0,4 4,0 0)))"
        );
    }

    #[test]
    fn a_geometry_without_points_is_empty() {
        assert_eq!(
            text("010700000000000000").unwrap(),
            "GEOMETRYCOLLECTION EMPTY"
        );
    }

    #[test]
    fn other_bytes_are_not_a_geometry() {
        assert_eq!(text(""), None);
        assert_eq!(text("00ff"), None);
        assert_eq!(text(&POINT[..40]), None);
        assert_eq!(text(&format!("{POINT}00")), None);
        // A count larger than the bytes that follow.
        assert_eq!(text("0102000000ffffffff"), None);
    }
}
