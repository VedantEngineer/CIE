//! Places and evidence as bytes. The file is not written down, because the set names it.
//!
//! Numbers have seven bits in each byte, the lowest first; the eighth bit says that more
//! follow. Texts have their length in front.

use crate::{Result, StoreError};
use cie_core::{ArtifactId, EvidenceRef, SourceSpan};
use serde::{Deserialize, Serialize};

const SPAN: u8 = 1;
const INDEX: u8 = 2;
const MANIFEST: u8 = 3;
/// Rare forms, and evidence with a confidence.
const OTHER: u8 = 0;

#[derive(Debug, Clone, PartialEq)]
pub struct Packed {
    pub origin: i64,
    pub confidence: Option<f32>,
    pub reference: EvidenceRef,
}

#[derive(Serialize, Deserialize)]
struct Other {
    confidence: Option<f32>,
    reference: EvidenceRef,
}

/// The file of a set, as far as places name it.
#[derive(Debug, Clone)]
pub struct Place {
    pub artifact: ArtifactId,
    pub path: String,
}

fn put(out: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        out.push(number as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    put(out, text.len() as u64);
    out.extend(text.as_bytes());
}

struct Reader<'a>(&'a [u8]);

fn damaged() -> StoreError {
    StoreError::Damaged("packed evidence ends too early".into())
}

impl<'a> Reader<'a> {
    fn byte(&mut self) -> Result<u8> {
        let (first, rest) = self.0.split_first().ok_or_else(damaged)?;
        self.0 = rest;
        Ok(*first)
    }

    fn number(&mut self) -> Result<u64> {
        let mut out = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            out |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(out);
            }
        }
        Err(damaged())
    }

    fn small(&mut self) -> Result<u32> {
        self.number()?.try_into().map_err(|_| damaged())
    }

    fn text(&mut self) -> Result<&'a str> {
        let length = self.number()? as usize;
        if length > self.0.len() {
            return Err(damaged());
        }
        let (text, rest) = self.0.split_at(length);
        self.0 = rest;
        std::str::from_utf8(text).map_err(|_| damaged())
    }

    fn span(&mut self, artifact: &ArtifactId) -> Result<SourceSpan> {
        Ok(SourceSpan {
            artifact_id: artifact.clone(),
            start_byte: self.small()?,
            end_byte: self.small()?,
            start_line: self.small()?,
            start_col: self.small()?,
            end_line: self.small()?,
            end_col: self.small()?,
        })
    }
}

fn put_span(out: &mut Vec<u8>, span: &SourceSpan) {
    for number in [
        span.start_byte,
        span.end_byte,
        span.start_line,
        span.start_col,
        span.end_line,
        span.end_col,
    ] {
        put(out, number.into());
    }
}

pub fn pack_span(span: &SourceSpan) -> Vec<u8> {
    let mut out = Vec::new();
    put_span(&mut out, span);
    out
}

pub fn unpack_span(bytes: &[u8], artifact: &ArtifactId) -> Result<SourceSpan> {
    let mut reader = Reader(bytes);
    let span = reader.span(artifact)?;
    if reader.0.is_empty() {
        Ok(span)
    } else {
        Err(damaged())
    }
}

/// Line and column of `path:line:column`, if that is exactly how it is written.
fn position(locator: &str, path: &str) -> Option<(u32, u32)> {
    let (line, column) = locator
        .strip_prefix(path)?
        .strip_prefix(':')?
        .split_once(':')?;
    let position = (line.parse().ok()?, column.parse().ok()?);
    (format!("{path}:{}:{}", position.0, position.1) == locator).then_some(position)
}

pub fn pack(evidence: &[Packed], place: &Place) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for one in evidence {
        put(&mut out, one.origin as u64);
        let plain = one.confidence.is_none();
        match &one.reference {
            EvidenceRef::SourceSpan { span } if plain && span.artifact_id == place.artifact => {
                out.push(SPAN);
                put_span(&mut out, span);
                continue;
            }
            EvidenceRef::IndexRecord { locator } if plain => {
                if let Some((line, column)) = position(locator, &place.path) {
                    out.push(INDEX);
                    put(&mut out, line.into());
                    put(&mut out, column.into());
                    continue;
                }
            }
            EvidenceRef::Manifest {
                artifact_id,
                locator,
            } if plain && *artifact_id == place.artifact => {
                out.push(MANIFEST);
                put_text(&mut out, locator);
                continue;
            }
            _ => {}
        }
        out.push(OTHER);
        let other = Other {
            confidence: one.confidence,
            reference: one.reference.clone(),
        };
        let text = serde_json::to_string(&other);
        put_text(
            &mut out,
            &text.map_err(|e| StoreError::Refused(e.to_string()))?,
        );
    }
    Ok(out)
}

pub fn unpack(bytes: &[u8], place: &Place) -> Result<Vec<Packed>> {
    let mut reader = Reader(bytes);
    let mut out = Vec::new();
    while !reader.0.is_empty() {
        let origin = reader.number()? as i64;
        let mut confidence = None;
        let reference = match reader.byte()? {
            SPAN => EvidenceRef::SourceSpan {
                span: reader.span(&place.artifact)?,
            },
            INDEX => EvidenceRef::IndexRecord {
                locator: format!("{}:{}:{}", place.path, reader.small()?, reader.small()?),
            },
            MANIFEST => EvidenceRef::Manifest {
                artifact_id: place.artifact.clone(),
                locator: reader.text()?.to_owned(),
            },
            OTHER => {
                let other: Other = serde_json::from_str(reader.text()?).map_err(|_| damaged())?;
                confidence = other.confidence;
                other.reference
            }
            _ => return Err(damaged()),
        };
        out.push(Packed {
            origin,
            confidence,
            reference,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_form_comes_back_unchanged() {
        let place = Place {
            artifact: ArtifactId::from_raw("a"),
            path: "src/a:b.rs".into(),
        };
        let span = |artifact: &str| EvidenceRef::SourceSpan {
            span: SourceSpan {
                artifact_id: ArtifactId::from_raw(artifact),
                start_byte: 0,
                end_byte: u32::MAX,
                start_line: 127,
                start_col: 128,
                end_line: 16_384,
                end_col: 1,
            },
        };
        let index = |locator: &str| EvidenceRef::IndexRecord {
            locator: locator.into(),
        };
        let manifest = |artifact: &str| EvidenceRef::Manifest {
            artifact_id: ArtifactId::from_raw(artifact),
            locator: "dependencies.größe".into(),
        };
        let forms = [
            span("a"),
            span("other"),
            index("src/a:b.rs:12:300"),
            index("src/a:b.rs:012:3"),
            index("other.rs:1:2"),
            index("strange"),
            manifest("a"),
            manifest("other"),
            EvidenceRef::ExternalRecord {
                system: "s".into(),
                record_id: "r".into(),
            },
        ];
        let mut all = Vec::new();
        for (at, reference) in forms.into_iter().enumerate() {
            for confidence in [None, Some(0.1)] {
                all.push(Packed {
                    origin: at as i64 * 1_000,
                    confidence,
                    reference: reference.clone(),
                });
            }
        }
        let bytes = pack(&all, &place).unwrap();
        assert_eq!(unpack(&bytes, &place).unwrap(), all);
        for cut in 1..bytes.len() {
            // Never a panic, and never the same facts from fewer bytes.
            assert!(unpack(&bytes[..cut], &place).map_or(true, |found| found != all));
        }
        let small = pack(&all[..1], &place).unwrap();
        assert!(
            small.len() < 16,
            "a place takes a few bytes, not {}",
            small.len()
        );
    }
}
