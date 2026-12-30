//! Reads headings, links, code spans and fences from Markdown. It does not render, so
//! it ignores everything else (ADR 0020).

use crate::{Mention, MentionForm};
use std::collections::{BTreeMap, BTreeSet};

pub struct Part {
    /// Headings around this text, outermost first.
    pub headings: Vec<String>,
    pub start: usize,
    pub end: usize,
    pub mentions: Vec<Mention>,
}

/// Longest accepted link text. Bounds the search for a closing bracket.
const MAX_LINK_TEXT: usize = 1_000;

fn heading(line: &str) -> Option<(usize, String)> {
    let line = line.trim_end();
    let indent = line.len() - line.trim_start_matches(' ').len();
    let line = line.trim_start_matches(' ');
    let level = line.len() - line.trim_start_matches('#').len();
    let rest = &line[level..];
    if indent > 3
        || !(1..=6).contains(&level)
        || !(rest.is_empty() || rest.starts_with([' ', '\t']))
    {
        return None;
    }
    let title = rest.trim();
    let title = match title.trim_end_matches('#') {
        cut if cut.is_empty() || cut.ends_with(' ') => cut.trim_end(),
        _ => title,
    };
    Some((level, title.to_owned()))
}

/// Level of the heading that an underline makes of the line above.
fn underline(line: &str) -> Option<usize> {
    let line = line.trim();
    let all = |c: char| line.len() >= 2 && line.chars().all(|other| other == c);
    match () {
        () if all('=') => Some(1),
        () if all('-') => Some(2),
        () => None,
    }
}

/// `(marker, length)` of a line that opens a fence.
fn fence(line: &str) -> Option<(char, usize)> {
    let line = line.trim_start();
    let marker = line.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let length = line.len() - line.trim_start_matches(marker).len();
    let info = &line[length..];
    (length >= 3 && !(marker == '`' && info.contains('`'))).then_some((marker, length))
}

/// `[label]: destination`
fn definition(line: &str) -> Option<(String, &str)> {
    let (label, rest) = line.trim_start().strip_prefix('[')?.split_once("]:")?;
    let destination = rest.split_whitespace().next()?;
    let destination = destination.trim_start_matches('<').trim_end_matches('>');
    (!label.is_empty()).then(|| (normal(label), destination))
}

fn normal(label: &str) -> String {
    let words: Vec<_> = label.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

pub fn read(text: &str) -> Vec<Part> {
    let mut definitions = BTreeMap::new();
    let mut open: Option<(char, usize)> = None;
    for line in text.lines() {
        match (open, fence(line)) {
            (None, Some(found)) => open = Some(found),
            (Some(o), Some(f)) if closes(line, o, f) => open = None,
            (None, None) => {
                if let Some((label, destination)) = definition(line) {
                    definitions.entry(label).or_insert(destination);
                }
            }
            _ => {}
        }
    }

    let mut parts = vec![Part {
        headings: Vec::new(),
        start: 0,
        end: text.len(),
        mentions: Vec::new(),
    }];
    let mut path: Vec<(usize, String)> = Vec::new();
    // Start of the paragraph being read, and of its last line.
    let mut paragraph: Option<(usize, usize)> = None;
    let mut open: Option<(char, usize, usize)> = None;
    let mut offset = 0;
    let mut front_matter = text.starts_with("---\n") || text.starts_with("---\r\n");
    for (number, line) in text.split_inclusive('\n').enumerate() {
        let start = offset;
        offset += line.len();
        if front_matter {
            front_matter = number == 0 || line.trim_end() != "---";
            continue;
        }
        if let Some((marker, length, from)) = open {
            if fence(line).is_some_and(|found| closes(line, (marker, length), found)) {
                last(&mut parts)
                    .mentions
                    .extend(paths(&text[from..start], from));
                open = None;
            }
            continue;
        }
        let mut new_heading = heading(line).map(|(level, title)| (level, title, start));
        if let (None, Some((from, last_line)), Some(level)) =
            (&new_heading, paragraph, underline(line))
        {
            // Only a paragraph of one line is taken as a title.
            if from == last_line {
                new_heading = Some((level, text[from..start].trim().to_owned(), from));
                paragraph = None;
            }
        }
        let opens = fence(line);
        let ends = new_heading.is_some() || opens.is_some() || line.trim().is_empty();
        if ends || definition(line).is_some() {
            if let Some((from, _)) = paragraph.take() {
                inline(&text[from..start], from, &definitions, last(&mut parts));
            }
        } else {
            paragraph = Some((paragraph.map_or(start, |(from, _)| from), start));
        }
        if let Some((marker, length)) = opens {
            open = Some((marker, length, offset));
        }
        if let Some((level, title, at)) = new_heading {
            path.retain(|(other, _)| *other < level);
            path.push((level, title));
            last(&mut parts).end = at;
            let mut part = Part {
                headings: path.iter().map(|(_, title)| title.clone()).collect(),
                start: at,
                end: text.len(),
                mentions: Vec::new(),
            };
            inline(&text[at..offset], at, &definitions, &mut part);
            parts.push(part);
        }
    }
    if let Some((from, _)) = paragraph {
        inline(&text[from..], from, &definitions, last(&mut parts));
    }
    if let Some((_, _, from)) = open {
        last(&mut parts).mentions.extend(paths(&text[from..], from));
    }
    if text[..parts[0].end].trim().is_empty() {
        parts.remove(0);
    }
    parts
}

fn last(parts: &mut [Part]) -> &mut Part {
    parts.last_mut().expect("never empty")
}

fn closes(line: &str, open: (char, usize), found: (char, usize)) -> bool {
    found.0 == open.0 && found.1 >= open.1 && line.trim().chars().all(|c| c == open.0)
}

/// Length of the run of backticks at the start of `text`.
fn ticks(text: &str) -> usize {
    text.len() - text.trim_start_matches('`').len()
}

/// End of the code span that starts `text`, and its content.
fn code_span(text: &str) -> Option<(usize, &str)> {
    let length = ticks(text);
    let mut at = length;
    while let Some(found) = text[at..].find('`') {
        at += found;
        let run = ticks(&text[at..]);
        if run == length {
            return Some((at + run, &text[length..at]));
        }
        at += run;
    }
    None
}

/// Position of the bracket that closes the one starting `text`.
fn closing(text: &str, (open, close): (u8, u8)) -> Option<usize> {
    let end = (0..=MAX_LINK_TEXT.min(text.len()))
        .rev()
        .find(|end| text.is_char_boundary(*end))?;
    let text = &text[..end];
    let bytes = text.as_bytes();
    if bytes.first() != Some(&open) {
        return None;
    }
    let (mut depth, mut at) = (0usize, 0);
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'`' => {
                at += code_span(&text[at..]).map_or(ticks(&text[at..]), |(end, _)| end);
                continue;
            }
            byte if byte == open => depth += 1,
            byte if byte == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(at);
                }
            }
            _ => {}
        }
        at += 1;
    }
    None
}

fn inline(text: &str, base: usize, definitions: &BTreeMap<String, &str>, part: &mut Part) {
    let mut add = |form, mention: &str, start: usize, end: usize| {
        part.mentions.push(Mention {
            form,
            text: mention.trim().to_owned(),
            start_byte: base + start,
            end_byte: base + end,
        });
    };
    let bytes = text.as_bytes();
    let mut at = 0;
    // A run without a partner is common in broken text; look for each length once.
    let mut unmatched = Vec::new();
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => {
                let run = ticks(&text[at..]);
                let found = match unmatched.contains(&run) {
                    true => None,
                    false => code_span(&text[at..]),
                };
                match found {
                    Some((length, code)) => {
                        add(MentionForm::CodeSpan, code, at, at + length);
                        at += length;
                    }
                    None => {
                        unmatched.push(run);
                        at += run;
                    }
                }
            }
            b'[' => {
                let Some(close) = closing(&text[at..], (b'[', b']')) else {
                    at += 1;
                    continue;
                };
                let label = &text[at + 1..at + close];
                let after = at + close + 1;
                let next = bytes.get(after);
                // The text of a link names its destination, so its code spans are not
                // mentions of their own.
                if let (Some(b'('), Some(end)) = (next, closing(&text[after..], (b'(', b')'))) {
                    let inner = &text[after + 1..after + end];
                    let destination = inner.split_whitespace().next().unwrap_or_default();
                    let destination = destination.trim_start_matches('<').trim_end_matches('>');
                    let end = after + end + 1;
                    add(MentionForm::Link, destination, at, end);
                    at = end;
                    continue;
                }
                let mut end = after;
                let mut reference = label;
                if let (Some(b'['), Some(close)) = (next, closing(&text[after..], (b'[', b']'))) {
                    if close > 1 {
                        reference = &text[after + 1..after + close];
                    }
                    end = after + close + 1;
                }
                let name = reference.trim();
                if let Some(destination) = definitions.get(&normal(reference)) {
                    add(MentionForm::Link, destination, at, end);
                    at = end;
                } else if let Some(name) = name
                    .strip_prefix('`')
                    .and_then(|name| name.strip_suffix('`'))
                {
                    // rustdoc takes the text itself as the path.
                    add(MentionForm::Link, name, at, end);
                    at = end;
                } else {
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
}

/// File paths and names with `::` in code or plain text.
pub fn paths(text: &str, base: usize) -> Vec<Mention> {
    let part_of_path = |c: char| c.is_alphanumeric() || "_:/.-".contains(c);
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut at = 0;
    for word in text.split(|c: char| !part_of_path(c)) {
        let start = at + (word.len() - word.trim_start_matches([':', '.', '-']).len());
        at += word.len();
        let trimmed = word.trim_matches([':', '.', '-']);
        // The separator after the word.
        at += text[at..].chars().next().map_or(0, char::len_utf8);
        let is_url = trimmed.contains("://") || trimmed.starts_with("//");
        let named = trimmed.contains("::") || trimmed.contains('/');
        if !is_url && named && seen.insert(trimmed) {
            out.push(Mention {
                form: MentionForm::Fence,
                text: trimmed.to_owned(),
                start_byte: base + start,
                end_byte: base + start + trimmed.len(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mentions(text: &str) -> Vec<(MentionForm, String)> {
        let parts = read(text);
        for mention in parts.iter().flat_map(|p| &p.mentions) {
            assert!(text.get(mention.start_byte..mention.end_byte).is_some());
        }
        let mentions = parts.into_iter().flat_map(|p| p.mentions);
        mentions.map(|m| (m.form, m.text)).collect()
    }

    #[test]
    fn headings_form_a_tree_and_code_is_not_a_heading() {
        let text = "---\ntitle: x\n---\nintro\n\nTop\n===\na\n## One #\n```sh\n# no\n```\n#nope\n### Deep\nb\n\nTwo\n---\n\n| a |\n|---|\n";
        let parts = read(text);
        let found: Vec<_> = parts.iter().map(|p| p.headings.join("/")).collect();
        assert_eq!(found, ["", "Top", "Top/One", "Top/One/Deep", "Top/Two"]);
        let covered: String = parts.iter().map(|p| &text[p.start..p.end]).collect();
        assert_eq!(covered, text, "sections cover the text once");
        assert_eq!(read("# A\n").len(), 1);
        assert!(read(" \n").is_empty());
    }

    #[test]
    fn links_code_spans_and_fences_are_found() {
        use MentionForm::{CodeSpan, Fence, Link};
        let text = "See [`A`], [b](src/b.rs \"t\"), [c][D], [`io`], `x` and ``a`b``.\n\
                    [not a link] \\[`y`] ![i](p.png) `open\n\n\
                    [d]: struct.D.html\n[`io`]: https://e.org/io\n\n\
                    ```\nuse a::b; a::b(); let x = src/m.rs; https://e.org/a::b\n```\n";
        let expected = [
            (Link, "A"),
            (Link, "src/b.rs"),
            (Link, "struct.D.html"),
            (Link, "https://e.org/io"),
            (CodeSpan, "x"),
            (CodeSpan, "a`b"),
            (CodeSpan, "y"),
            (Link, "p.png"),
            (Fence, "a::b"),
            (Fence, "src/m.rs"),
        ];
        assert_eq!(mentions(text), expected.map(|(f, t)| (f, t.to_owned())));
    }

    #[test]
    fn hostile_text_is_read_quickly() {
        let started = std::time::Instant::now();
        for text in ["[", "`a", "[`", "](", "``` \n", "# \n", "é[`é`]"] {
            read(&text.repeat(10_000));
        }
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
