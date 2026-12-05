use serde::{Deserialize, Serialize};

/// Target Go architecture for ABI size and alignment rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Architecture {
    #[default]
    Amd64,
    Arm64,
    #[serde(rename = "386")]
    I386,
    Arm,
    Wasm,
}

impl Architecture {
    pub const fn all() -> &'static [Architecture] {
        &[
            Architecture::Amd64,
            Architecture::Arm64,
            Architecture::I386,
            Architecture::Arm,
            Architecture::Wasm,
        ]
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64",
            Self::Arm64 => "arm64",
            Self::I386 => "386",
            Self::Arm => "arm",
            Self::Wasm => "wasm",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Amd64 => "amd64 (64-bit x86)",
            Self::Arm64 => "arm64 (64-bit ARM)",
            Self::I386 => "386 (32-bit x86)",
            Self::Arm => "arm (32-bit ARM)",
            Self::Wasm => "wasm (WebAssembly)",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "amd64" => Some(Self::Amd64),
            "arm64" => Some(Self::Arm64),
            "386" => Some(Self::I386),
            "arm" => Some(Self::Arm),
            "wasm" => Some(Self::Wasm),
            _ => None,
        }
    }

    /// Pointer and `int`/`uint`/`uintptr` size in bytes.
    pub const fn pointer_size(self) -> usize {
        match self {
            Self::Amd64 | Self::Arm64 | Self::Wasm => 8,
            Self::I386 | Self::Arm => 4,
        }
    }

    /// Alignment of plain 64-bit scalars (`int64`, `uint64`, `float64`, `complex128`).
    /// On 32-bit `386` and `arm`, 64-bit scalars are 4-byte aligned (except `atomic.Int64`/`Uint64`).
    pub const fn align64(self) -> usize {
        match self {
            Self::Amd64 | Self::Arm64 | Self::Wasm => 8,
            Self::I386 | Self::Arm => 4,
        }
    }

    /// Grid row width in bytes for visual byte maps.
    pub const fn word_size(self) -> usize {
        self.pointer_size()
    }
}

/// Strategy used when reordering struct fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum OptimizationStrategy {
    /// Zero-size first -> alignment desc -> pointer-bearing first -> size desc.
    /// Minimizes total struct size AND Go GC `ptrdata` scan prefix.
    #[default]
    BalancedGc,
    /// Zero-size first -> alignment desc -> size desc.
    SizeOnly,
}

impl OptimizationStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BalancedGc => "balanced-gc",
            Self::SizeOnly => "size-only",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::BalancedGc => "Size + GC Scan",
            Self::SizeOnly => "Size Only",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "balanced-gc" | "balanced" | "gc" => Some(Self::BalancedGc),
            "size-only" | "size" => Some(Self::SizeOnly),
            _ => None,
        }
    }
}

/// Effective plugin settings (settings schema + persisted quick toggles).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginSettings {
    pub enabled: bool,
    pub architecture: Architecture,
    pub strategy: OptimizationStrategy,
    pub show_memory_map: bool,
    pub show_inline_annotations: bool,
    pub highlight_padding: bool,
    pub show_code_lenses: bool,
    pub padding_warning_threshold: usize,
    pub show_cache_line_warnings: bool,
    pub show_gc_scan_hints: bool,
    pub confirm_before_optimize: bool,
    pub use_known_stdlib_types: bool,
    pub resolve_package_types: bool,
    pub compact_hover_map: bool,
}

impl Default for PluginSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            architecture: Architecture::Amd64,
            strategy: OptimizationStrategy::BalancedGc,
            show_memory_map: true,
            show_inline_annotations: true,
            highlight_padding: true,
            show_code_lenses: true,
            padding_warning_threshold: 8,
            show_cache_line_warnings: true,
            show_gc_scan_hints: true,
            confirm_before_optimize: true,
            use_known_stdlib_types: true,
            resolve_package_types: true,
            compact_hover_map: false,
        }
    }
}

/// Resolved ABI size, alignment, and pointer-presence for a Go type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeInfo {
    pub size: usize,
    pub alignment: usize,
    pub has_pointer: bool,
    pub is_unknown: bool,
}

/// A parsed field declaration inside a Go struct.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedField {
    pub name: String,
    pub type_name: String,
    /// 0-based start line of the field declaration.
    pub line: u32,
    /// 0-based inclusive end line of the field declaration.
    pub end_line: u32,
    /// Byte offset span `(start, end)` of this field statement in the parsed source.
    pub stmt_span: Option<(usize, usize)>,
    pub is_embedded: bool,
    pub tag: Option<String>,
    pub comment: Option<String>,
    /// 1-based group index when multiple names share one declaration line (`a, b int`).
    pub shared_line_group: usize,
}

/// A parsed top-level Go struct declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedStruct {
    pub name: String,
    /// 0-based line of `type Name struct {` (or `Name struct {` inside a grouped `type (...)`).
    pub line: u32,
    /// 0-based line of the closing `}`.
    pub end_line: u32,
    /// Balanced byte offset span `(open_brace, close_brace)` of the struct body, if closed cleanly.
    pub body_span: Option<(usize, usize)>,
    pub fields: Vec<ParsedField>,
    pub is_inline_single_line: bool,
}

/// All Go type & const metadata extracted from a single Go source file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedFile {
    pub package_name: Option<String>,
    pub structs: Vec<ParsedStruct>,
    pub aliases: Vec<(String, String)>,
    pub interfaces: Vec<String>,
    pub consts: Vec<(String, usize)>,
}

/// Computed layout metrics for a single struct field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldLayout {
    pub index: usize,
    pub name: String,
    pub type_name: String,
    pub line: u32,
    pub end_line: u32,
    pub is_embedded: bool,
    pub is_pointer_bearing: bool,
    pub is_zero_sized: bool,
    pub is_unknown_type: bool,
    pub offset: usize,
    pub size: usize,
    pub alignment: usize,
    pub padding_before: usize,
    pub padding_after: usize,
    pub cache_line_start: usize,
    pub cache_line_end: usize,
    pub straddles_cache_line: bool,
    pub tag: Option<String>,
}

/// Optimization recommendation and reordered layout for a struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizationPlan {
    pub optimized_size: usize,
    pub optimized_padding: usize,
    pub optimized_trailing_padding: usize,
    pub optimized_pack_score_pct: u32,
    pub optimized_heap_size_class: usize,
    pub optimized_gc_ptr_bytes: usize,
    pub optimized_cache_lines: usize,
    pub bytes_saved: usize,
    pub gc_bytes_saved: usize,
    pub reordered_indices: Vec<usize>,
    pub optimized_fields: Vec<FieldLayout>,
    pub is_optimal: bool,
}

/// Complete memory layout analysis of one Go struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StructLayout {
    pub name: String,
    pub line: u32,
    pub end_line: u32,
    pub fields: Vec<FieldLayout>,
    pub total_size: usize,
    pub alignment: usize,
    pub total_padding: usize,
    pub trailing_padding: usize,
    pub has_trailing_zero_sized_trap: bool,
    pub pack_score_pct: u32,
    pub cache_lines: usize,
    pub straddling_field_count: usize,
    pub heap_size_class: usize,
    pub gc_ptr_bytes: usize,
    pub has_false_sharing_risk: bool,
    pub optimization: OptimizationPlan,
}

/// Cross-architecture comparison row for a struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchComparisonRow {
    pub arch: String,
    pub label: String,
    pub pointer_size: usize,
    pub total_size: usize,
    pub total_padding: usize,
    pub optimized_size: usize,
    pub bytes_saved: usize,
    pub pack_score_pct: u32,
    pub optimized_pack_score_pct: u32,
    pub heap_size_class: usize,
    pub gc_ptr_bytes: usize,
    pub optimized_gc_ptr_bytes: usize,
    pub cache_lines: usize,
}

/// Summary of one struct discovered during a workspace scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceStructEntry {
    pub path: String,
    pub relative_path: String,
    pub struct_name: String,
    pub line: u32,
    pub total_size: usize,
    pub optimized_size: usize,
    pub bytes_saved: usize,
    pub gc_bytes_saved: usize,
    pub total_padding: usize,
    pub pack_score_pct: u32,
    pub cache_lines: usize,
    pub straddling_fields: usize,
    pub has_trailing_zero_trap: bool,
    pub has_false_sharing_risk: bool,
}
