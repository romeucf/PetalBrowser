//! Local-only HTML (Netscape Bookmark File 1) and JSON bookmark export/import.
//!
//! Cloud sync and user accounts are permanently forbidden (Section 5C).

use std::fmt::Write as _;

use petal_core::{BookmarkRecord, StorageError};

/// Exports bookmarks to a Netscape-compatible local HTML document.
pub fn export_bookmarks_html(bookmarks: &[BookmarkRecord]) -> String {
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<TITLE>Petal Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    for bm in bookmarks {
        let escaped_url = escape_html(&bm.url);
        let escaped_title = escape_html(&bm.title);
        let _ = writeln!(
            out,
            "    <DT><A HREF=\"{escaped_url}\" ADD_DATE=\"{}\">{escaped_title}</A>",
            bm.created_at_secs
        );
    }
    out.push_str("</DL><p>\n");
    out
}

/// Exports bookmarks to a self-contained local JSON array string.
pub fn export_bookmarks_json(bookmarks: &[BookmarkRecord]) -> String {
    let mut out = String::from("[");
    for (idx, bm) in bookmarks.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"id\":{},\"title\":\"{}\",\"url\":\"{}\",\"folder\":\"{}\",\"created_at_secs\":{}}}",
            bm.id,
            escape_json(&bm.title),
            escape_json(&bm.url),
            escape_json(&bm.folder),
            bm.created_at_secs,
        );
    }
    out.push(']');
    out
}

/// Parses a local JSON array produced by [`export_bookmarks_json`] without external crates.
pub fn import_bookmarks_json(input: &str) -> Result<Vec<BookmarkRecord>, StorageError> {
    let trimmed = input.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Err(StorageError::FormatError(
            "bookmarks JSON must be an array".to_owned(),
        ));
    }
    let body = trimmed[1..trimmed.len() - 1].trim();
    if body.is_empty() {
        return Ok(Vec::new());
    }

    let mut records = Vec::new();
    let mut cursor = 0_usize;
    let bytes = body.as_bytes();
    while cursor < bytes.len() {
        while cursor < bytes.len() && (bytes[cursor].is_ascii_whitespace() || bytes[cursor] == b',')
        {
            cursor += 1;
        }
        if cursor >= bytes.len() {
            break;
        }
        if bytes[cursor] != b'{' {
            return Err(StorageError::FormatError(
                "expected JSON object in bookmarks array".to_owned(),
            ));
        }
        let obj_end = find_matching_brace(body, cursor)?;
        let obj_slice = &body[cursor + 1..obj_end];
        records.push(parse_bookmark_object(obj_slice)?);
        cursor = obj_end + 1;
    }
    Ok(records)
}

fn find_matching_brace(s: &str, open_idx: usize) -> Result<usize, StorageError> {
    let mut in_string = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    for (offset, ch) in s[open_idx..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(open_idx + offset);
                }
            }
            _ => {}
        }
    }
    Err(StorageError::FormatError(
        "unterminated JSON object in bookmarks array".to_owned(),
    ))
}

fn parse_bookmark_object(obj: &str) -> Result<BookmarkRecord, StorageError> {
    let mut id: i64 = 0;
    let mut title = String::new();
    let mut url = String::new();
    let mut folder = String::new();
    let mut created_at_secs: i64 = 0;

    let mut chars = obj.char_indices().peekable();
    while let Some(&(_, ch)) = chars.peek() {
        if ch.is_ascii_whitespace() || ch == ',' {
            chars.next();
            continue;
        }
        let key = read_json_string(obj, &mut chars)?;
        skip_ws(&mut chars);
        match chars.next() {
            Some((_, ':')) => {}
            _ => {
                return Err(StorageError::FormatError(
                    "expected ':' after JSON key".to_owned(),
                ));
            }
        }
        skip_ws(&mut chars);
        match key.as_str() {
            "id" => id = read_json_i64(obj, &mut chars)?,
            "created_at_secs" => created_at_secs = read_json_i64(obj, &mut chars)?,
            "title" => title = read_json_string(obj, &mut chars)?,
            "url" => url = read_json_string(obj, &mut chars)?,
            "folder" => folder = read_json_string(obj, &mut chars)?,
            _ => {
                // Ignore forward-compatible unknown fields cleanly.
                if matches!(chars.peek(), Some(&(_, '"'))) {
                    let _ = read_json_string(obj, &mut chars)?;
                } else {
                    let _ = read_json_i64(obj, &mut chars)?;
                }
            }
        }
    }

    if url.is_empty() {
        return Err(StorageError::FormatError(
            "bookmark JSON object missing required 'url' field".to_owned(),
        ));
    }

    Ok(BookmarkRecord {
        id,
        title,
        url,
        folder,
        created_at_secs,
    })
}

fn skip_ws(chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>) {
    while matches!(chars.peek(), Some(&(_, c)) if c.is_ascii_whitespace()) {
        chars.next();
    }
}

fn read_json_string(
    _src: &str,
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
) -> Result<String, StorageError> {
    if !matches!(chars.next(), Some((_, '"'))) {
        return Err(StorageError::FormatError(
            "expected opening '\"' for JSON string".to_owned(),
        ));
    }
    let mut out = String::new();
    while let Some((_, ch)) = chars.next() {
        match ch {
            '"' => return Ok(out),
            '\\' => match chars.next() {
                Some((_, '"')) => out.push('"'),
                Some((_, '\\')) => out.push('\\'),
                Some((_, 'n')) => out.push('\n'),
                Some((_, 'r')) => out.push('\r'),
                Some((_, 't')) => out.push('\t'),
                Some((_, other)) => out.push(other),
                None => {
                    return Err(StorageError::FormatError(
                        "unterminated JSON escape".to_owned(),
                    ));
                }
            },
            other => out.push(other),
        }
    }
    Err(StorageError::FormatError(
        "unterminated JSON string".to_owned(),
    ))
}

fn read_json_i64(
    src: &str,
    chars: &mut std::iter::Peekable<std::str::CharIndices<'_>>,
) -> Result<i64, StorageError> {
    let start = chars
        .peek()
        .map(|&(idx, _)| idx)
        .ok_or_else(|| StorageError::FormatError("unexpected EOF reading integer".to_owned()))?;
    let mut end = start;
    while let Some(&(idx, ch)) = chars.peek() {
        if ch.is_ascii_digit() || (idx == start && ch == '-') {
            end = idx + ch.len_utf8();
            chars.next();
        } else {
            break;
        }
    }
    src[start..end]
        .parse::<i64>()
        .map_err(|err| StorageError::FormatError(format!("invalid integer in JSON: {err}")))
}

pub(crate) fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn escape_json(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}
