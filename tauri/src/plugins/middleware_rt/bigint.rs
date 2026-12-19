//! 64-bit integer protection across the JavaScript JSON round trip.
//!
//! JavaScript represents every JSON number as an IEEE-754 float64, so a
//! middleware hook that parses and returns a request or response silently
//! rounds integers outside `Number.MAX_SAFE_INTEGER` (±9007199254740991) —
//! Snowflake IDs, database primary keys, order numbers — even when the hook
//! never touched those fields.
//!
//! [`scan_unsafe_ints`] extracts integer literals beyond ±9007199254740991
//! before `JSON.parse`, and [`restore_unsafe_ints`] puts back each unmodified
//! literal after `JSON.stringify`. Normal payloads with no 16-digit run skip
//! both scans with zero allocations. This is a direct port of Magpie's
//! `internal/middleware/bigint.go`.

use std::collections::HashMap;

const MAX_SAFE_INT_STR: &str = "9007199254740991";
const MAX_SAFE_INT_F: f64 = 9007199254740991.0;
const MAX_SCAN_DEPTH: usize = 512;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct JsonNum {
    pub start: usize,
    pub end: usize,
    pub raw: String,
    pub f: f64,
    pub exact: String,
    pub wild: String,
}

/// Whether `b` contains at least 16 consecutive ASCII digits — a
/// zero-allocation necessary condition for any integer outside
/// `Number.MAX_SAFE_INTEGER` (±9007199254740991).
pub(crate) fn has_long_digits(b: &[u8]) -> bool {
    let mut run = 0;
    for &c in b {
        if c.is_ascii_digit() {
            run += 1;
            if run >= 16 {
                return true;
            }
        } else {
            run = 0;
        }
    }
    false
}

/// Whether `raw` is a JSON integer literal (optional leading `-`, digits only,
/// no decimal point or exponent) whose magnitude exceeds 9007199254740991.
fn is_beyond_safe_int(raw: &str) -> bool {
    let s = raw.strip_prefix('-').unwrap_or(raw);
    let bytes = s.as_bytes();
    if bytes.len() < 16 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    bytes.len() > 16 || s > MAX_SAFE_INT_STR
}

/// Whether an integer literal `raw` does not round-trip identically through
/// JS Number / IEEE-754 float64 (for example `9007199254740993` or values
/// with 21+ digits which JS stringifies in scientific notation).
fn loses_precision(raw: &str, f: f64) -> bool {
    let digits = raw.len() - usize::from(raw.starts_with('-'));
    digits >= 21 || format!("{f:.0}") != raw
}

/// All integer literals beyond ±9007199254740991 in `data` when at least one
/// of them loses precision through float64; `None` otherwise.
pub(crate) fn scan_unsafe_ints(data: &[u8]) -> Option<Vec<JsonNum>> {
    if !has_long_digits(data) {
        return None;
    }
    let nums = scan_json_numbers(data, false);
    if !nums.iter().any(|num| loses_precision(&num.raw, num.f)) {
        return None;
    }
    Some(nums)
}

type WildKey = (String, u64);

fn wild_key(num: &JsonNum) -> WildKey {
    (num.wild.clone(), num.f.to_bits())
}

/// Put original raw integer literals from `src` back into `out` wherever a
/// JSON number at the same field still carries the float64 value produced by
/// parsing `src`.
pub(crate) fn restore_unsafe_ints(out: &[u8], src: &[JsonNum]) -> Vec<u8> {
    if src.is_empty() || out.is_empty() {
        return out.to_vec();
    }
    let dst = scan_json_numbers(out, true);
    if dst.is_empty() {
        return out.to_vec();
    }

    let mut src_by_wf: HashMap<WildKey, Vec<usize>> = HashMap::new();
    for (index, num) in src.iter().enumerate() {
        src_by_wf.entry(wild_key(num)).or_default().push(index);
    }
    let mut dst_by_wf: HashMap<WildKey, Vec<usize>> = HashMap::new();
    for (index, num) in dst.iter().enumerate() {
        let key = wild_key(num);
        if src_by_wf.contains_key(&key) {
            dst_by_wf.entry(key).or_default().push(index);
        }
    }
    if dst_by_wf.is_empty() {
        return out.to_vec();
    }

    let mut replacements: Vec<Option<String>> = vec![None; dst.len()];
    for (key, dst_indexes) in &dst_by_wf {
        let src_indexes = &src_by_wf[key];
        if src_indexes.len() == dst_indexes.len() {
            // Same count at this wildcard path and float64 value: pair in order,
            // which handles both unchanged indices and shifted arrays (e.g. a
            // middleware prepending a system message to messages[]).
            for (position, dst_index) in dst_indexes.iter().enumerate() {
                let raw = &src[src_indexes[position]].raw;
                if &dst[*dst_index].raw != raw {
                    replacements[*dst_index] = Some(raw.clone());
                }
            }
            continue;
        }
        // Count changed (items added/removed): match exact paths first, then
        // fall back only if all remaining sources share one raw value.
        let mut used_src = vec![false; src_indexes.len()];
        let mut matched_dst = vec![false; dst_indexes.len()];
        let mut exact_map: HashMap<&str, usize> = HashMap::new();
        for (src_position, src_index) in src_indexes.iter().enumerate() {
            exact_map.insert(src[*src_index].exact.as_str(), src_position);
        }
        for (dst_position, dst_index) in dst_indexes.iter().enumerate() {
            if let Some(&src_position) = exact_map.get(dst[*dst_index].exact.as_str()) {
                if !used_src[src_position] {
                    used_src[src_position] = true;
                    matched_dst[dst_position] = true;
                    let raw = &src[src_indexes[src_position]].raw;
                    if &dst[*dst_index].raw != raw {
                        replacements[*dst_index] = Some(raw.clone());
                    }
                }
            }
        }
        let mut unique_raw: Option<&str> = None;
        let mut ambiguous = false;
        for (src_position, src_index) in src_indexes.iter().enumerate() {
            if used_src[src_position] {
                continue;
            }
            let raw = src[*src_index].raw.as_str();
            match unique_raw {
                None => unique_raw = Some(raw),
                Some(existing) if existing != raw => {
                    ambiguous = true;
                    break;
                }
                Some(_) => {}
            }
        }
        if !ambiguous {
            if let Some(unique_raw) = unique_raw {
                for (dst_position, dst_index) in dst_indexes.iter().enumerate() {
                    if !matched_dst[dst_position] && dst[*dst_index].raw != unique_raw {
                        replacements[*dst_index] = Some(unique_raw.to_string());
                    }
                }
            }
        }
    }

    if replacements.iter().all(Option::is_none) {
        return out.to_vec();
    }

    let mut result = Vec::with_capacity(out.len() + 32);
    let mut position = 0;
    for (index, num) in dst.iter().enumerate() {
        let Some(replacement) = &replacements[index] else {
            continue;
        };
        result.extend_from_slice(&out[position..num.start]);
        result.extend_from_slice(replacement.as_bytes());
        position = num.end;
    }
    result.extend_from_slice(&out[position..]);
    result
}

/// Scan valid JSON `b` and collect numbers beyond ±9007199254740991. When
/// `all_unsafe_range` is false (input scan), only exact integer literals beyond
/// ±maxSafeInt are kept. When it is true (output scan), any finite JSON number
/// with |f| > maxSafeInt is kept, so scientific notation such as `1e+21` also
/// matches its source integer.
fn scan_json_numbers(b: &[u8], all_unsafe_range: bool) -> Vec<JsonNum> {
    let mut scanner = JsonScanner {
        b,
        pos: 0,
        all_unsafe_range,
        path: Vec::new(),
        nums: Vec::new(),
    };
    scanner.skip_ws();
    if !scanner.scan_value(0) {
        return Vec::new();
    }
    scanner.nums
}

#[derive(Clone, Debug)]
struct PathSeg {
    key: String,
    index: usize,
    is_element: bool,
}

struct JsonScanner<'a> {
    b: &'a [u8],
    pos: usize,
    all_unsafe_range: bool,
    path: Vec<PathSeg>,
    nums: Vec<JsonNum>,
}

impl<'a> JsonScanner<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.b.len() {
            match self.b[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => return,
            }
        }
    }

    fn scan_value(&mut self, depth: usize) -> bool {
        if depth > MAX_SCAN_DEPTH {
            return false;
        }
        self.skip_ws();
        let Some(&byte) = self.b.get(self.pos) else {
            return false;
        };
        match byte {
            b'{' => self.scan_object(depth + 1),
            b'[' => self.scan_array(depth + 1),
            b'"' => self.scan_string().is_some(),
            b't' => {
                if self.b[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    true
                } else {
                    false
                }
            }
            b'f' => {
                if self.b[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    true
                } else {
                    false
                }
            }
            b'n' => {
                if self.b[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    true
                } else {
                    false
                }
            }
            _ => self.scan_number(),
        }
    }

    fn scan_object(&mut self, depth: usize) -> bool {
        self.pos += 1; // '{'
        self.skip_ws();
        if self.b.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return true;
        }
        loop {
            self.skip_ws();
            if self.b.get(self.pos) != Some(&b'"') {
                return false;
            }
            let Some(key) = self.scan_string() else {
                return false;
            };
            self.skip_ws();
            if self.b.get(self.pos) != Some(&b':') {
                return false;
            }
            self.pos += 1;
            self.path.push(PathSeg {
                key,
                index: 0,
                is_element: false,
            });
            let ok = self.scan_value(depth);
            self.path.pop();
            if !ok {
                return false;
            }
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return true;
                }
                _ => return false,
            }
        }
    }

    fn scan_array(&mut self, depth: usize) -> bool {
        self.pos += 1; // '['
        self.skip_ws();
        if self.b.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return true;
        }
        let mut index = 0usize;
        loop {
            self.path.push(PathSeg {
                key: String::new(),
                index,
                is_element: true,
            });
            let ok = self.scan_value(depth);
            self.path.pop();
            if !ok {
                return false;
            }
            self.skip_ws();
            match self.b.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return true;
                }
                _ => return false,
            }
            index += 1;
        }
    }

    fn scan_string(&mut self) -> Option<String> {
        let start = self.pos;
        self.pos += 1; // opening '"'
        let mut escaped = false;
        while self.pos < self.b.len() {
            let c = self.b[self.pos];
            if c == b'"' {
                let end = self.pos;
                self.pos += 1;
                if !escaped {
                    return Some(String::from_utf8_lossy(&self.b[start + 1..end]).into_owned());
                }
                return serde_json::from_slice::<String>(&self.b[start..=end]).ok();
            }
            if c == b'\\' {
                escaped = true;
                self.pos += 2;
                continue;
            }
            if c < 0x20 {
                return None;
            }
            self.pos += 1;
        }
        None
    }

    fn scan_number(&mut self) -> bool {
        let start = self.pos;
        if self.b.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        if self.pos >= self.b.len() {
            return false;
        }
        if self.b[self.pos] == b'0' {
            self.pos += 1;
        } else if (b'1'..=b'9').contains(&self.b[self.pos]) {
            while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        } else {
            return false;
        }
        if self.b.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            if self
                .b
                .get(self.pos)
                .is_none_or(|byte| !byte.is_ascii_digit())
            {
                return false;
            }
            while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        if matches!(self.b.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.b.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if self
                .b
                .get(self.pos)
                .is_none_or(|byte| !byte.is_ascii_digit())
            {
                return false;
            }
            while self.pos < self.b.len() && self.b[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
        }
        let end = self.pos;
        let raw = String::from_utf8_lossy(&self.b[start..end]).into_owned();
        if !self.all_unsafe_range && !is_beyond_safe_int(&raw) {
            return true;
        }
        let Ok(f) = raw.parse::<f64>() else {
            return true;
        };
        if !f.is_finite() {
            return true;
        }
        if self.all_unsafe_range && f.abs() <= MAX_SAFE_INT_F {
            return true;
        }
        let (exact, wild) = self.format_paths();
        self.nums.push(JsonNum {
            start,
            end,
            raw,
            f,
            exact,
            wild,
        });
        true
    }

    fn format_paths(&self) -> (String, String) {
        let mut exact = String::new();
        let mut wild = String::new();
        for seg in &self.path {
            if seg.is_element {
                exact.push('[');
                exact.push_str(&seg.index.to_string());
                exact.push(']');
                wild.push_str("[*]");
            } else {
                let prefix = format!("k{}:", seg.key.len());
                exact.push_str(&prefix);
                exact.push_str(&seg.key);
                wild.push_str(&prefix);
                wild.push_str(&seg.key);
            }
        }
        (exact, wild)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_payloads_skip_the_scan_and_strings_do_not_count() {
        let normal = br#"{"model":"claude-sonnet-4","max_tokens":8192,"messages":[{"role":"user","content":"hello 123456789012345"}]}"#;
        assert!(!has_long_digits(normal));
        assert!(scan_unsafe_ints(normal).is_none());
        let in_string = br#"{"id":"9007199254740993","n":123}"#;
        assert!(has_long_digits(in_string));
        assert!(scan_unsafe_ints(in_string).is_none());
    }

    #[test]
    fn safe_range_integers_are_not_scanned() {
        let safe = br#"{"safe":9007199254740991,"neg":-9007199254740991}"#;
        assert!(scan_unsafe_ints(safe).is_none());
        let unsafe_int = br#"{"id":9007199254740993}"#;
        let scanned = scan_unsafe_ints(unsafe_int).expect("unsafe integer");
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].raw, "9007199254740993");
        assert_eq!(scanned[0].exact, "k2:id");
    }

    #[test]
    fn restore_puts_back_unmodified_literals() {
        let input = br#"{"id":9007199254740993,"neg":-9007199254740993,"u64":18446744073709551615,"huge":1000000000000000000001,"pair":[9007199254740992,9007199254740993]}"#;
        let scanned = scan_unsafe_ints(input).expect("unsafe integers");
        let js_output = br#"{"id":9007199254740992,"neg":-9007199254740992,"u64":18446744073709552000,"huge":1e+21,"pair":[9007199254740992,9007199254740992]}"#;
        let restored = restore_unsafe_ints(js_output, &scanned);
        assert_eq!(
            String::from_utf8(restored).unwrap(),
            r#"{"id":9007199254740993,"neg":-9007199254740993,"u64":18446744073709551615,"huge":1000000000000000000001,"pair":[9007199254740992,9007199254740993]}"#
        );
    }

    #[test]
    fn restore_handles_array_shifts() {
        let input = br#"{"messages":[{"role":"assistant","input":{"order_id":9007199254740993}}]}"#;
        let scanned = scan_unsafe_ints(input).expect("unsafe integers");
        let shifted = br#"{"messages":[{"role":"user","content":"prepended"},{"role":"assistant","input":{"order_id":9007199254740992}}]}"#;
        let restored = restore_unsafe_ints(shifted, &scanned);
        assert_eq!(
            String::from_utf8(restored).unwrap(),
            r#"{"messages":[{"role":"user","content":"prepended"},{"role":"assistant","input":{"order_id":9007199254740993}}]}"#
        );
    }

    #[test]
    fn restore_respects_intentional_edits() {
        let input = br#"{"kept":9007199254740993,"changed_small":9007199254740993,"changed_str":9007199254740993,"changed_other_big":9007199254740993}"#;
        let scanned = scan_unsafe_ints(input).expect("unsafe integers");
        let output = br#"{"kept":9007199254740992,"changed_small":42,"changed_str":"9007199254740993","changed_other_big":9007199254740994}"#;
        let restored = restore_unsafe_ints(output, &scanned);
        let text = String::from_utf8(restored).unwrap();
        for want in [
            r#""kept":9007199254740993"#,
            r#""changed_small":42"#,
            r#""changed_str":"9007199254740993""#,
            r#""changed_other_big":9007199254740994"#,
        ] {
            assert!(text.contains(want), "want {want} in {text}");
        }
    }

    #[test]
    fn restore_drops_missing_destination_and_keeps_unique_fallback() {
        let input = br#"{"a":9007199254740993,"b":[9007199254740993,9007199254740993]}"#;
        let scanned = scan_unsafe_ints(input).expect("unsafe integers");
        // `a` removed, one element removed from `b` (same raw value remains).
        let output = br#"{"b":[9007199254740992]}"#;
        let restored = restore_unsafe_ints(output, &scanned);
        assert_eq!(
            String::from_utf8(restored).unwrap(),
            r#"{"b":[9007199254740993]}"#
        );
    }

    #[test]
    fn restore_returns_input_when_nothing_matched() {
        let input = br#"{"id":9007199254740993}"#;
        let scanned = scan_unsafe_ints(input).expect("unsafe integers");
        let output = br#"{"other":1}"#;
        assert_eq!(restore_unsafe_ints(output, &scanned), output.to_vec());
        assert_eq!(restore_unsafe_ints(output, &[]), output.to_vec());
    }
}
