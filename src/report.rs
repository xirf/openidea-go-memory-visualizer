use crate::memory_map::{render_ascii_map, render_optimized_ascii_map};
use crate::types::{Architecture, OptimizationStrategy, StructLayout, WorkspaceStructEntry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportFormat {
    Markdown,
    Json,
    Csv,
}

impl ReportFormat {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "markdown" | "md" => Some(Self::Markdown),
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            _ => None,
        }
    }

    pub const fn extension(self) -> &'static str {
        match self {
            Self::Markdown => "md",
            Self::Json => "json",
            Self::Csv => "csv",
        }
    }
}

pub fn render_file_report(
    file_path: &str,
    arch: Architecture,
    strategy: OptimizationStrategy,
    layouts: &[StructLayout],
    format: ReportFormat,
) -> String {
    match format {
        ReportFormat::Json => serde_json::to_string_pretty(&serde_json::json!({
            "file": file_path,
            "architecture": arch.as_str(),
            "strategy": strategy.as_str(),
            "structs": layouts,
        }))
        .unwrap_or_else(|_| "{}".into()),
        ReportFormat::Csv => {
            let mut out = String::from(
                "struct,line,size_bytes,padding_bytes,pack_pct,heap_class,gc_ptr_bytes,cache_lines,optimized_size_bytes,bytes_saved,gc_bytes_saved\n",
            );
            for s in layouts {
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{},{}\n",
                    csv_escape(&s.name),
                    s.line + 1,
                    s.total_size,
                    s.total_padding,
                    s.pack_score_pct,
                    s.heap_size_class,
                    s.gc_ptr_bytes,
                    s.cache_lines,
                    s.optimization.optimized_size,
                    s.optimization.bytes_saved,
                    s.optimization.gc_bytes_saved,
                ));
            }
            out
        }
        ReportFormat::Markdown => {
            let total_saved: usize = layouts.iter().map(|s| s.optimization.bytes_saved).sum();
            let mut out = format!(
                "# Go Memory Layout Report\n\n- **File:** `{file_path}`\n- **Architecture:** `{}`\n- **Strategy:** {}\n- **Structs:** {} (total saveable: **{} B**)\n\n",
                arch.as_str(),
                strategy.label(),
                layouts.len(),
                total_saved
            );
            out.push_str("| Struct | Line | Size | Padding | Pack % | Heap Class | GC Scan | Cache Lines | Optimized | Save |\n");
            out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n");
            for s in layouts {
                out.push_str(&format!(
                    "| `{}` | {} | {} B | {} B | {}% | {} B | {} B | {} | {} B | {} B |\n",
                    s.name,
                    s.line + 1,
                    s.total_size,
                    s.total_padding,
                    s.pack_score_pct,
                    s.heap_size_class,
                    s.gc_ptr_bytes,
                    s.cache_lines,
                    s.optimization.optimized_size,
                    s.optimization.bytes_saved,
                ));
            }
            for s in layouts {
                if !s.optimization.is_optimal {
                    out.push_str(&format!(
                        "\n## `{}`\n\n```text\n{}\n```\n\nAfter optimization:\n\n```text\n{}\n```\n",
                        s.name,
                        render_ascii_map(s, 16),
                        render_optimized_ascii_map(s, 16),
                    ));
                }
            }
            out
        }
    }
}

pub fn render_workspace_report(
    arch: Architecture,
    strategy: OptimizationStrategy,
    entries: &[WorkspaceStructEntry],
    format: ReportFormat,
) -> String {
    match format {
        ReportFormat::Json => serde_json::to_string_pretty(&serde_json::json!({
            "architecture": arch.as_str(),
            "strategy": strategy.as_str(),
            "structs": entries,
        }))
        .unwrap_or_else(|_| "{}".into()),
        ReportFormat::Csv => {
            let mut out = String::from(
                "file,struct,line,size_bytes,optimized_size_bytes,bytes_saved,gc_bytes_saved,padding_bytes,pack_pct,cache_lines\n",
            );
            for e in entries {
                out.push_str(&format!(
                    "{},{},{},{},{},{},{},{},{},{}\n",
                    csv_escape(&e.relative_path),
                    csv_escape(&e.struct_name),
                    e.line + 1,
                    e.total_size,
                    e.optimized_size,
                    e.bytes_saved,
                    e.gc_bytes_saved,
                    e.total_padding,
                    e.pack_score_pct,
                    e.cache_lines,
                ));
            }
            out
        }
        ReportFormat::Markdown => {
            let total_saved: usize = entries.iter().map(|e| e.bytes_saved).sum();
            let mut out = format!(
                "# Workspace Go Memory Layout Report\n\n- **Architecture:** `{}`\n- **Strategy:** {}\n- **Structs scanned:** {} (total saveable: **{} B**)\n\n",
                arch.as_str(),
                strategy.label(),
                entries.len(),
                total_saved
            );
            out.push_str("| Struct | File | Size | Opt | Save | GC Save | Pack % | Cache Lines |\n");
            out.push_str("|---|---|---:|---:|---:|---:|---:|---:|\n");
            for e in entries {
                out.push_str(&format!(
                    "| `{}` | `{}:{}` | {} B | {} B | {} B | {} B | {}% | {} |\n",
                    e.struct_name,
                    e.relative_path,
                    e.line + 1,
                    e.total_size,
                    e.optimized_size,
                    e.bytes_saved,
                    e.gc_bytes_saved,
                    e.pack_score_pct,
                    e.cache_lines,
                ));
            }
            out
        }
    }
}

fn csv_escape(val: &str) -> String {
    if val.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", val.replace('"', "\"\""))
    } else {
        val.to_owned()
    }
}
