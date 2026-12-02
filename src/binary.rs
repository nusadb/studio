//! Binary values in the value panel: a hex dump, and a picture when the bytes are an image.
//! The grid gets bytea values as `\x` and hex digits.

/// The bytes of a value written as `\x0102ff`, or `None` for anything else.
#[must_use]
pub fn bytes_of(text: &str) -> Option<Vec<u8>> {
    let hex = text.strip_prefix("\\x")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The image format of `bytes`, by its signature: the file extension to load it with.
#[must_use]
pub fn image_kind(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.starts_with(b"GIF8") {
        Some("gif")
    } else if bytes.starts_with(b"BM") {
        Some("bmp")
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"<svg") || bytes.starts_with(b"<?xml") {
        Some("svg")
    } else {
        None
    }
}

/// A hex dump: offset, sixteen bytes, and the printable characters, at most `limit` bytes.
#[must_use]
pub fn hex_dump(bytes: &[u8], limit: usize) -> String {
    let mut out = String::new();
    for (line, chunk) in bytes.chunks(16).take(limit.div_ceil(16)).enumerate() {
        let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
        let text: String = chunk
            .iter()
            .map(|b| {
                if b.is_ascii_graphic() || *b == b' ' {
                    char::from(*b)
                } else {
                    '.'
                }
            })
            .collect();
        out.push_str(&format!(
            "{:08x}  {:<47}  {text}\n",
            line * 16,
            hex.join(" ")
        ));
    }
    if bytes.len() > limit {
        out.push_str(&format!("… {} more bytes", bytes.len() - limit));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytea_text_becomes_bytes_and_images_are_recognised() {
        assert_eq!(bytes_of("\\x0102ff"), Some(vec![1, 2, 255]));
        assert_eq!(bytes_of("hello"), None);
        assert_eq!(image_kind(&[0x89, b'P', b'N', b'G', 0]), Some("png"));
        assert_eq!(image_kind(&[1, 2, 3]), None);
        let dump = hex_dump(b"AB\x00", 4096);
        assert!(dump.starts_with("00000000  41 42 00"));
        assert!(dump.trim_end().ends_with("AB."));
    }
}
