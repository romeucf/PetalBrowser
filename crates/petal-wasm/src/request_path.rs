use std::borrow::Cow;

#[derive(Debug)]
pub(super) struct RequestPath {
    raw: String,
    decoded: Option<String>,
}

impl RequestPath {
    pub(super) fn new(raw: &str) -> Self {
        let decoded = match unescape(raw) {
            Cow::Owned(decoded) => Some(decoded),
            Cow::Borrowed(_) => None,
        };
        Self {
            raw: raw.to_owned(),
            decoded,
        }
    }

    pub(super) fn matches(&self, request: &str) -> bool {
        if matches_glob(&self.raw, request) {
            return true;
        }
        let pattern = self.decoded.as_deref().unwrap_or(&self.raw);
        let decoded_request = unescape(request);
        pattern.strip_suffix("/*") == Some(&decoded_request)
            || (self.decoded.is_some() || matches!(decoded_request, Cow::Owned(_)))
                && matches_glob(pattern, &decoded_request)
    }
}

fn matches_glob(pattern: &str, request: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == request;
    };
    let (middle, suffix) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut remaining) = request
        .strip_prefix(prefix)
        .and_then(|tail| tail.strip_suffix(suffix))
    else {
        return false;
    };
    for literal in middle.split('*').filter(|part| !part.is_empty()) {
        let Some(start) = remaining.find(literal) else {
            return false;
        };
        remaining = &remaining[start + literal.len()..];
    }
    true
}

fn unescape(text: &str) -> Cow<'_, str> {
    let Some(first_escape) = text.find('%') else {
        return Cow::Borrowed(text);
    };
    let mut copied_until = 0;
    let mut remaining = &text[first_escape..];
    let mut decoded = None;
    while let Some(body) = remaining.strip_prefix('%') {
        let offset = text.len() - remaining.len();
        if let Some((character, consumed)) = escaped_character(remaining) {
            let output = decoded.get_or_insert_with(|| String::with_capacity(text.len()));
            output.push_str(&text[copied_until..offset]);
            output.push(character);
            copied_until = offset + consumed;
            remaining = &text[copied_until..];
        } else {
            remaining = body;
        }
        remaining = &remaining[remaining.find('%').unwrap_or(remaining.len())..];
    }
    if let Some(mut output) = decoded {
        output.push_str(&text[copied_until..]);
        Cow::Owned(output)
    } else {
        Cow::Borrowed(text)
    }
}

fn escaped_character(input: &str) -> Option<(char, usize)> {
    let mut bytes = [0; 4];
    let escape = |index| {
        let [b'%', high, low] = input.as_bytes().get(index..index + 3)? else {
            return None;
        };
        let high = char::from(*high).to_digit(16)?;
        let low = char::from(*low).to_digit(16)?;
        u8::try_from(high * 16 + low).ok()
    };
    bytes[0] = escape(0)?;
    let count = match bytes[0] {
        0..=0x7f => 1,
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => return None,
    };
    for (index, byte) in bytes[..count].iter_mut().enumerate().skip(1) {
        *byte = escape(index * 3)?;
    }
    let character = std::str::from_utf8(&bytes[..count]).ok()?.chars().next()?;
    can_unescape(character).then_some((character, count * 3))
}

fn can_unescape(character: char) -> bool {
    // Chromium's normal URL unescaping preserves delimiters and encoded
    // characters that can visually obscure or spoof parts of the URL.
    if character.is_ascii() {
        return character.is_ascii_alphanumeric()
            || matches!(character, '"' | '-' | '<' | '>' | '_' | '~');
    }
    !matches!(
        character as u32,
        0x0085 | 0x00a0 | 0x00ad | 0x034f | 0x0600..=0x0605 | 0x061c | 0x06dd
            | 0x070f | 0x08e2 | 0x115f..=0x1160 | 0x1680 | 0x17b4..=0x17b5
            | 0x180b..=0x180e | 0x2000..=0x200f | 0x2028..=0x202f | 0x205f..=0x206f
            | 0x2800 | 0x3000 | 0x3164 | 0xfe00..=0xfe0f | 0xfeff | 0xffa0 | 0xfff0..=0xfffb
            | 0x110bd | 0x110cd | 0x13430..=0x13438 | 0x1bca0..=0x1bca3 | 0x1d173..=0x1d17a
            | 0x1f50f..=0x1f510 | 0x1f512..=0x1f513 | 0xe0000..=0xe0fff
    )
}
