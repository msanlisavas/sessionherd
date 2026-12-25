//! Takes keys out of what a command prints.
use crate::paths;

/// Shorter values would match by accident.
pub const SHORTEST: usize = 6;

#[derive(Default, Clone)]
pub struct Redactor {
    /// What to look for, longest first, and what to print instead.
    patterns: Vec<(Vec<u8>, String)>,
    held: Vec<u8>,
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    // Only whole groups: the end depends on what follows.
    for group in bytes.chunks_exact(3) {
        let n = (group[0] as u32) << 16 | (group[1] as u32) << 8 | group[2] as u32;
        out.extend([18, 12, 6, 0].map(|shift| DIGITS[(n >> shift) as usize & 63] as char));
    }
    out
}

fn percent(text: &str) -> String {
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    text.bytes().map(|b| if plain(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// The password in `postgres://user:password@host`.
fn password_in(url: &str) -> Option<&str> {
    let (login, _) = url.split_once("://")?.1.rsplit_once('@')?;
    Some(login.split_once(':')?.1)
}

impl Redactor {
    pub fn add(&mut self, name: &str, value: &str) {
        let shown = format!("[key {}]", paths::clean(name));
        for value in [Some(value), password_in(value)].into_iter().flatten() {
            if value.len() < SHORTEST {
                continue;
            }
            let json = serde_json::to_string(value).unwrap_or_default();
            let forms = [
                value.to_string(),
                json.trim_matches('"').to_string(),
                percent(value),
                base64(value.as_bytes()),
            ];
            for form in forms.into_iter().filter(|f| f.len() >= SHORTEST) {
                if !self.patterns.iter().any(|(p, _)| p == form.as_bytes()) {
                    self.patterns.push((form.into_bytes(), shown.clone()));
                }
            }
        }
        // An SSH key can also be printed with other line breaks, or in part.
        if value.contains('\n') {
            for line in value.lines().filter(|l| l.len() >= 16 && !l.starts_with("-----")) {
                if !self.patterns.iter().any(|(p, _)| p == line.as_bytes()) {
                    self.patterns.push((line.into(), shown.clone()));
                }
            }
        }
        self.patterns.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    }

    /// What can be printed now. The start of a possible key waits for the rest.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.held.extend_from_slice(bytes);
        let mut out = Vec::with_capacity(self.held.len());
        let mut at = 0;
        while at < self.held.len() {
            let rest = &self.held[at..];
            if self.patterns.iter().any(|(p, _)| p.len() > rest.len() && p.starts_with(rest)) {
                break;
            }
            if let Some((p, shown)) = self.patterns.iter().find(|(p, _)| rest.starts_with(p)) {
                out.extend_from_slice(shown.as_bytes());
                at += p.len();
            } else {
                out.push(rest[0]);
                at += 1;
            }
        }
        self.held.drain(..at);
        out
    }

    /// The end of the output. Most of a key is hidden like all of it.
    pub fn finish(&mut self) -> Vec<u8> {
        let held = std::mem::take(&mut self.held);
        let mut out = Vec::new();
        let mut rest = &held[..];
        while !rest.is_empty() {
            let whole = self.patterns.iter().find(|(p, _)| rest.starts_with(p));
            let part = self.patterns.iter().find(|(p, _)| rest.len() >= SHORTEST && p.starts_with(rest));
            let (skip, shown) = match (part, whole) {
                (Some((_, shown)), _) => (rest.len(), shown.as_bytes()),
                (None, Some((p, shown))) => (p.len(), shown.as_bytes()),
                (None, None) => (1, &rest[..1]),
            };
            out.extend_from_slice(shown);
            rest = &rest[skip..];
        }
        out
    }

    pub fn text(&self, text: &str) -> String {
        let mut own = Redactor { patterns: self.patterns.clone(), held: Vec::new() };
        let mut out = own.feed(text.as_bytes());
        out.extend(own.finish());
        String::from_utf8_lossy(&out).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(value: &str) -> Redactor {
        let mut r = Redactor::default();
        r.add("K", value);
        r
    }

    #[test]
    fn a_key_split_anywhere_is_found() {
        let text = b"a sk_live_123 b sk_live_123";
        for size in 1..text.len() {
            let mut r = with("sk_live_123");
            let mut out: Vec<u8> = text.chunks(size).flat_map(|c| r.feed(c)).collect();
            out.extend(r.finish());
            assert_eq!(String::from_utf8(out).unwrap(), "a [key K] b [key K]", "pieces of {size}");
        }
    }

    #[test]
    fn a_prompt_does_not_wait() {
        assert_eq!(with("sk_live_123").feed(b"Continue? "), b"Continue? ");
    }

    #[test]
    fn other_spellings_are_found() {
        // base64 of `abc"/+defgh` and its first eight characters alone.
        let r = with("abc\"/+defgh");
        assert_eq!(r.text(r#"{"k":"abc\"/+defgh"}"#), r#"{"k":"[key K]"}"#);
        assert_eq!(r.text("?k=abc%22%2F%2Bdefgh&x"), "?k=[key K]&x");
        assert!(!r.text("YWJjIi8rZGVmZ2g=").contains("YWJj"));
        assert_eq!(r.text("cut abc\"/+de"), "cut [key K]");
        assert_eq!(with("postgres://me:s3cr3t-pw@db/x").text("password s3cr3t-pw"), "password [key K]");
    }

    #[test]
    fn a_key_of_several_lines_is_found_in_parts() {
        let r = with("-----BEGIN X-----\nabcdefghijklmnopqr\n0123456789abcdefgh\n-----END X-----\n");
        assert_eq!(r.text("a\r\nabcdefghijklmnopqr\r\nb"), "a\r\n[key K]\r\nb");
        assert_eq!(r.text("0123456789abcdefgh"), "[key K]");
    }

    #[test]
    fn a_key_that_begins_another_one() {
        let mut r = with("abcdef");
        r.add("LONG", "abcdefghij");
        assert_eq!(r.text("abcdefghij abcdef abcdefgX"), "[key LONG] [key K] [key K]gX");
        assert_eq!(r.text("x"), "x");
        assert_eq!(with("3000").text("port 3000"), "port 3000");
    }
}
