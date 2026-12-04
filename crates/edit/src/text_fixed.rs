//! Edit text-show operands without moving surviving glyphs or changing the line matrix.
use super::*;
use std::collections::{BTreeMap, HashSet};

fn invalid(message: &str) -> EditError {
    EditError::Invalid(message.into())
}

/// Match a single contiguous edit for callers that only have the final string.
pub fn fixed_source_chars(source: &str, draft: &str) -> Vec<Option<usize>> {
    let old: Vec<_> = source.char_indices().collect();
    let new: Vec<_> = draft.chars().collect();
    let prefix = old.iter().zip(&new).take_while(|((_, a), b)| a == *b).count();
    let suffix = old.iter().rev().zip(new.iter().rev()).take(old.len().min(new.len()) - prefix).take_while(|((_, a), b)| a == *b).count();
    let mut mapping = vec![None; new.len()];
    for (dest, (byte, _)) in mapping.iter_mut().zip(&old).take(prefix) {
        *dest = Some(*byte);
    }
    for (dest, (byte, _)) in mapping.iter_mut().rev().zip(old.iter().rev()).take(suffix) {
        *dest = Some(*byte);
    }
    mapping
}

struct Changes {
    retained: HashSet<usize>,
    inserts: BTreeMap<usize, String>,
}

impl Changes {
    fn new(source: &str, draft: &str, mapping: &[Option<usize>]) -> Result<Self, EditError> {
        let mut retained = HashSet::new();
        let mut inserts = BTreeMap::new();
        let mut resume = 0;
        let mut appended = String::new();
        let mut mapping = mapping.iter();
        for c in draft.chars() {
            match mapping.next() {
                Some(Some(byte)) if *byte >= resume && source.get(*byte..).is_some_and(|s| s.starts_with(c)) => {
                    if !appended.is_empty() {
                        inserts.insert(resume, std::mem::take(&mut appended));
                    }
                    retained.insert(*byte);
                    resume = byte + c.len_utf8();
                }
                Some(None) => appended.push(c),
                _ => return Err(invalid("the positioned edit does not match the source text")),
            }
        }
        if mapping.next().is_some() {
            return Err(invalid("the positioned edit does not match the source text"));
        }
        if !appended.is_empty() {
            inserts.insert(resume, appended);
        }
        Ok(Self { retained, inserts })
    }
}

fn adjustment(metrics: &Metrics, state: &Ts, code: u32, len: usize) -> f64 {
    -1000.0 * (metrics.width(code) + (state.char_spacing + if metrics.is_space(code, len) { state.word_spacing } else { 0.0 }) / state.size)
}

fn flush_show(values: &mut Vec<Object>, ops: &mut Vec<Op>) {
    if !values.is_empty() {
        ops.push(Op::new("TJ", vec![Object::Array(std::mem::take(values))]));
    }
}

fn push_bytes(values: &mut Vec<Object>, bytes: &[u8]) {
    if let Some(Object::String(s)) = values.last_mut() {
        s.bytes.extend_from_slice(bytes);
    } else {
        values.push(Object::String(PdfString::literal(bytes.to_vec())));
    }
}

/// Draw inserted text at the edit anchor, then return to the anchor before replaying the
/// original advance. Text rise handles explicit newlines without touching the line matrix.
fn insert_text(
    doc: &Document,
    fonts: &Dict,
    state: &Ts,
    metrics: &Metrics,
    insert: &str,
    pen: (&mut Vec<Object>, &mut Vec<Op>),
    to_line_start: f64,
) -> Result<(), EditError> {
    let (values, ops) = pen;
    let leading = if state.leading > 0.0 { state.leading } else { state.size * 1.2 };
    let multiline = insert.contains('\n');
    for (row, text) in insert.split('\n').enumerate() {
        if multiline {
            flush_show(values, ops);
        }
        if row > 0 {
            ops.push(Op::new("Ts", vec![Object::Real(state.rise - leading * row as f64)]));
        }
        let mut cursor = if row > 0 { to_line_start } else { 0.0 };
        if cursor != 0.0 {
            values.push(Object::Real(cursor));
            flush_show(values, ops);
        }
        for c in text.chars() {
            let mut buf = [0; 4];
            let encoded = metrics.encode(c.encode_utf8(&mut buf));
            if let Some(bytes) = encoded {
                for (code, len) in metrics.codes(&bytes) {
                    cursor += adjustment(metrics, state, code, len);
                }
                push_bytes(values, &bytes);
            } else if c == ' ' {
                let space = -1000.0 * (source_space(doc, fonts, metrics) + (state.char_spacing + state.word_spacing) / state.size);
                values.push(Object::Real(space));
                cursor += space;
            } else {
                return Err(invalid("the original font cannot encode the inserted text in position-fixed mode"));
            }
        }
        if !cursor.is_finite() {
            return Err(invalid("the inserted text advance cannot be preserved"));
        }
        // Give new rows their painted bounds, without splitting same-row spaces from their glyph run.
        if multiline {
            flush_show(values, ops);
        }
        if cursor != 0.0 {
            values.push(Object::Real(-cursor));
        }
    }
    if multiline {
        flush_show(values, ops);
        ops.push(Op::new("Ts", vec![Object::Real(state.rise)]));
    }
    Ok(())
}

/// Rewrite plain text in its original text state, preserving numeric TJ advances and all
/// operands outside the selected source glyphs. Return false for an entire replacement so
/// the normal font fallback and paragraph replacement remain available.
pub(super) fn rewrite(
    doc: &mut Document,
    page: &pdfcraft_model::Page,
    block: &TextBlock,
    lines: &[TextLine],
    fonts: &Dict,
    draft: &str,
    supplied: Option<&[Option<usize>]>,
) -> Result<bool, EditError> {
    let source = &block.editor_text;
    if draft == source {
        return Ok(true);
    }
    if draft.len().max(source.len()) > 4_000_000 {
        return Err(invalid("the replacement text is too large"));
    }
    let inferred;
    let mapping = if let Some(mapping) = supplied {
        mapping
    } else {
        inferred = fixed_source_chars(source, draft);
        &inferred
    };
    let mut changes = Changes::new(source, draft, mapping)?;
    if changes.retained.is_empty() {
        return Ok(false);
    }
    let streams = content_streams(doc, &page.dict);
    let pieces = editable_pieces(doc, &streams, fonts);
    let ops = pieces.parse().ops;
    let shown: HashMap<_, _> =
        interpret(doc, &ops, fonts, &mut HashMap::new(), &mut Carry::new(), None, true).into_iter().map(|s| (s.op, s)).collect();
    let mut patches = HashMap::new();
    let insert = |through: usize, changes: &mut Changes| {
        let mut text = String::new();
        while changes.inserts.first_key_value().is_some_and(|(byte, _)| *byte <= through) {
            if let Some((_, part)) = changes.inserts.pop_first() {
                text.push_str(&part);
            }
        }
        text
    };
    for (span, index) in &block.spans {
        let line = lines.get(*index).ok_or_else(|| invalid("the positioned text run is missing"))?;
        let pending = changes.inserts.first_key_value().is_some_and(|(byte, _)| *byte < span.end || block.lines.last() == Some(index));
        if !pending && line.text.char_indices().all(|(i, _)| changes.retained.contains(&(span.start + i))) {
            continue;
        }
        let mut byte = span.start;
        for (pos, at) in line.ops.iter().enumerate() {
            let (Some(show), Some(op)) = (shown.get(at), ops.get(*at)) else {
                return Err(invalid("the positioned edit uses unsupported marked content"));
            };
            let Some(start) = source.get(byte..span.end).and_then(|s| s.find(&show.text)).map(|i| byte + i) else {
                return Err(invalid("the displayed text cannot be mapped to its original glyphs"));
            };
            byte = start + show.text.len();
            let last = block.lines.last() == Some(index) && pos + 1 == line.ops.len();
            let unchanged = show.text.char_indices().all(|(i, _)| changes.retained.contains(&(start + i)));
            let pending = changes.inserts.first_key_value().is_some_and(|(i, _)| *i < byte || last && *i == byte);
            if unchanged && !pending {
                continue;
            }
            let Some((_, metrics)) = &show.state.font else { return Err(invalid("the positioned run has no font")) };
            if show.actual_text
                || show.visual_order
                || show.logical_order
                || !show.decodable
                || show.state.render_mode >= 4
                || !show.state.size.is_finite()
                || show.state.size <= 0.0
                || !fonts.get(&show.font).and_then(|f| doc.dict(f)).is_some_and(|f| matches!(vertical_encoding(doc, &f), Ok(false)))
            {
                return Err(invalid("this text run cannot be edited safely without reflow"));
            }
            let mut out = Vec::new();
            if op.is("\"") {
                out.push(Op::new("Tw", vec![Object::Real(show.state.word_spacing)]));
                out.push(Op::new("Tc", vec![Object::Real(show.state.char_spacing)]));
            }
            if op.is("'") || op.is("\"") {
                out.push(Op::new("T*", vec![]));
            }
            let source_values = if op.is("TJ") {
                op.operands.first().and_then(Object::as_array).map(Vec::as_slice).unwrap_or_default()
            } else {
                op.operands.last().map(std::slice::from_ref).unwrap_or_default()
            };
            let mut values = Vec::new();
            let mut cursor = start;
            let unit = show.state.size * show.state.scale / 1000.0;
            // TJ units from the edit cursor back to the start of its source row.
            let mut back_to_line =
                show.tm.invert().filter(|_| unit != 0.0).map_or(0.0, |inv| -inv.apply(line.origin.tm[4], line.origin.tm[5]).0 / unit);
            let mut last_is_space = false;
            for operand in source_values {
                if let Object::String(s) = operand {
                    let mut offset = 0;
                    for (code, len) in metrics.codes(&s.bytes) {
                        let extra = insert(cursor, &mut changes);
                        if !extra.is_empty() {
                            insert_text(doc, fonts, &show.state, metrics, &extra, (&mut values, &mut out), back_to_line)?;
                        }
                        let glyph = metrics.text_of(code).ok_or_else(|| invalid("a source glyph cannot be decoded"))?;
                        let kept = glyph.char_indices().filter(|(i, _)| changes.retained.contains(&(cursor + i))).count();
                        let advance = adjustment(metrics, &show.state, code, len);
                        back_to_line -= advance;
                        if kept == glyph.chars().count() {
                            let bytes = s.bytes.get(offset..offset + len).ok_or_else(|| invalid("a source glyph is truncated"))?;
                            push_bytes(&mut values, bytes);
                        } else if kept == 0 {
                            if !advance.is_finite() {
                                return Err(invalid("a deleted glyph's advance cannot be preserved"));
                            }
                            values.push(Object::Real(advance));
                        } else {
                            return Err(invalid("a source ligature cannot be partly deleted in position-fixed mode"));
                        }
                        if !glyph.is_empty() {
                            last_is_space = glyph.ends_with(' ');
                        }
                        cursor += glyph.len();
                        offset += len;
                    }
                } else if let Some(n) = operand.as_f64() {
                    back_to_line -= n;
                    if -n / 1000.0 * show.state.size * show.state.scale > show.state.size * 0.2 && !last_is_space {
                        cursor += 1;
                        last_is_space = true;
                    }
                    values.push(operand.clone());
                }
            }
            if cursor != byte {
                return Err(invalid("the positioned edit could not match the original spacing"));
            }
            if last {
                let extra = insert(byte, &mut changes);
                if !extra.is_empty() {
                    insert_text(doc, fonts, &show.state, metrics, &extra, (&mut values, &mut out), back_to_line)?;
                }
            }
            flush_show(&mut values, &mut out);
            patches.insert(*at, out);
        }
    }
    if !changes.inserts.is_empty() {
        return Err(invalid("the inserted text has no source position"));
    }
    let data = splice(&pieces, &ops, |i| patches.remove(&i).map_or((Vec::new(), true), |patch| (patch, false)));
    let contents = rewritten_contents(doc, &streams, data);
    doc.update_dict(page.obj, |d| d.set(b"Contents".to_vec(), contents))?;
    Ok(true)
}
