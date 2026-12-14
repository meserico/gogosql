//! Decoding of geometries for the map viewer: WKT text and the binary forms engines return —
//! WKB / EWKB (PostGIS `geometry` / `geography`, DuckDB spatial, ISO Z/M/ZM codes), the SQL
//! Server `geometry` / `geography` native serialization, MySQL's internal format (SRID prefix +
//! WKB), SpatiaLite blobs (plain and compressed) and GeoPackage blobs. Every decoder yields the
//! same [`Geometry`]: the parts (rings, lines, points) the viewer draws plus the SRID.
//!
//! **Strategy** (GoF): each binary format is one decoder function tried in turn by
//! [`decode_bytes`]; a decoder only wins when it consumes the whole buffer, so formats that share
//! a prefix cannot be confused.

use gogosql_abstractions::Value;

/// A decoded geometry: what the viewer draws.
#[derive(Debug, Clone, PartialEq)]
pub struct Geometry {
    /// The spatial reference id when the encoding carries one.
    pub srid: Option<i32>,
    /// Which encoding was recognised (shown under the drawing).
    pub format: GeometryFormat,
    /// Every ring / line / point list, x (longitude) first.
    pub parts: Vec<Vec<(f64, f64)>>,
}

/// The encoding a geometry was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeometryFormat {
    Wkt,
    Wkb,
    Ewkb,
    SqlServer,
    MySql,
    SpatiaLite,
    GeoPackage,
}

impl GeometryFormat {
    /// The label shown in the viewer (format names are not translated).
    pub fn label(self) -> &'static str {
        match self {
            Self::Wkt => "WKT",
            Self::Wkb => "WKB",
            Self::Ewkb => "EWKB",
            Self::SqlServer => "SQL Server",
            Self::MySql => "MySQL",
            Self::SpatiaLite => "SpatiaLite",
            Self::GeoPackage => "GeoPackage",
        }
    }
}

/// The geometry a cell holds, if any. `type_name` is the column's declared type: a `geography`
/// column tells the SQL Server decoder that points are stored latitude first.
pub fn decode(value: &Value, type_name: &str) -> Option<Geometry> {
    let geography = type_name.to_ascii_lowercase().contains("geography");
    match value {
        Value::Text(s) => {
            if let Some(parts) = parse_wkt(s) {
                return Some(Geometry {
                    srid: wkt_srid(s),
                    format: GeometryFormat::Wkt,
                    parts,
                });
            }
            let bytes = decode_hex(s)?;
            decode_bytes(&bytes, geography)
        }
        Value::Bytes(b) => decode_bytes(b, geography),
        _ => None,
    }
}

/// One binary format's decoder: the bytes, and whether the column is a `geography`.
type Decoder = fn(&[u8], bool) -> Option<Geometry>;

/// Tries every binary decoder; the first that reads the whole buffer wins.
pub fn decode_bytes(bytes: &[u8], geography: bool) -> Option<Geometry> {
    if bytes.len() < 5 {
        return None;
    }
    let decoders: [Decoder; 5] = if geography {
        [geopackage, spatialite, wkb_whole, sqlserver, mysql]
    } else {
        [geopackage, spatialite, wkb_whole, mysql, sqlserver]
    };
    decoders
        .iter()
        .find_map(|d| d(bytes, geography))
        .and_then(|mut g| {
            g.parts = keep_finite(g.parts)?;
            Some(g)
        })
}

/// The parts with every non-finite point (`inf`, NaN) left out, so one bad coordinate cannot
/// stretch the drawing to nothing; `None` when no point is left.
fn keep_finite(mut parts: Vec<Vec<(f64, f64)>>) -> Option<Vec<Vec<(f64, f64)>>> {
    for part in &mut parts {
        part.retain(|(x, y)| x.is_finite() && y.is_finite());
    }
    parts.retain(|p| !p.is_empty());
    (!parts.is_empty()).then_some(parts)
}

/// Hex text (`0101…`, `0x0101…`, `\x0101…`) as bytes.
fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let t = text.trim();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .or_else(|| t.strip_prefix("\\x"))
        .unwrap_or(t);
    if t.len() < 10 || !t.len().is_multiple_of(2) {
        return None;
    }
    let b = t.as_bytes();
    let nibble = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    (0..b.len())
        .step_by(2)
        .map(|i| Some(nibble(b[i])? << 4 | nibble(b[i + 1])?))
        .collect()
}

fn wkt_srid(text: &str) -> Option<i32> {
    let (head, _) = text.trim().split_once(';')?;
    head.trim()
        .get(..5)
        .filter(|p| p.eq_ignore_ascii_case("SRID="))?;
    head.trim()[5..].trim().parse().ok()
}

/// A bounds-checked little/big-endian cursor.
struct Reader<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.pos
    }
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let s = self.b.get(self.pos..self.pos + N)?;
        self.pos += N;
        s.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take::<1>()?[0])
    }
    fn u32(&mut self, le: bool) -> Option<u32> {
        let a = self.take::<4>()?;
        Some(if le {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        })
    }
    fn i32(&mut self, le: bool) -> Option<i32> {
        self.u32(le).map(|v| v as i32)
    }
    fn f64(&mut self, le: bool) -> Option<f64> {
        let a = self.take::<8>()?;
        Some(if le {
            f64::from_le_bytes(a)
        } else {
            f64::from_be_bytes(a)
        })
    }
    fn f32(&mut self, le: bool) -> Option<f32> {
        let a = self.take::<4>()?;
        Some(if le {
            f32::from_le_bytes(a)
        } else {
            f32::from_be_bytes(a)
        })
    }
    fn skip(&mut self, n: usize) -> Option<()> {
        (self.remaining() >= n).then(|| self.pos += n)
    }
    /// A count that cannot exceed what the buffer still holds (`unit` bytes per item), so a
    /// corrupt count never allocates gigabytes.
    fn count(&mut self, le: bool, unit: usize) -> Option<usize> {
        let n = self.u32(le)? as usize;
        (n.checked_mul(unit.max(1))? <= self.remaining()).then_some(n)
    }
}

// ---- WKB / EWKB ---------------------------------------------------------------------------

fn wkb_whole(bytes: &[u8], _: bool) -> Option<Geometry> {
    let mut r = Reader::new(bytes);
    let mut out = Geometry {
        srid: None,
        format: GeometryFormat::Wkb,
        parts: Vec::new(),
    };
    wkb(&mut r, &mut out, 0)?;
    (r.remaining() == 0).then_some(out)
}

/// One WKB geometry (recursive for collections), ISO and EWKB type codes alike.
fn wkb(r: &mut Reader, out: &mut Geometry, depth: u8) -> Option<()> {
    if depth > 32 {
        return None;
    }
    let le = match r.u8()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let raw = r.u32(le)?;
    let (base, z, m) = if raw & 0xE000_0000 != 0 {
        if raw & 0x2000_0000 != 0 {
            out.srid = Some(r.i32(le)?);
        }
        out.format = GeometryFormat::Ewkb;
        (
            raw & 0x0FFF_FFFF,
            raw & 0x8000_0000 != 0,
            raw & 0x4000_0000 != 0,
        )
    } else {
        let flavour = raw / 1000;
        if flavour > 3 {
            return None;
        }
        (raw % 1000, flavour == 1 || flavour == 3, flavour >= 2)
    };
    let dims = 2 + z as usize + m as usize;
    let point = |r: &mut Reader| -> Option<(f64, f64)> {
        let x = r.f64(le)?;
        let y = r.f64(le)?;
        r.skip((dims - 2) * 8)?;
        Some((x, y))
    };
    let points = |r: &mut Reader| -> Option<Vec<(f64, f64)>> {
        let n = r.count(le, dims * 8)?;
        (0..n).map(|_| point(r)).collect()
    };
    match base {
        1 => {
            let p = point(r)?;
            // POINT EMPTY is written as NaN coordinates.
            if !p.0.is_nan() && !p.1.is_nan() {
                out.parts.push(vec![p]);
            }
        }
        // LineString, CircularString (drawn through its control points).
        2 | 8 => {
            let pts = points(r)?;
            if !pts.is_empty() {
                out.parts.push(pts);
            }
        }
        // Polygon, Triangle.
        3 | 17 => {
            let rings = r.count(le, 4)?;
            for _ in 0..rings {
                let pts = points(r)?;
                if !pts.is_empty() {
                    out.parts.push(pts);
                }
            }
        }
        // Multi-*, collections, compound curves, curve polygons, surfaces, TINs.
        4..=7 | 9..=12 | 15 | 16 => {
            let n = r.count(le, 5)?;
            for _ in 0..n {
                wkb(r, out, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(())
}

// ---- MySQL: 4-byte little-endian SRID + WKB -----------------------------------------------

fn mysql(bytes: &[u8], _: bool) -> Option<Geometry> {
    let mut r = Reader::new(bytes);
    let srid = r.i32(true)?;
    let mut g = wkb_whole(&bytes[4..], false)?;
    g.srid = Some(srid);
    g.format = GeometryFormat::MySql;
    Some(g)
}

// ---- GeoPackage: "GP" header + envelope + WKB ----------------------------------------------

fn geopackage(bytes: &[u8], _: bool) -> Option<Geometry> {
    if !bytes.starts_with(b"GP") || bytes.len() < 8 {
        return None;
    }
    let flags = bytes[3];
    let le = flags & 1 == 1;
    let envelope = match (flags >> 1) & 0b111 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => return None,
    };
    let mut r = Reader::new(bytes);
    r.skip(4)?;
    let srid = r.i32(le)?;
    r.skip(envelope)?;
    let mut g = wkb_whole(&bytes[r.pos..], false)?;
    g.srid = Some(srid);
    g.format = GeometryFormat::GeoPackage;
    Some(g)
}

// ---- SpatiaLite blob ------------------------------------------------------------------------

fn spatialite(bytes: &[u8], _: bool) -> Option<Geometry> {
    if bytes.len() < 44 || bytes[0] != 0 || bytes[38] != 0x7C || *bytes.last()? != 0xFE {
        return None;
    }
    let le = match bytes[1] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let mut r = Reader::new(&bytes[..bytes.len() - 1]);
    r.skip(2)?;
    let srid = r.i32(le)?;
    r.skip(33)?; // MBR (4 doubles) + the 0x7C marker
    let mut g = Geometry {
        srid: Some(srid),
        format: GeometryFormat::SpatiaLite,
        parts: Vec::new(),
    };
    let class = r.u32(le)?;
    spatialite_body(&mut r, le, class, &mut g.parts, 0)?;
    (r.remaining() == 0).then_some(g)
}

fn spatialite_body(
    r: &mut Reader,
    le: bool,
    class: u32,
    parts: &mut Vec<Vec<(f64, f64)>>,
    depth: u8,
) -> Option<()> {
    if depth > 8 {
        return None;
    }
    let compressed = class >= 1_000_000;
    let code = class % 1_000_000;
    let (base, flavour) = (code % 1000, code / 1000);
    if flavour > 3 {
        return None;
    }
    let (z, m) = (flavour == 1 || flavour == 3, flavour >= 2);
    let dims = 2 + z as usize + m as usize;
    let full = |r: &mut Reader| -> Option<(f64, f64)> {
        let x = r.f64(le)?;
        let y = r.f64(le)?;
        r.skip((dims - 2) * 8)?;
        Some((x, y))
    };
    let line = |r: &mut Reader| -> Option<Vec<(f64, f64)>> {
        if !compressed {
            let n = r.count(le, dims * 8)?;
            return (0..n).map(|_| full(r)).collect();
        }
        // Compressed: first and last vertex in full, the others as float deltas (x, y, z) with
        // M, when present, still a double.
        let small = 8 + 4 * z as usize + 8 * m as usize;
        let n = r.count(le, small)?;
        let mut out = Vec::with_capacity(n);
        let mut last = (0.0, 0.0);
        for i in 0..n {
            let p = if i == 0 || i + 1 == n {
                full(r)?
            } else {
                let dx = r.f32(le)? as f64;
                let dy = r.f32(le)? as f64;
                r.skip(4 * z as usize + 8 * m as usize)?;
                (last.0 + dx, last.1 + dy)
            };
            last = p;
            out.push(p);
        }
        Some(out)
    };
    match base {
        1 => parts.push(vec![full(r)?]),
        2 => parts.push(line(r)?),
        3 => {
            let rings = r.count(le, 4)?;
            for _ in 0..rings {
                parts.push(line(r)?);
            }
        }
        4..=7 => {
            let n = r.count(le, 5)?;
            for _ in 0..n {
                if r.u8()? != 0x69 {
                    return None;
                }
                let inner = r.u32(le)?;
                spatialite_body(r, le, inner, parts, depth + 1)?;
            }
        }
        _ => return None,
    }
    Some(())
}

// ---- SQL Server native serialization (MS-SSCLRT) -------------------------------------------

fn sqlserver(bytes: &[u8], geography: bool) -> Option<Geometry> {
    let mut r = Reader::new(bytes);
    let srid = r.i32(true)?;
    let version = r.u8()?;
    if version != 1 && version != 2 {
        return None;
    }
    let props = r.u8()?;
    let (has_z, has_m) = (props & 0x01 != 0, props & 0x02 != 0);
    let (single_point, single_line) = (props & 0x08 != 0, props & 0x10 != 0);
    let n = if single_point {
        1
    } else if single_line {
        2
    } else {
        r.count(true, 16)?
    };
    let mut points = Vec::with_capacity(n);
    for _ in 0..n {
        let a = r.f64(true)?;
        let b = r.f64(true)?;
        // geography stores latitude first; the viewer wants longitude (x) first.
        points.push(if geography { (b, a) } else { (a, b) });
    }
    r.skip(n * 8 * (has_z as usize + has_m as usize))?;
    let mut parts = Vec::new();
    if single_point || single_line {
        parts.push(points);
    } else {
        let figures = r.count(true, 5)?;
        let mut offsets = Vec::with_capacity(figures);
        for _ in 0..figures {
            r.u8()?;
            let at = r.i32(true)?;
            offsets.push(usize::try_from(at).ok().filter(|&o| o <= n)?);
        }
        let shapes = r.count(true, 9)?;
        r.skip(shapes * 9)?;
        if r.remaining() > 0 && version == 2 {
            let segments = r.count(true, 1)?;
            r.skip(segments)?;
        }
        for (i, &start) in offsets.iter().enumerate() {
            let end = offsets.get(i + 1).copied().unwrap_or(n);
            if end < start {
                return None;
            }
            if end > start {
                parts.push(points[start..end].to_vec());
            }
        }
    }
    (r.remaining() == 0).then_some(Geometry {
        srid: Some(srid),
        format: GeometryFormat::SqlServer,
        parts,
    })
}

// ---- WKT --------------------------------------------------------------------------------------

/// The rings / lines / points of a WKT geometry (POINT, LINESTRING, POLYGON, MULTI- forms and
/// GEOMETRYCOLLECTION, with Z / M / ZM coordinates), optionally after an `SRID=…;` prefix.
pub fn parse_wkt(text: &str) -> Option<Vec<Vec<(f64, f64)>>> {
    let t = text.trim();
    // Prefixes compared in place: any text cell comes here, and copying a long one in upper
    // case only to read its first word would cost as much as the text.
    let starts_with = |text: &str, word: &str| {
        text.get(..word.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(word))
    };
    let t = match t.split_once(';') {
        Some((srid, rest)) if starts_with(srid, "SRID=") => rest.trim(),
        _ => t,
    };
    let known = [
        "POINT",
        "LINESTRING",
        "POLYGON",
        "MULTIPOINT",
        "MULTILINESTRING",
        "MULTIPOLYGON",
        "GEOMETRYCOLLECTION",
        "CIRCULARSTRING",
        "TRIANGLE",
    ];
    if !known.iter().any(|k| starts_with(t, k)) {
        return None;
    }
    let body = &t[t.find('(')?..];
    // Every innermost parenthesised list of coordinates is one part.
    let mut parts = Vec::new();
    let mut start = usize::MAX;
    for (i, c) in body.char_indices() {
        match c {
            '(' => start = i + 1,
            ')' => {
                if start <= i {
                    let coords: Option<Vec<(f64, f64)>> = body[start..i]
                        .split(',')
                        .filter(|s| !s.trim().is_empty())
                        .map(|pair| {
                            let mut it = pair.split_whitespace().map(|n| n.parse::<f64>());
                            Some((it.next()?.ok()?, it.next()?.ok()?))
                        })
                        .collect();
                    let coords = coords?;
                    if !coords.is_empty() {
                        parts.push(coords);
                    }
                }
                start = usize::MAX;
            }
            _ => {}
        }
    }
    // `MULTIPOINT (1 2, 3 4)` lists its points without inner parentheses: each is a point of
    // its own, never the vertices of a line.
    if starts_with(t, "MULTIPOINT") {
        parts = parts
            .into_iter()
            .flatten()
            .map(|point| vec![point])
            .collect();
    }
    keep_finite(parts)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_multipoint_without_inner_parentheses_is_points() {
        for text in ["MULTIPOINT (1 2, 3 4)", "MULTIPOINT ((1 2), (3 4))"] {
            let parts = super::parse_wkt(text).expect(text);
            assert_eq!(parts, vec![vec![(1.0, 2.0)], vec![(3.0, 4.0)]], "{text}");
        }
    }

    use super::*;

    #[test]
    fn non_finite_points_are_left_out() {
        assert!(parse_wkt("POINT(inf 0)").is_none());
        assert_eq!(
            parse_wkt("LINESTRING(0 0, NaN 1, 2 2)").unwrap(),
            vec![vec![(0.0, 0.0), (2.0, 2.0)]]
        );
        // Plain WKB point (little endian) with a NaN coordinate.
        let mut wkb = vec![1u8, 1, 0, 0, 0];
        wkb.extend(f64::NAN.to_le_bytes());
        wkb.extend(1.0f64.to_le_bytes());
        assert!(decode_bytes(&wkb, false).is_none());
    }

    fn hex(s: &str) -> Vec<u8> {
        decode_hex(s).unwrap()
    }

    #[test]
    fn wkt_with_srid() {
        let g = decode(&Value::Text("SRID=4326;POINT(1 2)".into()), "geometry").unwrap();
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.format, GeometryFormat::Wkt);
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
        assert_eq!(parse_wkt("POINT (1 2)").unwrap(), vec![vec![(1.0, 2.0)]]);
        assert!(parse_wkt("hello").is_none());
        assert_eq!(
            parse_wkt("srid=4326;point(3 4)").unwrap(),
            vec![vec![(3.0, 4.0)]]
        );
        assert!(parse_wkt("é").is_none());
    }

    #[test]
    fn plain_wkb_both_byte_orders() {
        // ST_AsBinary('POINT(1 2)') little and big endian.
        let le = hex("0101000000000000000000F03F0000000000000040");
        let be = hex("00000000013FF00000000000004000000000000000");
        for b in [le, be] {
            let g = decode_bytes(&b, false).unwrap();
            assert_eq!(g.format, GeometryFormat::Wkb);
            assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
            assert_eq!(g.srid, None);
        }
    }

    #[test]
    fn postgis_ewkb_hex_text_with_srid() {
        // SELECT 'SRID=4326;POINT(1 2)'::geometry, as PostgreSQL sends it in text form.
        let g = decode(
            &Value::Text("0101000020E6100000000000000000F03F0000000000000040".into()),
            "geometry",
        )
        .unwrap();
        assert_eq!(g.format, GeometryFormat::Ewkb);
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
        // geography LINESTRING Z (1 2 3, 4 5 6): EWKB with the Z flag and SRID.
        let mut b = hex("01020000A0E610000002000000");
        for v in [1.0f64, 2.0, 3.0, 4.0, 5.0, 6.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        let g = decode_bytes(&b, true).unwrap();
        assert_eq!(g.parts, vec![vec![(1.0, 2.0), (4.0, 5.0)]]);
        assert_eq!(g.srid, Some(4326));
    }

    #[test]
    fn iso_wkb_polygon_and_multipoint() {
        // POLYGON((0 0, 2 0, 2 2, 0 0)) as ISO WKB.
        let b = hex(concat!(
            "01",
            "03000000",
            "01000000",
            "04000000",
            "0000000000000000",
            "0000000000000000",
            "0000000000000040",
            "0000000000000000",
            "0000000000000040",
            "0000000000000040",
            "0000000000000000",
            "0000000000000000",
        ));
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(
            g.parts[0],
            vec![(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 0.0)]
        );
        // MULTIPOINT Z ((1 2 3)) with ISO code 1004 / 1001 (DuckDB spatial, GEOS).
        let b = hex("01EC0300000100000001E9030000000000000000F03F00000000000000400000000000000840");
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
    }

    #[test]
    fn mysql_internal_format() {
        // SELECT ST_GeomFromText('POINT(1 2)', 4326) as stored by MySQL.
        let b = hex("E61000000101000000000000000000F03F0000000000000040");
        let g = decode(&Value::Bytes(b), "geometry").unwrap();
        assert_eq!(g.format, GeometryFormat::MySql);
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
    }

    #[test]
    fn sqlserver_geometry_and_geography() {
        // geometry::Point(1, 2, 0)
        let g = decode(
            &Value::Text("0x00000000010C000000000000F03F0000000000000040".into()),
            "geometry",
        )
        .unwrap();
        assert_eq!(g.format, GeometryFormat::SqlServer);
        assert_eq!(g.srid, Some(0));
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
        // geometry::STGeomFromText('LINESTRING(1 1, 2 2)', 0)
        let b = hex("000000000114000000000000F03F000000000000F03F00000000000000400000000000000040");
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(g.parts, vec![vec![(1.0, 1.0), (2.0, 2.0)]]);
        // geography::Point(47.65, -122.34, 4326): stored latitude first.
        let mut b = hex("E6100000010C");
        b.extend_from_slice(&47.65f64.to_le_bytes());
        b.extend_from_slice(&(-122.34f64).to_le_bytes());
        let g = decode_bytes(&b, true).unwrap();
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.parts, vec![vec![(-122.34, 47.65)]]);
        // geometry::STGeomFromText('POLYGON((0 0, 2 0, 2 2, 0 0))', 0): full form with
        // figures and shapes.
        let b = hex(concat!(
            "00000000",
            "01",
            "04",
            "04000000",
            "00000000000000000000000000000000",
            "00000000000000400000000000000000",
            "00000000000000400000000000000040",
            "00000000000000000000000000000000",
            "01000000",
            "02",
            "00000000",
            "01000000",
            "FFFFFFFF",
            "00000000",
            "03",
        ));
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(
            g.parts[0],
            vec![(0.0, 0.0), (2.0, 0.0), (2.0, 2.0), (0.0, 0.0)]
        );
    }

    #[test]
    fn geopackage_blob() {
        // GP, version 0, flags 0x03 (little endian, 32-byte envelope), SRID 4326, envelope, WKB.
        let mut b = hex("47500003E6100000");
        for v in [1.0f64, 1.0, 2.0, 2.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend(hex("0101000000000000000000F03F0000000000000040"));
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(g.format, GeometryFormat::GeoPackage);
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
    }

    #[test]
    fn spatialite_blobs() {
        // MakePoint(1, 2, 4326)
        let b = hex(concat!(
            "0001E6100000",
            "000000000000F03F0000000000000040000000000000F03F0000000000000040",
            "7C01000000",
            "000000000000F03F0000000000000040",
            "FE"
        ));
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(g.format, GeometryFormat::SpatiaLite);
        assert_eq!(g.srid, Some(4326));
        assert_eq!(g.parts, vec![vec![(1.0, 2.0)]]);
        // CompressLinestring: LINESTRING(0 0, 1 1, 3 3) with class 1000002.
        let mut b = hex("0001E6100000");
        for v in [0.0f64, 0.0, 3.0, 3.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.push(0x7C);
        b.extend_from_slice(&1_000_002u32.to_le_bytes());
        b.extend_from_slice(&3u32.to_le_bytes());
        b.extend_from_slice(&0.0f64.to_le_bytes());
        b.extend_from_slice(&0.0f64.to_le_bytes());
        b.extend_from_slice(&1.0f32.to_le_bytes());
        b.extend_from_slice(&1.0f32.to_le_bytes());
        b.extend_from_slice(&3.0f64.to_le_bytes());
        b.extend_from_slice(&3.0f64.to_le_bytes());
        b.push(0xFE);
        let g = decode_bytes(&b, false).unwrap();
        assert_eq!(g.parts, vec![vec![(0.0, 0.0), (1.0, 1.0), (3.0, 3.0)]]);
    }

    #[test]
    fn garbage_is_not_a_geometry() {
        assert!(decode_bytes(b"\x89PNG\r\n\x1a\n0000", false).is_none());
        assert!(decode(&Value::Text("deadbeef".into()), "text").is_none());
        // A corrupt count must not allocate: claims 2^31 points.
        assert!(decode_bytes(&hex("010200000000000080"), false).is_none());
    }
}
