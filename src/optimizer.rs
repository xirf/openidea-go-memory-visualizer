use std::collections::HashSet;

use openidea_plugin::{Position, Range, TextEdit};

use crate::calculator::{MemoryCalculator, build_optimization_plan};
use crate::parser::skip_closed_string_or_rune;
use crate::types::{
    FieldLayout, OptimizationPlan, OptimizationStrategy, ParsedField, ParsedStruct, StructLayout,
};

/// Compute the optimal field order and resulting memory layout for a struct.
pub fn compute_optimization(
    owner_struct: Option<&str>,
    parsed_fields: &[ParsedField],
    current_fields: &[FieldLayout],
    original_size: usize,
    original_gc_ptr_bytes: usize,
    calc: &MemoryCalculator,
    strategy: OptimizationStrategy,
) -> OptimizationPlan {
    if parsed_fields.is_empty() {
        return OptimizationPlan {
            optimized_size: 0,
            optimized_padding: 0,
            optimized_trailing_padding: 0,
            optimized_pack_score_pct: 100,
            optimized_heap_size_class: 0,
            optimized_gc_ptr_bytes: 0,
            optimized_cache_lines: 0,
            bytes_saved: 0,
            gc_bytes_saved: 0,
            reordered_indices: Vec::new(),
            optimized_fields: Vec::new(),
            is_optimal: true,
        };
    }

    let mut order: Vec<usize> = (0..current_fields.len()).collect();
    order.sort_by(|&ia, &ib| {
        let a = &current_fields[ia];
        let b = &current_fields[ib];

        // 1. Zero-sized fields go first to avoid Go's trailing zero-sized +1B trap.
        let a_zero = if a.is_zero_sized { 0u8 } else { 1u8 };
        let b_zero = if b.is_zero_sized { 0u8 } else { 1u8 };
        if a_zero != b_zero {
            return a_zero.cmp(&b_zero);
        }

        // 2. Alignment descending minimizes inter-field padding.
        if a.alignment != b.alignment {
            return b.alignment.cmp(&a.alignment);
        }

        // 3. In BalancedGc mode, pointer-bearing fields precede non-pointer scalars of equal
        // alignment to shrink Go's GC `ptrdata` scan prefix.
        if strategy == OptimizationStrategy::BalancedGc && a.is_pointer_bearing != b.is_pointer_bearing
        {
            return b.is_pointer_bearing.cmp(&a.is_pointer_bearing);
        }

        // 4. Size descending, then original source order for stability.
        if a.size != b.size {
            return b.size.cmp(&a.size);
        }
        ia.cmp(&ib)
    });

    let reordered_parsed: Vec<ParsedField> = order.iter().map(|&idx| parsed_fields[idx].clone()).collect();
    let optimized_fields = calc.layout_fields_for_owner(owner_struct, &reordered_parsed);

    build_optimization_plan(order, optimized_fields, original_size, original_gc_ptr_bytes)
}

/// Generate a single `TextEdit` that reorders `parsed_struct` in `source` according to
/// `reordered_indices`. Returns `None` if no source change is produced.
pub fn build_struct_edit(
    source: &str,
    parsed_struct: &ParsedStruct,
    reordered_indices: &[usize],
) -> Option<TextEdit> {
    if parsed_struct.fields.len() <= 1 || reordered_indices.len() != parsed_struct.fields.len() {
        return None;
    }

    if parsed_struct.is_inline_single_line {
        return build_inline_struct_edit(source, parsed_struct, reordered_indices);
    }

    let lines: Vec<&str> = source.split('\n').collect();
    let start_ln = parsed_struct.line as usize;
    let end_ln = parsed_struct.end_line as usize;
    if end_ln >= lines.len() || start_ln > end_ln {
        return None;
    }

    let replacement = rewrite_multiline_struct(&lines, parsed_struct, reordered_indices)?;

    let original_slice = lines[start_ln..=end_ln].join("\n");
    if replacement == original_slice {
        return None;
    }

    let end_col = lines[end_ln].encode_utf16().count() as u32;
    Some(TextEdit {
        range: Range::new(
            Position::new(parsed_struct.line, 0),
            Position::new(parsed_struct.end_line, end_col),
        ),
        text: replacement,
    })
}

/// Apply `TextEdit`s to a source string in-memory (sorted bottom-to-top) to produce a full
/// transformed document for diff previews or batch rewrites.
pub fn apply_edits_to_string(source: &str, edits: &[TextEdit]) -> String {
    let mut line_starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }

    let to_byte_offset = |pos: Position| -> usize {
        let line_idx = (pos.line as usize).min(line_starts.len().saturating_sub(1));
        let line_start = line_starts[line_idx];
        let line_end = line_starts
            .get(line_idx + 1)
            .map(|&n| n.saturating_sub(1))
            .unwrap_or(source.len());
        let line_slice = &source[line_start..line_end];
        let mut utf16 = 0u32;
        for (byte_rel, ch) in line_slice.char_indices() {
            if utf16 >= pos.character {
                return line_start + byte_rel;
            }
            utf16 += ch.len_utf16() as u32;
        }
        line_end
    };

    let mut byte_edits: Vec<(usize, usize, &str)> = edits
        .iter()
        .map(|e| (to_byte_offset(e.range.start), to_byte_offset(e.range.end), e.text.as_str()))
        .collect();
    byte_edits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let mut out = source.to_owned();
    for (from, to, text) in byte_edits {
        if from <= to && to <= out.len() {
            out.replace_range(from..to, text);
        }
    }
    out
}

/// Build edits for every optimizable struct in the file.
pub fn build_all_struct_edits(
    source: &str,
    parsed_structs: &[ParsedStruct],
    layouts: &[StructLayout],
) -> Vec<(String, TextEdit, usize)> {
    let mut edits = Vec::new();
    for (parsed, layout) in parsed_structs.iter().zip(layouts.iter()) {
        if layout.optimization.is_optimal {
            continue;
        }
        if let Some(edit) = build_struct_edit(source, parsed, &layout.optimization.reordered_indices) {
            edits.push((layout.name.clone(), edit, layout.optimization.bytes_saved));
        }
    }
    edits
}

fn rewrite_multiline_struct(
    lines: &[&str],
    parsed_struct: &ParsedStruct,
    reordered_indices: &[usize],
) -> Option<String> {
    let start_ln = parsed_struct.line as usize;
    let end_ln = parsed_struct.end_line as usize;
    let mut out: Vec<String> = vec![lines[start_ln].to_owned()];
    let mut claimed: HashSet<usize> = HashSet::new();

    for &idx in reordered_indices {
        let field = parsed_struct.fields.get(idx)?;
        let f_start = field.line as usize;
        let f_end = field.end_line as usize;
        if f_start <= start_ln || f_end >= end_ln {
            continue;
        }
        if claimed.contains(&f_start) {
            // Multi-name line (`a, b int`) already emitted by an earlier field on the same line.
            continue;
        }

        // Attach leading `//` doc comments directly above this field.
        let mut block_start = f_start;
        while block_start > start_ln + 1 {
            let prev_idx = block_start - 1;
            if claimed.contains(&prev_idx) {
                break;
            }
            let prev_trim = lines[prev_idx].trim();
            if !prev_trim.starts_with("//") {
                break;
            }
            block_start = prev_idx;
        }

        for (ln, line_text) in lines.iter().enumerate().take(f_end + 1).skip(block_start) {
            if claimed.insert(ln) {
                out.push((*line_text).to_owned());
            }
        }
    }

    // Preserve any unclaimed non-blank lines (e.g. trailing comments inside struct body).
    for (ln, line_text) in lines.iter().enumerate().take(end_ln).skip(start_ln + 1) {
        if !claimed.contains(&ln) && !line_text.trim().is_empty() {
            out.push((*line_text).to_owned());
        }
    }

    out.push(lines[end_ln].to_owned());
    Some(out.join("\n"))
}

struct GapInfo {
    has_semi: bool,
    comment_after_last_semi: Option<(usize, usize)>,
}

fn line_byte_bounds(source: &str, target_line: u32) -> Option<(usize, usize)> {
    let mut current_line = 0u32;
    let mut start = 0usize;
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            if current_line == target_line {
                return Some((start, idx));
            }
            current_line += 1;
            start = idx + 1;
        }
    }
    if current_line == target_line {
        Some((start, source.len()))
    } else {
        None
    }
}

fn skip_closed_block_comment(bytes: &[u8], mut i: usize) -> Option<usize> {
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return Some(i + 2);
        }
        i += 1;
    }
    None
}

fn is_balanced_go_fragment(fragment: &str) -> bool {
    let bytes = fragment.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'`' | b'\'' => {
                let Some(next) = skip_closed_string_or_rune(bytes, i) else {
                    return false;
                };
                i = next;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                // A `//` comment inside a reordered inline fragment would comment out `}`.
                return false;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                let Some(next) = skip_closed_block_comment(bytes, i + 2) else {
                    return false;
                };
                i = next;
            }
            b'{' => {
                stack.push(b'}');
                i += 1;
            }
            b'(' => {
                stack.push(b')');
                i += 1;
            }
            b'[' => {
                stack.push(b']');
                i += 1;
            }
            b'}' | b')' | b']' => {
                if stack.pop() != Some(bytes[i]) {
                    return false;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    stack.is_empty()
}

fn scan_inline_gap(gap: &str) -> Option<GapInfo> {
    let bytes = gap.as_bytes();
    let mut i = 0usize;
    let mut has_semi = false;
    let mut comment_start: Option<usize> = None;
    let mut comment_end = 0usize;

    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if bytes[i] == b';' {
            if comment_start.is_some() {
                return None;
            }
            has_semi = true;
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let end = skip_closed_block_comment(bytes, i + 2)?;
            if comment_start.is_none() {
                comment_start = Some(i);
            }
            comment_end = end;
            i = end;
        } else {
            return None;
        }
    }

    Some(GapInfo {
        has_semi,
        comment_after_last_semi: comment_start.map(|s| (s, comment_end)),
    })
}

fn build_inline_struct_edit(
    source: &str,
    parsed_struct: &ParsedStruct,
    reordered_indices: &[usize],
) -> Option<TextEdit> {
    let (open, close) = parsed_struct.body_span?;
    let bytes = source.as_bytes();
    if open >= close || close >= bytes.len() || bytes[open] != b'{' || bytes[close] != b'}' {
        return None;
    }

    let (line_start, line_end) = line_byte_bounds(source, parsed_struct.line)?;
    if open < line_start || close >= line_end || source[open..=close].contains('\n') {
        return None;
    }

    let mut unique_spans: Vec<(usize, usize)> = Vec::new();
    let mut span_of_field: Vec<usize> = Vec::with_capacity(parsed_struct.fields.len());
    for f in &parsed_struct.fields {
        let (s, e) = f.stmt_span?;
        if s <= open
            || s >= e
            || e > close
            || !source.is_char_boundary(s)
            || !source.is_char_boundary(e)
        {
            return None;
        }
        if let Some(&(prev_s, prev_e)) = unique_spans.last() {
            if (s, e) == (prev_s, prev_e) {
                span_of_field.push(unique_spans.len() - 1);
                continue;
            }
            if s < prev_e {
                return None;
            }
        }
        unique_spans.push((s, e));
        span_of_field.push(unique_spans.len() - 1);
    }
    if unique_spans.len() <= 1 {
        return None;
    }

    for &(s, e) in &unique_spans {
        if !is_balanced_go_fragment(&source[s..e]) {
            return None;
        }
    }

    let mut effective_spans = unique_spans.clone();

    let lead = scan_inline_gap(&source[open + 1..unique_spans[0].0])?;
    if let Some((cs, _)) = lead.comment_after_last_semi {
        effective_spans[0].0 = (open + 1) + cs;
    }

    for j in 1..unique_spans.len() {
        let gap_base = unique_spans[j - 1].1;
        let gap = scan_inline_gap(&source[gap_base..unique_spans[j].0])?;
        if !gap.has_semi {
            return None;
        }
        if let Some((cs, _)) = gap.comment_after_last_semi {
            effective_spans[j].0 = gap_base + cs;
        }
    }

    let trail_base = unique_spans[unique_spans.len() - 1].1;
    let trail = scan_inline_gap(&source[trail_base..close])?;
    let trailing_comment = trail
        .comment_after_last_semi
        .map(|(cs, ce)| &source[trail_base + cs..trail_base + ce]);

    let mut seen_spans = HashSet::new();
    let mut ordered = Vec::with_capacity(effective_spans.len());
    for &idx in reordered_indices {
        let &span_idx = span_of_field.get(idx)?;
        if seen_spans.insert(span_idx) {
            let (s, e) = effective_spans[span_idx];
            ordered.push(&source[s..e]);
        }
    }
    if seen_spans.len() != effective_spans.len() {
        return None;
    }

    let joined = ordered.join("; ");
    let replacement = match trailing_comment {
        Some(tc) => format!("{{ {joined}; {tc} }}"),
        None => format!("{{ {joined} }}"),
    };
    if replacement == &source[open..=close] {
        return None;
    }

    let start_col = source[line_start..open].encode_utf16().count() as u32;
    let end_col = source[line_start..=close].encode_utf16().count() as u32;
    Some(TextEdit {
        range: Range::new(
            Position::new(parsed_struct.line, start_col),
            Position::new(parsed_struct.line, end_col),
        ),
        text: replacement,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculator::MemoryCalculator;
    use crate::parser::parse_go_file;
    use crate::types::Architecture;

    #[test]
    fn preserves_comments_tags_and_shrinks_sparse_struct() {
        let src = r#"package demo

type Sparse struct {
    // Active tracks enabled state.
    Active bool `json:"active"`
    ID     uint64
    Tag    uint8
    Name   string
}
"#;
        let parsed = parse_go_file(src);
        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&parsed);
        let layout = calc.calculate_struct(&parsed.structs[0], OptimizationStrategy::BalancedGc);

        assert_eq!(layout.total_size, 40);
        assert_eq!(layout.optimization.optimized_size, 32);

        let edit = build_struct_edit(src, &parsed.structs[0], &layout.optimization.reordered_indices)
            .expect("edit should exist");
        let updated = apply_edits_to_string(src, &[edit]);
        assert!(updated.contains("// Active tracks enabled state."));
        assert!(updated.contains("`json:\"active\"`"));

        let re_parsed = parse_go_file(&updated);
        let mut calc2 = MemoryCalculator::new(Architecture::Amd64, true);
        calc2.register_file(&re_parsed);
        let after = calc2.calculate_struct(&re_parsed.structs[0], OptimizationStrategy::BalancedGc);
        assert_eq!(after.total_size, 32);
        assert_eq!(after.optimization.bytes_saved, 0);
    }

    #[test]
    fn rewrites_inline_struct_and_keeps_multiname_fields() {
        let src = "package p\ntype S struct { a bool; x, y int32; b int64 }\n";
        let parsed = parse_go_file(src);
        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&parsed);
        let layout = calc.calculate_struct(&parsed.structs[0], OptimizationStrategy::BalancedGc);
        let edit = build_struct_edit(src, &parsed.structs[0], &layout.optimization.reordered_indices)
            .expect("inline edit");
        let updated = apply_edits_to_string(src, &[edit]);
        assert_eq!(updated, "package p\ntype S struct { b int64; x, y int32; a bool }\n");
    }
}
