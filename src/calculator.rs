use std::collections::{HashMap, HashSet};

use crate::known_types::{is_sync_or_atomic, lookup_known_type};
use crate::parser::parse_struct_body;
use crate::types::{
    ArchComparisonRow, Architecture, FieldLayout, OptimizationPlan, OptimizationStrategy,
    ParsedField, ParsedFile, ParsedStruct, StructLayout, TypeInfo,
};

const CACHE_LINE_BYTES: usize = 64;

/// Go 1.22+ runtime small object size classes (`runtime/sizeclasses.go`).
const GO_SIZE_CLASSES: &[usize] = &[
    0, 8, 16, 24, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 208, 224, 240, 256, 288, 320,
    352, 384, 416, 448, 480, 512, 576, 640, 704, 768, 896, 1024, 1152, 1280, 1408, 1536, 1792,
    2048, 2304, 2688, 3072, 3200, 3456, 4096, 4864, 5376, 6144, 6528, 6784, 8192, 9472, 10240,
    10880, 12288, 13568, 14336, 16384, 18432, 19072, 20480, 21760, 24576, 27264, 28672, 32768,
];

/// Returns the Go runtime heap size class that would back a heap allocation of `size` bytes.
pub fn heap_size_class(size: usize) -> usize {
    if size == 0 {
        return 0;
    }
    for &class in GO_SIZE_CLASSES {
        if size <= class {
            return class;
        }
    }
    // Objects > 32 KiB are allocated in 8 KiB page spans.
    size.div_ceil(8192) * 8192
}

/// Core Go ABI struct layout calculator.
#[derive(Clone, Debug)]
pub struct MemoryCalculator {
    arch: Architecture,
    use_known_types: bool,
    structs: HashMap<String, Vec<ParsedField>>,
    aliases: HashMap<String, String>,
    interfaces: HashSet<String>,
    consts: HashMap<String, usize>,
}

impl MemoryCalculator {
    pub fn new(arch: Architecture, use_known_types: bool) -> Self {
        let mut interfaces = HashSet::new();
        interfaces.insert("error".to_owned());
        interfaces.insert("any".to_owned());
        Self {
            arch,
            use_known_types,
            structs: HashMap::new(),
            aliases: HashMap::new(),
            interfaces,
            consts: HashMap::new(),
        }
    }

    pub fn arch(&self) -> Architecture {
        self.arch
    }

    pub fn register_file(&mut self, parsed: &ParsedFile) {
        for s in &parsed.structs {
            self.structs.insert(s.name.clone(), s.fields.clone());
        }
        for (name, target) in &parsed.aliases {
            self.aliases.insert(name.clone(), target.clone());
        }
        for iface in &parsed.interfaces {
            self.interfaces.insert(iface.clone());
        }
        for (name, val) in &parsed.consts {
            self.consts.insert(name.clone(), *val);
        }
    }

    /// Resolve size, alignment, and pointer-presence for a Go type expression.
    pub fn type_info(&self, type_name: &str) -> TypeInfo {
        let mut seen = HashSet::new();
        self.type_info_inner(type_name.trim(), &mut seen)
    }

    fn type_info_inner(&self, raw_type: &str, seen: &mut HashSet<String>) -> TypeInfo {
        let type_name = raw_type.trim();
        let ptr_size = self.arch.pointer_size();
        let align64 = self.arch.align64();

        if type_name.is_empty() {
            return TypeInfo { size: ptr_size, alignment: ptr_size, has_pointer: true, is_unknown: true };
        }

        if seen.contains(type_name) {
            return TypeInfo { size: ptr_size, alignment: ptr_size, has_pointer: true, is_unknown: false };
        }

        // Basic primitives
        match type_name {
            "bool" | "int8" | "uint8" | "byte" => {
                return TypeInfo { size: 1, alignment: 1, has_pointer: false, is_unknown: false };
            }
            "int16" | "uint16" => {
                return TypeInfo { size: 2, alignment: 2, has_pointer: false, is_unknown: false };
            }
            "int32" | "uint32" | "float32" | "rune" => {
                return TypeInfo { size: 4, alignment: 4, has_pointer: false, is_unknown: false };
            }
            "int64" | "uint64" | "float64" => {
                return TypeInfo { size: 8, alignment: align64, has_pointer: false, is_unknown: false };
            }
            "complex64" => {
                return TypeInfo { size: 8, alignment: 4, has_pointer: false, is_unknown: false };
            }
            "complex128" => {
                return TypeInfo { size: 16, alignment: align64, has_pointer: false, is_unknown: false };
            }
            "int" | "uint" | "uintptr" => {
                return TypeInfo {
                    size: ptr_size,
                    alignment: ptr_size,
                    has_pointer: false,
                    is_unknown: false,
                };
            }
            "string" => {
                return TypeInfo {
                    size: ptr_size * 2,
                    alignment: ptr_size,
                    has_pointer: true,
                    is_unknown: false,
                };
            }
            "unsafe.Pointer" => {
                return TypeInfo {
                    size: ptr_size,
                    alignment: ptr_size,
                    has_pointer: true,
                    is_unknown: false,
                };
            }
            _ => {}
        }

        // Pointer, slice, map, chan, func, interface
        if type_name.starts_with('*') {
            return TypeInfo { size: ptr_size, alignment: ptr_size, has_pointer: true, is_unknown: false };
        }
        if type_name.starts_with("[]") {
            return TypeInfo {
                size: ptr_size * 3,
                alignment: ptr_size,
                has_pointer: true,
                is_unknown: false,
            };
        }
        if type_name.starts_with("map[")
            || type_name.starts_with("chan ")
            || type_name.starts_with("<-chan ")
            || type_name.starts_with("chan<- ")
            || type_name.starts_with("func(")
            || type_name == "func"
        {
            return TypeInfo { size: ptr_size, alignment: ptr_size, has_pointer: true, is_unknown: false };
        }
        if type_name == "any" || type_name.starts_with("interface{") || type_name.starts_with("interface {") {
            return TypeInfo {
                size: ptr_size * 2,
                alignment: ptr_size,
                has_pointer: true,
                is_unknown: false,
            };
        }

        // Fixed-size array `[N]T`
        if type_name.starts_with('[') {
            if let Some(close_bracket) = type_name.find(']') {
                let len_expr = type_name[1..close_bracket].trim();
                let elem_type = type_name[close_bracket + 1..].trim();
                let count = len_expr
                    .parse::<usize>()
                    .ok()
                    .or_else(|| self.consts.get(len_expr).copied());
                if let Some(n) = count {
                    let elem = self.type_info_inner(elem_type, seen);
                    return TypeInfo {
                        size: n.saturating_mul(elem.size),
                        alignment: elem.alignment,
                        has_pointer: n > 0 && elem.has_pointer,
                        is_unknown: elem.is_unknown,
                    };
                }
            }
        }

        // Inline anonymous struct `struct { ... }`
        if let Some(rest) = type_name.strip_prefix("struct") {
            let trimmed = rest.trim();
            if trimmed.starts_with('{') && trimmed.ends_with('}') {
                let inner = &trimmed[1..trimmed.len() - 1];
                let line_starts = [0usize];
                let inline_fields = parse_struct_body(inner, &line_starts, 0, inner.len(), true);
                if inline_fields.is_empty() {
                    return TypeInfo { size: 0, alignment: 1, has_pointer: false, is_unknown: false };
                }
                seen.insert(type_name.to_owned());
                let (size, alignment, has_pointer) = self.measure_fields(&inline_fields, seen);
                seen.remove(type_name);
                return TypeInfo { size, alignment, has_pointer, is_unknown: false };
            }
        }

        // Registered type aliases
        if let Some(target) = self.aliases.get(type_name) {
            seen.insert(type_name.to_owned());
            let info = self.type_info_inner(target, seen);
            seen.remove(type_name);
            return info;
        }

        // Registered same-file / same-package interfaces
        if self.interfaces.contains(type_name) {
            return TypeInfo {
                size: ptr_size * 2,
                alignment: ptr_size,
                has_pointer: true,
                is_unknown: false,
            };
        }

        // Registered same-file / same-package structs (also strip generic args)
        let base_name = crate::known_types::strip_generic_args(type_name);
        if let Some(fields) = self.structs.get(type_name).or_else(|| self.structs.get(base_name)) {
            if fields.is_empty() {
                return TypeInfo { size: 0, alignment: 1, has_pointer: false, is_unknown: false };
            }
            seen.insert(type_name.to_owned());
            let (size, alignment, has_pointer) = self.measure_fields(fields, seen);
            seen.remove(type_name);
            return TypeInfo { size, alignment, has_pointer, is_unknown: false };
        }

        // Known stdlib / ecosystem types
        if self.use_known_types {
            if let Some(known) = lookup_known_type(type_name, self.arch) {
                return known;
            }
        }

        // Unknown external type: assume word-sized pointer/header conservatively.
        TypeInfo {
            size: ptr_size,
            alignment: ptr_size,
            has_pointer: true,
            is_unknown: true,
        }
    }

    fn measure_fields(&self, fields: &[ParsedField], seen: &mut HashSet<String>) -> (usize, usize, bool) {
        if fields.is_empty() {
            return (0, 1, false);
        }
        let mut offset = 0usize;
        let mut max_align = 1usize;
        let mut any_ptr = false;
        let mut last_size = 0usize;

        for f in fields {
            let info = self.type_info_inner(&f.type_name, seen);
            max_align = max_align.max(info.alignment.max(1));
            offset = align_up(offset, info.alignment.max(1));
            offset += info.size;
            any_ptr |= info.has_pointer;
            last_size = info.size;
        }

        if offset > 0 && last_size == 0 {
            offset += 1;
        }
        let total = align_up(offset, max_align);
        (total, max_align, any_ptr)
    }

    /// Compute full layout metrics and optimization plan for a parsed struct.
    pub fn calculate_struct(&self, parsed: &ParsedStruct, strategy: OptimizationStrategy) -> StructLayout {
        let mut fields = self.layout_fields_for_owner(Some(&parsed.name), &parsed.fields);
        let (total_size, alignment, total_padding, trailing_padding, has_trailing_zero_sized_trap) =
            finalize_totals(&mut fields);
        let cache_lines = if total_size == 0 { 0 } else { total_size.div_ceil(CACHE_LINE_BYTES) };
        let straddling_field_count = fields.iter().filter(|f| f.straddles_cache_line).count();
        let pack_score_pct = compute_pack_score(total_size, total_padding);
        let gc_ptr_bytes = compute_gc_ptr_bytes(&fields);
        let has_false_sharing_risk = detect_false_sharing_risk(&fields);
        let heap_size_class_val = heap_size_class(total_size);

        let optimization = crate::optimizer::compute_optimization(
            Some(&parsed.name),
            &parsed.fields,
            &fields,
            total_size,
            gc_ptr_bytes,
            self,
            strategy,
        );

        StructLayout {
            name: parsed.name.clone(),
            line: parsed.line,
            end_line: parsed.end_line,
            fields,
            total_size,
            alignment,
            total_padding,
            trailing_padding,
            has_trailing_zero_sized_trap,
            pack_score_pct,
            cache_lines,
            straddling_field_count,
            heap_size_class: heap_size_class_val,
            gc_ptr_bytes,
            has_false_sharing_risk,
            optimization,
        }
    }

    pub(crate) fn layout_fields_for_owner(
        &self,
        owner_struct: Option<&str>,
        parsed_fields: &[ParsedField],
    ) -> Vec<FieldLayout> {
        let mut out = Vec::with_capacity(parsed_fields.len());
        let mut offset = 0usize;

        for (index, f) in parsed_fields.iter().enumerate() {
            let mut seen = HashSet::new();
            if let Some(owner) = owner_struct {
                seen.insert(owner.to_owned());
            }
            let info = self.type_info_inner(&f.type_name, &mut seen);
            let align = info.alignment.max(1);
            let aligned = align_up(offset, align);
            let padding_before = aligned - offset;

            if let Some(prev) = out.last_mut() {
                let prev_ref: &mut FieldLayout = prev;
                prev_ref.padding_after = padding_before;
            }

            let cache_line_start = aligned / CACHE_LINE_BYTES;
            let cache_line_end = if info.size == 0 {
                cache_line_start
            } else {
                (aligned + info.size - 1) / CACHE_LINE_BYTES
            };

            out.push(FieldLayout {
                index,
                name: f.name.clone(),
                type_name: f.type_name.clone(),
                line: f.line,
                end_line: f.end_line,
                is_embedded: f.is_embedded,
                is_pointer_bearing: info.has_pointer,
                is_zero_sized: info.size == 0,
                is_unknown_type: info.is_unknown,
                offset: aligned,
                size: info.size,
                alignment: align,
                padding_before,
                padding_after: 0,
                cache_line_start,
                cache_line_end,
                straddles_cache_line: info.size > 0 && cache_line_start != cache_line_end,
                tag: f.tag.clone(),
            });

            offset = aligned + info.size;
        }

        out
    }

    /// Compare one struct across all supported Go architectures.
    pub fn compare_architectures(
        parsed_file: &ParsedFile,
        struct_name: &str,
        strategy: OptimizationStrategy,
        use_known_types: bool,
    ) -> Option<Vec<ArchComparisonRow>> {
        let parsed = parsed_file.structs.iter().find(|s| s.name == struct_name)?;
        let rows = Architecture::all()
            .iter()
            .map(|&arch| {
                let mut calc = MemoryCalculator::new(arch, use_known_types);
                calc.register_file(parsed_file);
                let layout = calc.calculate_struct(parsed, strategy);
                ArchComparisonRow {
                    arch: arch.as_str().to_owned(),
                    label: arch.label().to_owned(),
                    pointer_size: arch.pointer_size(),
                    total_size: layout.total_size,
                    total_padding: layout.total_padding,
                    optimized_size: layout.optimization.optimized_size,
                    bytes_saved: layout.optimization.bytes_saved,
                    pack_score_pct: layout.pack_score_pct,
                    optimized_pack_score_pct: layout.optimization.optimized_pack_score_pct,
                    heap_size_class: layout.heap_size_class,
                    gc_ptr_bytes: layout.gc_ptr_bytes,
                    optimized_gc_ptr_bytes: layout.optimization.optimized_gc_ptr_bytes,
                    cache_lines: layout.cache_lines,
                }
            })
            .collect();
        Some(rows)
    }
}

pub(crate) fn finalize_totals(fields: &mut [FieldLayout]) -> (usize, usize, usize, usize, bool) {
    if fields.is_empty() {
        return (0, 1, 0, 0, false);
    }

    let max_align = fields.iter().map(|f| f.alignment).max().unwrap_or(1).max(1);
    let last = fields.last().unwrap();
    let mut end_offset = last.offset + last.size;
    let has_trailing_zero_sized_trap = end_offset > 0 && last.size == 0;
    if has_trailing_zero_sized_trap {
        // Go adds 1 byte so &lastField never points past the end of the allocation.
        end_offset += 1;
    }

    let total_size = align_up(end_offset, max_align);
    let raw_end = fields.last().map(|f| f.offset + f.size).unwrap_or(0);
    let trailing_padding = total_size.saturating_sub(raw_end);
    if let Some(last_mut) = fields.last_mut() {
        last_mut.padding_after = trailing_padding;
    }

    let used_bytes: usize = fields.iter().map(|f| f.size).sum();
    let total_padding = total_size.saturating_sub(used_bytes);
    (
        total_size,
        max_align,
        total_padding,
        trailing_padding,
        has_trailing_zero_sized_trap,
    )
}

pub(crate) fn compute_pack_score(total_size: usize, total_padding: usize) -> u32 {
    if total_size == 0 {
        return 100;
    }
    let used = total_size.saturating_sub(total_padding);
    ((used * 100 + total_size / 2) / total_size) as u32
}

pub(crate) fn compute_gc_ptr_bytes(fields: &[FieldLayout]) -> usize {
    fields
        .iter()
        .filter(|f| f.is_pointer_bearing && f.size > 0)
        .map(|f| f.offset + f.size)
        .max()
        .unwrap_or(0)
}

fn detect_false_sharing_risk(fields: &[FieldLayout]) -> bool {
    let sync_lines: Vec<usize> = fields
        .iter()
        .filter(|f| is_sync_or_atomic(&f.type_name) && f.size > 0)
        .flat_map(|f| f.cache_line_start..=f.cache_line_end)
        .collect();
    if sync_lines.is_empty() {
        return false;
    }
    fields.iter().any(|f| {
        f.size > 0
            && !is_sync_or_atomic(&f.type_name)
            && (f.cache_line_start..=f.cache_line_end).any(|cl| sync_lines.contains(&cl))
    })
}

#[inline]
pub(crate) fn align_up(offset: usize, alignment: usize) -> usize {
    let a = alignment.max(1);
    let rem = offset % a;
    if rem == 0 { offset } else { offset + (a - rem) }
}

/// Dummy helper to satisfy `OptimizationPlan` construction in optimizer module.
pub(crate) fn build_optimization_plan(
    reordered_indices: Vec<usize>,
    mut optimized_fields: Vec<FieldLayout>,
    original_size: usize,
    original_gc_ptr_bytes: usize,
) -> OptimizationPlan {
    let (opt_size, _align, opt_padding, opt_trailing, _) = finalize_totals(&mut optimized_fields);
    let opt_pack = compute_pack_score(opt_size, opt_padding);
    let opt_gc = compute_gc_ptr_bytes(&optimized_fields);
    let opt_cache_lines = if opt_size == 0 { 0 } else { opt_size.div_ceil(CACHE_LINE_BYTES) };
    let bytes_saved = original_size.saturating_sub(opt_size);
    let gc_bytes_saved = original_gc_ptr_bytes.saturating_sub(opt_gc);

    OptimizationPlan {
        optimized_size: opt_size,
        optimized_padding: opt_padding,
        optimized_trailing_padding: opt_trailing,
        optimized_pack_score_pct: opt_pack,
        optimized_heap_size_class: heap_size_class(opt_size),
        optimized_gc_ptr_bytes: opt_gc,
        optimized_cache_lines: opt_cache_lines,
        bytes_saved,
        gc_bytes_saved,
        reordered_indices,
        optimized_fields,
        is_optimal: bytes_saved == 0 && gc_bytes_saved == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::parse_go_file;

    #[test]
    fn calculates_sparse_struct_and_trailing_zero_trap() {
        let src = r#"
package p
type Sparse struct {
    Active bool
    ID     uint64
    Tag    uint8
    Name   string
}
type Trap struct {
    Count int64
    Done  struct{}
}
type Circular struct {
    Next *Circular
    Self Circular
}
"#;
        let parsed = parse_go_file(src);
        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&parsed);

        let sparse = calc.calculate_struct(&parsed.structs[0], OptimizationStrategy::BalancedGc);
        assert_eq!(sparse.total_size, 40);
        assert_eq!(sparse.total_padding, 14);
        assert_eq!(sparse.heap_size_class, 48);
        assert_eq!(sparse.optimization.optimized_size, 32);
        assert_eq!(sparse.optimization.bytes_saved, 8);
        assert_eq!(sparse.optimization.optimized_heap_size_class, 32);

        let trap = calc.calculate_struct(&parsed.structs[1], OptimizationStrategy::BalancedGc);
        assert!(trap.has_trailing_zero_sized_trap);
        assert_eq!(trap.total_size, 16);
        assert_eq!(trap.optimization.optimized_size, 8);
        assert_eq!(trap.optimization.bytes_saved, 8);

        let circular = calc.calculate_struct(&parsed.structs[2], OptimizationStrategy::BalancedGc);
        assert_eq!(circular.total_size, 16);
    }

    #[test]
    fn respects_386_64bit_alignment_and_gc_ptrdata() {
        let src = r#"
package p
type S386 struct {
    A bool
    B int64
}
type GcStruct struct {
    A int64
    B int64
    C string
}
"#;
        let parsed = parse_go_file(src);
        let mut calc386 = MemoryCalculator::new(Architecture::I386, true);
        calc386.register_file(&parsed);
        let s386 = calc386.calculate_struct(&parsed.structs[0], OptimizationStrategy::SizeOnly);
        assert_eq!(s386.total_size, 12); // 1B bool + 3B pad + 8B int64 (align 4 on 386)

        let mut calc64 = MemoryCalculator::new(Architecture::Amd64, true);
        calc64.register_file(&parsed);
        let gc = calc64.calculate_struct(&parsed.structs[1], OptimizationStrategy::BalancedGc);
        assert_eq!(gc.gc_ptr_bytes, 32);
        assert_eq!(gc.optimization.optimized_gc_ptr_bytes, 16);
        assert_eq!(gc.optimization.gc_bytes_saved, 16);
    }

    #[test]
    fn demo_go_matches_real_go_compiler_unsafe_offsets() {
        let src = include_str!("../examples/demo.go");
        let parsed = parse_go_file(src);
        let mut calc = MemoryCalculator::new(Architecture::Arm64, true);
        calc.register_file(&parsed);

        let se = calc.calculate_struct(&parsed.structs[0], OptimizationStrategy::BalancedGc);
        assert_eq!(se.name, "SparseEvent");
        assert_eq!((se.total_size, se.alignment), (64, 8));
        assert_eq!(
            se.fields.iter().map(|f| f.offset).collect::<Vec<_>>(),
            vec![0, 8, 16, 24, 40]
        );

        let gc = calc.calculate_struct(&parsed.structs[1], OptimizationStrategy::BalancedGc);
        assert_eq!(gc.name, "GcHeavyRecord");
        assert_eq!((gc.total_size, gc.alignment), (56, 8));
        assert_eq!(
            gc.fields.iter().map(|f| f.offset).collect::<Vec<_>>(),
            vec![0, 8, 16, 40]
        );

        let trap = calc.calculate_struct(&parsed.structs[2], OptimizationStrategy::BalancedGc);
        assert_eq!(trap.name, "TrailingEmptyTrap");
        assert_eq!((trap.total_size, trap.alignment), (16, 8));
        assert_eq!(
            trap.fields.iter().map(|f| f.offset).collect::<Vec<_>>(),
            vec![0, 8]
        );

        let hc = calc.calculate_struct(&parsed.structs[3], OptimizationStrategy::BalancedGc);
        assert_eq!(hc.name, "HotCounter");
        assert_eq!((hc.total_size, hc.alignment), (80, 8));
        assert_eq!(
            hc.fields.iter().map(|f| f.offset).collect::<Vec<_>>(),
            vec![0, 4, 16, 24, 72]
        );
        assert!(hc.has_false_sharing_risk);
    }
}
