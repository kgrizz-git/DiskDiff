//! Checkpoint manifest stored in `scan_runs.resume_json`.
//!
//! The manifest holds only identity and checkpoint-time counters. Completed
//! paths, withheld aggregates, and identity rows live in checkpoint tables.
//! The root path is hex so a non-UTF-8 root round-trips.

use super::{CheckpointCounters, CheckpointManifest};

const MANIFEST_VERSION: i64 = 1;

fn hex(raw: &[u8]) -> String {
    let mut s = String::with_capacity(raw.len() * 2);
    for b in raw {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = hex_val(bytes[i])?;
        let lo = hex_val(bytes[i + 1])?;
        out.push((hi << 4) | lo);
        i += 2;
    }
    Some(out)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Serialize a manifest. The caller supplies the root as raw bytes.
pub fn encode_manifest(m: &CheckpointManifest) -> String {
    let mut out = String::from("{\"version\":");
    out.push_str(&m.version.to_string());
    out.push_str(",\"root_hex\":");
    escape(&hex(&m.root), &mut out);
    out.push_str(",\"container_id\":");
    escape(&m.container_id, &mut out);
    out.push_str(",\"root_dev\":");
    out.push_str(&m.root_dev.to_string());
    out.push_str(",\"volume_uuid\":");
    escape(&m.volume_uuid, &mut out);
    out.push_str(",\"engine_version\":");
    escape(&m.engine_version, &mut out);
    out.push_str(",\"floor_bytes\":");
    out.push_str(&m.floor_bytes.to_string());
    out.push_str(",\"prune_mounts\":");
    out.push_str(if m.prune_mounts { "true" } else { "false" });
    out.push_str(",\"counters\":{");
    let c = &m.counters;
    out.push_str(&format!(
        "\"entries\":{},\"logical\":{},\"ondisk\":{},\"unreadable\":{},\"slow\":{},\"skipped\":{},\"hidden_logical\":{},\"mount_boundaries\":{}",
        c.entries, c.logical, c.ondisk, c.unreadable, c.slow, c.skipped, c.hidden_logical, c.mount_boundaries
    ));
    out.push_str("}}");
    out
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Parser<'a> {
    fn skip(&mut self) {
        while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
            self.i += 1;
        }
    }

    fn eat(&mut self, b: u8) -> bool {
        self.skip();
        if self.i < self.s.len() && self.s[self.i] == b {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn string(&mut self) -> Option<String> {
        self.skip();
        if !self.eat(b'"') {
            return None;
        }
        let mut out = Vec::new();
        while self.i < self.s.len() {
            let b = self.s[self.i];
            self.i += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    let e = *self.s.get(self.i)?;
                    self.i += 1;
                    match e {
                        b'"' | b'\\' | b'/' => out.push(e),
                        b'n' => out.push(b'\n'),
                        b'u' => {
                            let hex = self.s.get(self.i..self.i + 4)?;
                            self.i += 4;
                            let text = std::str::from_utf8(hex).ok()?;
                            let cp = u32::from_str_radix(text, 16).ok()?;
                            let ch = char::from_u32(cp)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return None,
                    }
                }
                _ => out.push(b),
            }
        }
        None
    }

    fn i64(&mut self) -> Option<i64> {
        self.skip();
        let start = self.i;
        if self.i < self.s.len() && self.s[self.i] == b'-' {
            self.i += 1;
        }
        let digits = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if self.i == digits {
            return None;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn u64(&mut self) -> Option<u64> {
        self.skip();
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn boolean(&mut self) -> Option<bool> {
        self.skip();
        if self.s[self.i..].starts_with(b"true") {
            self.i += 4;
            Some(true)
        } else if self.s[self.i..].starts_with(b"false") {
            self.i += 5;
            Some(false)
        } else {
            None
        }
    }
}

/// Parse a manifest. Returns None when the payload is missing or corrupt.
pub fn decode_manifest(text: &str) -> Option<CheckpointManifest> {
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
    };
    if !p.eat(b'{') {
        return None;
    }
    let mut version = None;
    let mut root = None;
    let mut container_id = None;
    let mut root_dev = None;
    let mut volume_uuid = None;
    let mut engine_version = None;
    let mut floor_bytes = None;
    let mut prune_mounts = None;
    let mut counters = None;
    loop {
        p.skip();
        if p.eat(b'}') {
            break;
        }
        let key = p.string()?;
        if !p.eat(b':') {
            return None;
        }
        match key.as_str() {
            "version" => version = p.i64(),
            "root_hex" => root = unhex(&p.string()?),
            "container_id" => container_id = p.string(),
            "root_dev" => root_dev = p.i64().and_then(|v| u64::try_from(v).ok()),
            "volume_uuid" => volume_uuid = p.string(),
            "engine_version" => engine_version = p.string(),
            "floor_bytes" => floor_bytes = p.u64(),
            "prune_mounts" => prune_mounts = p.boolean(),
            "counters" => counters = parse_counters(&mut p),
            _ => return None,
        }
        p.skip();
        if p.eat(b',') {
            continue;
        }
        if p.eat(b'}') {
            break;
        }
        return None;
    }
    let manifest = CheckpointManifest {
        version: version?,
        root: root?,
        container_id: container_id?,
        root_dev: root_dev?,
        volume_uuid: volume_uuid?,
        engine_version: engine_version?,
        floor_bytes: floor_bytes?,
        prune_mounts: prune_mounts?,
        counters: counters?,
    };
    if manifest.version != MANIFEST_VERSION
        || manifest.root.is_empty()
        || manifest.volume_uuid.is_empty()
        || manifest.container_id.is_empty()
    {
        return None;
    }
    Some(manifest)
}

fn parse_counters(p: &mut Parser<'_>) -> Option<CheckpointCounters> {
    if !p.eat(b'{') {
        return None;
    }
    let mut c = CheckpointCounters::default();
    let mut seen = 0u8;
    loop {
        p.skip();
        if p.eat(b'}') {
            break;
        }
        let key = p.string()?;
        if !p.eat(b':') {
            return None;
        }
        let value = p.i64()?;
        match key.as_str() {
            "entries" => {
                c.entries = value;
                seen |= 1;
            }
            "logical" => {
                c.logical = value;
                seen |= 2;
            }
            "ondisk" => {
                c.ondisk = value;
                seen |= 4;
            }
            "unreadable" => {
                c.unreadable = value;
                seen |= 8;
            }
            "slow" => {
                c.slow = value;
                seen |= 16;
            }
            "skipped" => {
                c.skipped = value;
                seen |= 32;
            }
            "hidden_logical" => {
                c.hidden_logical = value;
                seen |= 64;
            }
            "mount_boundaries" => {
                c.mount_boundaries = value;
                seen |= 128;
            }
            _ => return None,
        }
        p.skip();
        if p.eat(b',') {
            continue;
        }
        if p.eat(b'}') {
            break;
        }
        return None;
    }
    if seen == 0xff {
        Some(c)
    } else {
        None
    }
}

pub fn manifest_version() -> i64 {
    MANIFEST_VERSION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_floor_above_the_signed_range_survives_the_manifest() {
        for floor in [i64::MAX as u64, i64::MAX as u64 + 1, u64::MAX] {
            let stored = CheckpointManifest {
                version: 1,
                root: b"/tmp/tree".to_vec(),
                container_id: "c1".into(),
                root_dev: 1,
                volume_uuid: "uuid".into(),
                engine_version: "1".into(),
                floor_bytes: floor,
                prune_mounts: true,
                counters: Default::default(),
            };
            let parsed = decode_manifest(&encode_manifest(&stored)).expect("decodes");
            assert_eq!(parsed.floor_bytes, floor);
        }
    }
}
