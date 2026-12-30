//! Removes comment markers from a documentation comment, remembering where each line
//! stood in the source.

pub struct Content {
    pub text: String,
    /// `(offset in text, offset in source)` of the start of each line.
    lines: Vec<(usize, usize)>,
}

impl Content {
    pub fn source_offset(&self, offset: usize) -> usize {
        let line = self.lines.partition_point(|(start, _)| *start <= offset);
        match line.checked_sub(1).map(|line| self.lines[line]) {
            Some((text, source)) => source + (offset - text),
            None => 0,
        }
    }
}

/// `source` starts with a documentation comment and may hold attributes and ordinary
/// comments between its lines, which are left out.
pub fn content(source: &str) -> Content {
    let mut out = Content {
        text: String::new(),
        lines: Vec::new(),
    };
    let mut in_block = false;
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let mut rest = body.trim_start();
        if in_block {
            // A leading `*` is decoration, unless it starts a list or bold text.
            if let Some(after) = rest.strip_prefix('*') {
                if after.is_empty() || after.starts_with([' ', '/']) {
                    rest = if after.starts_with('/') { rest } else { after };
                }
            } else {
                rest = body;
            }
        } else if let Some(after) = rest.strip_prefix("/**").or(rest.strip_prefix("/*!")) {
            in_block = true;
            rest = after;
        } else if rest.starts_with("////") {
            offset += line.len();
            continue;
        } else if let Some(after) = rest.strip_prefix("///").or(rest.strip_prefix("//!")) {
            rest = after;
        } else {
            offset += line.len();
            continue;
        }
        if in_block {
            if let Some(end) = rest.find("*/") {
                rest = &rest[..end];
                in_block = false;
            }
        }
        // `rest` is a part of `line`; one space after the marker is not content.
        let rest = rest.strip_prefix(' ').unwrap_or(rest);
        let column = rest.as_ptr() as usize - line.as_ptr() as usize;
        out.lines.push((out.text.len(), offset + column));
        out.text.push_str(rest);
        out.text.push('\n');
        offset += line.len();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markers_go_and_positions_stay() {
        for (source, text) in [
            ("/// a\n#[inline]\n    ///  b\n//// no\n///", "a\n b\n\n"),
            ("//! a\r\n//! b", "a\nb\n"),
            ("/** a\n * b\n * * c\n */", "a\nb\n* c\n\n"),
            (
                "/*!\nCrate `x`\n\n    code\n*/",
                "\nCrate `x`\n\n   code\n\n",
            ),
        ] {
            let content = content(source);
            assert_eq!(content.text, text, "{source}");
            for word in ["a", "b", "x"] {
                if let Some(at) = content.text.find(word) {
                    let at = content.source_offset(at);
                    assert!(source[at..].starts_with(word), "{source}: {word}");
                }
            }
        }
    }
}
