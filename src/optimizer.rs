use std::collections::HashSet;

use openidea_plugin::{Position, Range, TextEdit};

use crate::calculator::{MemoryCalculator, build_optimization_plan};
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

    let lines: Vec<&str> = source.split('\n').collect();
    let start_ln = parsed_struct.line as usize;
    let end_ln = parsed_struct.end_line as usize;
    if end_ln >= lines.len() || start_ln > end_ln {
        return None;
    }

    let replacement = if parsed_struct.is_inline_single_line {
        rewrite_inline_struct(lines[start_ln], parsed_struct, reordered_indices)?
    } else {
        rewrite_multiline_struct(&lines, parsed_struct, reordered_indices)?
    };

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

fn rewrite_inline_struct(
    line: &str,
    parsed_struct: &ParsedStruct,
    reordered_indices: &[usize],
) -> Option<String> {
    let open = line.find('{')?;
    let close = line.rfind('}')?;
    if close <= open {
        return None;
    }

    let body = &line[open + 1..close];
    let pieces: Vec<&str> = body
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if pieces.len() <= 1 {
        return None;
    }

    // Map each field index to its semicolon-delimited piece.
    let mut piece_of = Vec::with_capacity(parsed_struct.fields.len());
    let mut p_idx = 0usize;
    let mut remaining_in_group = 0usize;
    let mut last_group = 0usize;
    for f in &parsed_struct.fields {
        if f.shared_line_group != 0 && f.shared_line_group == last_group && remaining_in_group > 0 {
            piece_of.push(p_idx.saturating_sub(1));
            remaining_in_group -= 1;
        } else {
            let assigned = p_idx.min(pieces.len() - 1);
            piece_of.push(assigned);
            if f.shared_line_group != 0 {
                last_group = f.shared_line_group;
                let count = parsed_struct
                    .fields
                    .iter()
                    .filter(|x| x.shared_line_group == f.shared_line_group)
                    .count();
                remaining_in_group = count.saturating_sub(1);
            } else {
                last_group = 0;
                remaining_in_group = 0;
            }
            p_idx += 1;
        }
    }

    let mut seen_pieces = HashSet::new();
    let mut ordered = Vec::new();
    for &idx in reordered_indices {
        if let Some(&pi) = piece_of.get(idx) {
            if seen_pieces.insert(pi) {
                ordered.push(pieces[pi]);
            }
        }
    }
    for (pi, piece) in pieces.iter().enumerate() {
        if seen_pieces.insert(pi) {
            ordered.push(*piece);
        }
    }

    Some(format!("{} {} {}", &line[..=open], ordered.join("; "), &line[close..]))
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
