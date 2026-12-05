use crate::types::{FieldLayout, StructLayout};

/// Generates a compact ASCII byte-level memory map suitable for hover tooltips,
/// code-review PR comments, and clipboard export.
pub fn render_ascii_map(layout: &StructLayout, bytes_per_row: usize) -> String {
    render_ascii_for_fields(
        &layout.name,
        layout.total_size,
        layout.pack_score_pct,
        layout.total_padding,
        layout.gc_ptr_bytes,
        &layout.fields,
        bytes_per_row.max(4),
        false,
    )
}

/// Hover tooltip map: 8-byte (word) rows with a one-field-per-line legend,
/// or the single-line `legend:` form used by Copy ASCII when `compact`.
pub fn render_hover_map(layout: &StructLayout, compact: bool) -> String {
    if compact {
        return render_ascii_map(layout, 16);
    }
    render_ascii_for_fields(
        &layout.name,
        layout.total_size,
        layout.pack_score_pct,
        layout.total_padding,
        layout.gc_ptr_bytes,
        &layout.fields,
        8,
        true,
    )
}

pub fn render_optimized_ascii_map(layout: &StructLayout, bytes_per_row: usize) -> String {
    render_ascii_for_fields(
        &format!("{} (optimized)", layout.name),
        layout.optimization.optimized_size,
        layout.optimization.optimized_pack_score_pct,
        layout.optimization.optimized_padding,
        layout.optimization.optimized_gc_ptr_bytes,
        &layout.optimization.optimized_fields,
        bytes_per_row.max(4),
        false,
    )
}

fn render_ascii_for_fields(
    title: &str,
    total_size: usize,
    pack_score_pct: u32,
    total_padding: usize,
    gc_ptr_bytes: usize,
    fields: &[FieldLayout],
    row_width: usize,
    table_legend: bool,
) -> String {
    if total_size == 0 {
        return format!("{title}  0B  (empty struct)");
    }

    let symbols: Vec<char> = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789abcdefghijklmnopqrstuvwxyz"
        .chars()
        .collect();

    let mut bytes = vec!['.'; total_size];
    let mut legend = Vec::new();

    for (idx, field) in fields.iter().enumerate() {
        let sym = symbols[idx % symbols.len()];
        legend.push(format!("{sym}={} ({}B)", field.name, field.size));
        for b in field.offset..(field.offset + field.size).min(total_size) {
            bytes[b] = sym;
        }
    }

    let mut lines = Vec::new();
    lines.push(format!(
        "{title}  {total_size}B  pack {pack_score_pct}%  pad {total_padding}B  gc {gc_ptr_bytes}B"
    ));

    let mut offset = 0usize;
    while offset < total_size {
        if offset > 0 && offset % 64 == 0 {
            lines.push("      ──── 64B cache line ────".to_owned());
        }
        let end = (offset + row_width).min(total_size);
        let row_str: String = bytes[offset..end].iter().collect();
        lines.push(format!("{offset:04x}  {row_str}"));
        offset = end;
    }

    if table_legend {
        let name_w = fields.iter().map(|f| f.name.len()).max().unwrap_or(0);
        let range_w = fields
            .iter()
            .map(|f| format!("{}..{}", f.offset, f.offset + f.size).len())
            .max()
            .unwrap_or(0);
        lines.push(String::new());
        for (idx, f) in fields.iter().enumerate() {
            let range = format!("{}..{}", f.offset, f.offset + f.size);
            let ptr = if f.is_pointer_bearing { "  ptr" } else { "" };
            lines.push(format!(
                "{}  {:<name_w$}  {:>range_w$}  {:>3}B{ptr}",
                symbols[idx % symbols.len()],
                f.name,
                range,
                f.size,
            ));
        }
        if total_padding > 0 {
            lines.push(format!(".  padding  {total_padding}B"));
        }
    } else {
        lines.push(format!("legend: {}  .=padding", legend.join("  ")));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calculator::MemoryCalculator;
    use crate::parser::parse_go_file;
    use crate::types::{Architecture, OptimizationStrategy};

    #[test]
    fn ascii_map_contains_offsets_and_legend() {
        let src = "package p\ntype S struct {\n A bool\n B uint64\n}\n";
        let parsed = parse_go_file(src);
        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&parsed);
        let layout = calc.calculate_struct(&parsed.structs[0], OptimizationStrategy::BalancedGc);
        let ascii = render_ascii_map(&layout, 16);
        assert!(ascii.contains("0000  A.......BBBBBBBB"));
        assert!(ascii.contains("legend: A=A (1B)  B=B (8B)  .=padding"));

        let hover = render_hover_map(&layout, false);
        assert!(hover.contains("0000  A.......
0008  BBBBBBBB"));
        assert!(hover.contains("A  A   0..1    1B
B  B  8..16    8B"));
        assert!(hover.contains(".  padding  7B"));
        assert_eq!(render_hover_map(&layout, true), ascii);
    }
}
