//! Go Memory Layout Visualizer for OpenIDEA.
//!
//! Computes Go ABI struct field offsets, alignment padding, Go runtime heap size classes,
//! Go GC `ptrdata` scan prefixes, and 64-byte CPU cache-line metrics across `amd64`,
//! `arm64`, `386`, `arm`, and `wasm`. Provides inline inlay hints, styled editor padding
//! decorations, Markdown hover cards with ASCII memory maps, CodeLenses, Quick Fixes,
//! native diff previews, workspace-wide scanning, and an IntelliJ-native tool window.

pub mod calculator;
pub mod known_types;
pub mod memory_map;
pub mod optimizer;
pub mod parser;
pub mod report;
pub mod types;

use std::collections::HashMap;
use std::path::Path;

use openidea_plugin::diagnostics::{DiagnosticsProvider, Document};
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::inlay_hints::{InlayHint, InlayHints, InlayKind};
use openidea_plugin::language_features::{CodeLens, LanguageFeatures};
use openidea_plugin::providers::{CodeAction, Providers};
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    ContentDiff, Context, DecorationColors, Diagnostic, Error, Event, EventKind, Invocation,
    NotificationLevel, PickItem, Plugin, Position, Project, Range, Severity, StatusItem,
    StatusMenuEntry, StyledDecoration, TextEdit, host, register_plugin,
};
use serde_json::{Value, json};

use crate::calculator::MemoryCalculator;
use crate::memory_map::{render_ascii_map, render_hover_map, render_optimized_ascii_map};
use crate::optimizer::{apply_edits_to_string, build_all_struct_edits, build_struct_edit};
use crate::parser::parse_go_file;
use crate::report::{ReportFormat, render_file_report, render_workspace_report};
use crate::types::{
    Architecture, OptimizationStrategy, ParsedFile, PluginSettings, StructLayout,
    WorkspaceStructEntry,
};

pub const VIEW_ID: &str = "memory-layout";
const STATUS_ID: &str = "status";
const DECORATION_SET_ID: &str = "go-memory-padding";

const STORAGE_ENABLED: &str = "override.enabled";
const STORAGE_SHOW_MAP: &str = "override.showMemoryMap";
const STORAGE_ARCH: &str = "override.arch";
const STORAGE_STRATEGY: &str = "override.strategy";

const MAX_DIAGNOSTICS: usize = 500;
const MAX_WORKSPACE_FILES: u32 = 400;

#[derive(Clone, Debug)]
struct CachedAnalysis {
    path: String,
    version: u64,
    arch: Architecture,
    strategy: OptimizationStrategy,
    use_known_types: bool,
    resolve_pkg: bool,
    parsed: ParsedFile,
    layouts: Vec<StructLayout>,
}

#[derive(Default)]
pub struct GoMemoryPlugin {
    settings: PluginSettings,
    initialized: bool,
    cache: Option<CachedAnalysis>,
    last_active_go_path: Option<String>,
    last_workspace_entries: Vec<WorkspaceStructEntry>,
}

impl GoMemoryPlugin {
    fn ensure_settings(&mut self) {
        if !self.initialized {
            self.reload_settings();
            self.initialized = true;
        }
    }

    fn reload_settings(&mut self) {
        let mut s = PluginSettings::default();
        if let Some(v) = host::setting_bool("enabled") {
            s.enabled = v;
        }
        if let Some(v) = host::setting_string("defaultArchitecture").and_then(|x| Architecture::from_str(&x)) {
            s.architecture = v;
        }
        if let Some(v) =
            host::setting_string("optimizationStrategy").and_then(|x| OptimizationStrategy::from_str(&x))
        {
            s.strategy = v;
        }
        if let Some(v) = host::setting_bool("showMemoryMap") {
            s.show_memory_map = v;
        }
        if let Some(v) = host::setting_bool("showInlineAnnotations") {
            s.show_inline_annotations = v;
        }
        if let Some(v) = host::setting_bool("highlightPadding") {
            s.highlight_padding = v;
        }
        if let Some(v) = host::setting_bool("showCodeLenses") {
            s.show_code_lenses = v;
        }
        if let Some(v) = host::setting_number("paddingWarningThreshold") {
            if v.is_finite() && v >= 0.0 {
                s.padding_warning_threshold = v as usize;
            }
        }
        if let Some(v) = host::setting_bool("showCacheLineWarnings") {
            s.show_cache_line_warnings = v;
        }
        if let Some(v) = host::setting_bool("showGcScanHints") {
            s.show_gc_scan_hints = v;
        }
        if let Some(v) = host::setting_bool("confirmBeforeOptimize") {
            s.confirm_before_optimize = v;
        }
        if let Some(v) = host::setting_bool("useKnownStdlibTypes") {
            s.use_known_stdlib_types = v;
        }
        if let Some(v) = host::setting_bool("resolvePackageTypes") {
            s.resolve_package_types = v;
        }
        if let Some(v) = host::setting_bool("compactHoverMap") {
            s.compact_hover_map = v;
        }

        // Quick-toggle overrides stored in optional plugin storage take precedence.
        if let Ok(Some(v)) = host::storage::get(STORAGE_ENABLED) {
            if let Ok(b) = v.parse::<bool>() {
                s.enabled = b;
            }
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_SHOW_MAP) {
            if let Ok(b) = v.parse::<bool>() {
                s.show_memory_map = b;
            }
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_ARCH) {
            if let Some(arch) = Architecture::from_str(&v) {
                s.architecture = arch;
            }
        }
        if let Ok(Some(v)) = host::storage::get(STORAGE_STRATEGY) {
            if let Some(strategy) = OptimizationStrategy::from_str(&v) {
                s.strategy = strategy;
            }
        }

        self.settings = s;
        self.cache = None;
    }

    fn analyze_document(
        &mut self,
        path: &str,
        version: u64,
        text: &str,
        project: Option<&Project>,
    ) -> (&ParsedFile, &[StructLayout]) {
        self.ensure_settings();
        let s = &self.settings;
        let cache_hit = self.cache.as_ref().is_some_and(|c| {
            c.path == path
                && c.version == version
                && c.arch == s.architecture
                && c.strategy == s.strategy
                && c.use_known_types == s.use_known_stdlib_types
                && c.resolve_pkg == s.resolve_package_types
        });

        if !cache_hit {
            let parsed = parse_go_file(text);
            let mut calc = MemoryCalculator::new(s.architecture, s.use_known_stdlib_types);

            if s.resolve_package_types {
                if let Some(proj) = project {
                    register_sibling_package_types(proj, path, &mut calc);
                }
            }
            calc.register_file(&parsed);

            let layouts: Vec<StructLayout> = parsed
                .structs
                .iter()
                .map(|st| calc.calculate_struct(st, s.strategy))
                .collect();

            self.cache = Some(CachedAnalysis {
                path: path.to_owned(),
                version,
                arch: s.architecture,
                strategy: s.strategy,
                use_known_types: s.use_known_stdlib_types,
                resolve_pkg: s.resolve_package_types,
                parsed,
                layouts,
            });
        }

        let cached = self.cache.as_ref().expect("cache populated");
        (&cached.parsed, &cached.layouts)
    }

    fn active_go_editor(ctx: &Invocation) -> Option<host::TextEditor> {
        let ed = ctx.editor()?;
        if is_go_path(&ed.path()) || ed.language().eq_ignore_ascii_case("go") {
            Some(ed)
        } else {
            None
        }
    }

    fn sync_active_editor(&mut self, ctx: &Invocation) {
        self.ensure_settings();
        let active_go = Self::active_go_editor(ctx);
        let Some(editor) = active_go else {
            let _ = host::clear_decorations(DECORATION_SET_ID);
            self.update_status_bar(None);
            self.push_state_to_view(None, &[]);
            return;
        };

        let path = editor.path();
        self.last_active_go_path = Some(path.clone());
        let Ok(doc) = editor.document() else {
            return;
        };
        let project = ctx.project().or_else(|| host::project_of(&path));
        let (_, layouts) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
        let layouts_owned = layouts.to_vec();

        self.apply_editor_decorations(&path, &doc.text, &layouts_owned);
        self.update_status_bar(Some((&path, &layouts_owned)));
        self.push_state_to_view(Some(&path), &layouts_owned);
    }

    fn apply_editor_decorations(&self, path: &str, text: &str, layouts: &[StructLayout]) {
        if !self.settings.enabled || !self.settings.highlight_padding {
            let _ = host::clear_decorations(DECORATION_SET_ID);
            return;
        }

        let lines: Vec<&str> = text.split('\n').collect();
        let mut items = Vec::new();

        for s in layouts {
            for f in &s.fields {
                let is_trap = s.has_trailing_zero_sized_trap && f.index == s.fields.len().saturating_sub(1);
                let has_pad = f.padding_after > 0;
                if !has_pad && !is_trap && !f.straddles_cache_line {
                    continue;
                }

                let Some(line_str) = lines.get(f.line as usize) else {
                    continue;
                };
                let start_col = line_str
                    .char_indices()
                    .find(|(_, c)| !c.is_whitespace())
                    .map(|(b, _)| line_str[..b].encode_utf16().count() as u32)
                    .unwrap_or(0);
                let end_col = line_str.encode_utf16().count() as u32;
                let range = Range::new(Position::new(f.line, start_col), Position::new(f.line, end_col));

                let (fg, bg, style, label) = if is_trap {
                    (
                        Some("#e06c75".to_owned()),
                        Some("#e06c751a".to_owned()),
                        "warning",
                        format!("0B tail trap (+{}B pad)", s.trailing_padding),
                    )
                } else if f.padding_after >= self.settings.padding_warning_threshold {
                    (
                        Some("#d98200".to_owned()),
                        Some("#e5a00d1c".to_owned()),
                        "warning",
                        format!("+{}B pad", f.padding_after),
                    )
                } else if f.padding_after > 0 {
                    (
                        Some("#8c96a6".to_owned()),
                        Some("#e5a00d12".to_owned()),
                        "weak",
                        format!("+{}B pad", f.padding_after),
                    )
                } else {
                    (
                        Some("#4d9ef0".to_owned()),
                        Some("#4d9ef014".to_owned()),
                        "info",
                        format!("CL {}→{}", f.cache_line_start, f.cache_line_end),
                    )
                };

                let md = format!(
                    "**{}.{}** (`{}`)  \nOffset `0x{:02x}`..`0x{:02x}` · **{} B** (align {} B) · Padding after: **{} B**",
                    s.name,
                    f.name,
                    f.type_name,
                    f.offset,
                    f.offset + f.size,
                    f.size,
                    f.alignment,
                    f.padding_after
                );

                items.push(StyledDecoration {
                    range,
                    style: style.to_owned(),
                    hover: Some(label.clone()),
                    after: Some(label),
                    markdown_hover: Some(md),
                    colors: Some(DecorationColors { foreground: fg, background: bg }),
                });
            }
        }

        let _ = host::set_styled_decorations(path, DECORATION_SET_ID, &items);
    }

    fn update_status_bar(&self, file_info: Option<(&str, &[StructLayout])>) {
        let arch = self.settings.architecture.as_str();
        let (text, tooltip) = if !self.settings.enabled {
            (
                format!("Go Mem: Off ({arch})"),
                "Go Memory Layout Visualizer is paused — click to open".to_owned(),
            )
        } else if let Some((path, layouts)) = file_info {
            let total_saved: usize = layouts.iter().map(|s| s.optimization.bytes_saved).sum();
            let total_gc: usize = layouts.iter().map(|s| s.optimization.gc_bytes_saved).sum();
            let name = Path::new(path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(path);
            if total_saved > 0 {
                (
                    format!("Go Mem: -{total_saved}B ({arch})"),
                    format!("{name}: {} structs, {total_saved}B saveable ({arch})", layouts.len()),
                )
            } else if total_gc > 0 {
                (
                    format!("Go Mem: -{total_gc}B GC ({arch})"),
                    format!("{name}: {total_gc}B GC ptrdata reduction available"),
                )
            } else if layouts.is_empty() {
                (
                    format!("Go Mem ({arch})"),
                    format!("{name}: no structs found"),
                )
            } else {
                (
                    format!("Go Mem: Optimal ({arch})"),
                    format!("{name}: all {} structs are tightly packed", layouts.len()),
                )
            }
        } else {
            (
                format!("Go Mem ({arch})"),
                "Go Memory Layout Visualizer — Click to open tool window".to_owned(),
            )
        };

        let item = StatusItem {
            text,
            tooltip: Some(tooltip),
            command: Some("open-visualizer".into()),
        };

        let entries = vec![
            StatusMenuEntry::Header(format!("Go Memory ({arch})")),
            StatusMenuEntry::action("Open Memory Layout Tool Window", "open-visualizer"),
            StatusMenuEntry::action(
                if self.settings.enabled {
                    "Disable Visualizer"
                } else {
                    "Enable Visualizer"
                },
                "toggle-enabled",
            ),
            StatusMenuEntry::action(
                if self.settings.show_memory_map {
                    "Hide Graphical Memory Map"
                } else {
                    "Show Graphical Memory Map"
                },
                "toggle-memory-map",
            ),
            StatusMenuEntry::Separator,
            StatusMenuEntry::action("Optimize All Structs in File", "optimize-file"),
            StatusMenuEntry::action("Preview Optimization Diff", "preview-diff"),
            StatusMenuEntry::action("Switch Target Architecture…", "toggle-architecture"),
            StatusMenuEntry::action("Switch Strategy (Size+GC / Size Only)", "toggle-strategy"),
            StatusMenuEntry::action("Analyze Workspace Structs", "analyze-workspace"),
        ];

        if host::set_status_item_menu(STATUS_ID, &item, &entries).is_err() {
            host::set_status_item(STATUS_ID, &item);
        }
    }

    fn push_state_to_view(&self, path: Option<&str>, layouts: &[StructLayout]) {
        let ascii_maps: HashMap<String, Value> = layouts
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    json!({
                        "before": render_ascii_map(s, 16),
                        "after": render_optimized_ascii_map(s, 16),
                    }),
                )
            })
            .collect();

        let file_name = path
            .and_then(|p| Path::new(p).file_name().and_then(|s| s.to_str()))
            .unwrap_or("");

        let payload = json!({
            "op": "state",
            "settings": {
                "enabled": self.settings.enabled,
                "architecture": self.settings.architecture.as_str(),
                "strategy": self.settings.strategy.as_str(),
                "showMemoryMap": self.settings.show_memory_map,
                "showCacheLineWarnings": self.settings.show_cache_line_warnings,
            },
            "file": path.map(|p| json!({
                "path": p,
                "name": file_name,
                "structs": layouts,
                "asciiMaps": ascii_maps,
            })),
        });

        let _ = host::post_view_message(VIEW_ID, &payload.to_string());
    }

    fn resolve_target_struct<'a>(
        layouts: &'a [StructLayout],
        arg: Option<&str>,
        caret_line: Option<u32>,
    ) -> Option<&'a StructLayout> {
        if let Some(name) = arg.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(found) = layouts.iter().find(|s| s.name == name) {
                return Some(found);
            }
        }
        if let Some(line) = caret_line {
            if let Some(found) = layouts.iter().find(|s| line >= s.line && line <= s.end_line) {
                return Some(found);
            }
        }
        layouts.iter().find(|s| !s.optimization.is_optimal).or_else(|| layouts.first())
    }

    fn optimize_single_struct(
        &mut self,
        ctx: &Invocation,
        arg: Option<&str>,
        skip_confirm: bool,
    ) -> Result<Option<String>, Error> {
        self.ensure_settings();
        let editor = Self::active_go_editor(ctx)
            .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
        let path = editor.path();
        let doc = editor.document()?;
        let caret_line = editor
            .selections()
            .ok()
            .and_then(|s| s.first().map(|r| r.start.line));

        let project = ctx.project().or_else(|| host::project_of(&path));
        let (parsed_structs, layouts) = {
            let (p, l) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
            (p.structs.clone(), l.to_vec())
        };

        let target_layout = Self::resolve_target_struct(&layouts, arg, caret_line)
            .ok_or_else(|| Error::NotFound("No Go struct found in the current file".into()))?;
        if target_layout.optimization.is_optimal {
            return Ok(Some(format!(
                "{} is already optimally laid out ({} B).",
                target_layout.name, target_layout.total_size
            )));
        }

        let target_parsed = parsed_structs
            .iter()
            .find(|s| s.name == target_layout.name && s.line == target_layout.line)
            .ok_or_else(|| Error::NotFound(target_layout.name.clone()))?;

        let edit = build_struct_edit(&doc.text, target_parsed, &target_layout.optimization.reordered_indices)
            .ok_or_else(|| Error::Invalid("Could not build safe field reorder edit".into()))?;

        if !skip_confirm && self.settings.confirm_before_optimize {
            let prompt = format!(
                "Reorder fields of '{}'?\n\nSize: {} B -> {} B (save {} B)\nGC ptrdata: {} B -> {} B (save {} B)\nPack score: {}% -> {}%",
                target_layout.name,
                target_layout.total_size,
                target_layout.optimization.optimized_size,
                target_layout.optimization.bytes_saved,
                target_layout.gc_ptr_bytes,
                target_layout.optimization.optimized_gc_ptr_bytes,
                target_layout.optimization.gc_bytes_saved,
                target_layout.pack_score_pct,
                target_layout.optimization.optimized_pack_score_pct,
            );
            match host::confirm(&format!("Optimize {}", target_layout.name), &prompt) {
                Ok(true) => {}
                Ok(false) => return Err(Error::Cancelled),
                Err(Error::Invalid(_)) => {} // unattended/non-interactive host
                Err(e) => return Err(e),
            }
        }

        let new_version = editor.apply_edits(doc.version, &[edit])?;
        let updated_doc = editor.document()?;
        let (_, new_layouts) =
            self.analyze_document(&path, new_version, &updated_doc.text, project.as_ref());
        let new_layouts_owned = new_layouts.to_vec();
        self.apply_editor_decorations(&path, &updated_doc.text, &new_layouts_owned);
        self.update_status_bar(Some((&path, &new_layouts_owned)));
        self.push_state_to_view(Some(&path), &new_layouts_owned);

        let msg = format!(
            "Optimized {}: {} B -> {} B (saved {} B, GC -{} B)",
            target_layout.name,
            target_layout.total_size,
            target_layout.optimization.optimized_size,
            target_layout.optimization.bytes_saved,
            target_layout.optimization.gc_bytes_saved,
        );
        host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
        Ok(Some(msg))
    }

    fn optimize_all_in_file(&mut self, ctx: &Invocation, skip_confirm: bool) -> Result<Option<String>, Error> {
        self.ensure_settings();
        let editor = Self::active_go_editor(ctx)
            .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
        let path = editor.path();
        let doc = editor.document()?;
        let project = ctx.project().or_else(|| host::project_of(&path));

        let (parsed_structs, layouts) = {
            let (p, l) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
            (p.structs.clone(), l.to_vec())
        };

        let planned = build_all_struct_edits(&doc.text, &parsed_structs, &layouts);
        if planned.is_empty() {
            return Ok(Some("All structs in this file are already optimal.".into()));
        }

        let count = planned.len();
        let total_saved: usize = planned.iter().map(|(_, _, b)| *b).sum();
        if !skip_confirm && self.settings.confirm_before_optimize {
            let msg = format!(
                "Reorder fields in {count} struct(s) in this file to save {total_saved} B total?"
            );
            match host::confirm("Optimize File Structs", &msg) {
                Ok(true) => {}
                Ok(false) => return Err(Error::Cancelled),
                Err(Error::Invalid(_)) => {}
                Err(e) => return Err(e),
            }
        }

        let edits: Vec<TextEdit> = planned.into_iter().map(|(_, e, _)| e).collect();
        let new_version = editor.apply_edits(doc.version, &edits)?;
        let updated_doc = editor.document()?;
        let (_, new_layouts) =
            self.analyze_document(&path, new_version, &updated_doc.text, project.as_ref());
        let new_layouts_owned = new_layouts.to_vec();
        self.apply_editor_decorations(&path, &updated_doc.text, &new_layouts_owned);
        self.update_status_bar(Some((&path, &new_layouts_owned)));
        self.push_state_to_view(Some(&path), &new_layouts_owned);

        let msg = format!("Optimized {count} struct(s), saving {total_saved} B total.");
        host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
        Ok(Some(msg))
    }

    fn open_native_diff(&mut self, ctx: &Invocation, struct_name: Option<&str>) -> Result<(), Error> {
        self.ensure_settings();
        let editor = Self::active_go_editor(ctx)
            .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
        let path = editor.path();
        let doc = editor.document()?;
        let caret_line = editor
            .selections()
            .ok()
            .and_then(|s| s.first().map(|r| r.start.line));
        let project = ctx.project().or_else(|| host::project_of(&path));

        let (parsed_structs, layouts) = {
            let (p, l) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
            (p.structs.clone(), l.to_vec())
        };

        let edits: Vec<TextEdit> = if let Some(name) = struct_name {
            let target = Self::resolve_target_struct(&layouts, Some(name), caret_line)
                .ok_or_else(|| Error::NotFound(name.to_owned()))?;
            let parsed = parsed_structs
                .iter()
                .find(|s| s.name == target.name && s.line == target.line)
                .ok_or_else(|| Error::NotFound(target.name.clone()))?;
            build_struct_edit(&doc.text, parsed, &target.optimization.reordered_indices)
                .into_iter()
                .collect()
        } else {
            build_all_struct_edits(&doc.text, &parsed_structs, &layouts)
                .into_iter()
                .map(|(_, e, _)| e)
                .collect()
        };

        if edits.is_empty() {
            host::notify(
                NotificationLevel::Info,
                "Go Memory Layout",
                "Selected struct(s) already have optimal field ordering.",
            );
            return Ok(());
        }

        let after_text = apply_edits_to_string(&doc.text, &edits);
        let file_name = Path::new(&path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("struct.go");

        let title = match struct_name {
            Some(n) => format!("Go Memory Optimization Preview: {n}"),
            None => format!("Go Memory Optimization Preview: {file_name}"),
        };

        host::open_diff(
            &ContentDiff {
                left: doc.text,
                right: after_text,
                left_label: Some("Current Layout".into()),
                right_label: Some("Optimized Layout".into()),
                title: Some(title),
            },
            Some(file_name),
        )
    }

    fn scan_workspace(&mut self, ctx: &Invocation) -> Result<Vec<WorkspaceStructEntry>, Error> {
        self.ensure_settings();
        let project = ctx
            .project()
            .or_else(|| self.last_active_go_path.as_deref().and_then(host::project_of))
            .ok_or_else(|| Error::Invalid("Open a project containing Go files first".into()))?;

        let task = host::begin_task("Scanning Go structs in workspace", true);
        let root = project.root()?;
        let files = project.find_files("**/*.go", MAX_WORKSPACE_FILES)?;

        let mut entries = Vec::new();
        for (idx, file_path) in files.iter().enumerate() {
            if task.is_cancelled() {
                return Err(Error::Cancelled);
            }
            if is_ignored_go_path(file_path) {
                continue;
            }
            let Ok(text) = project.read_file(file_path) else {
                continue;
            };
            let parsed = parse_go_file(&text);
            if parsed.structs.is_empty() {
                continue;
            }
            let mut calc = MemoryCalculator::new(self.settings.architecture, self.settings.use_known_stdlib_types);
            calc.register_file(&parsed);

            let rel = file_path
                .strip_prefix(&root)
                .map(|s| s.trim_start_matches(['/', '\\']))
                .unwrap_or(file_path)
                .to_owned();

            for st in &parsed.structs {
                let layout = calc.calculate_struct(st, self.settings.strategy);
                entries.push(WorkspaceStructEntry {
                    path: file_path.clone(),
                    relative_path: rel.clone(),
                    struct_name: layout.name,
                    line: layout.line,
                    total_size: layout.total_size,
                    optimized_size: layout.optimization.optimized_size,
                    bytes_saved: layout.optimization.bytes_saved,
                    gc_bytes_saved: layout.optimization.gc_bytes_saved,
                    total_padding: layout.total_padding,
                    pack_score_pct: layout.pack_score_pct,
                    cache_lines: layout.cache_lines,
                    straddling_fields: layout.straddling_field_count,
                    has_trailing_zero_trap: layout.has_trailing_zero_sized_trap,
                    has_false_sharing_risk: layout.has_false_sharing_risk,
                });
            }

            if idx % 20 == 0 {
                let msg = format!("Scanned {}/{} Go files…", idx + 1, files.len());
                task.report(idx as u32, Some(files.len() as u32), Some(&msg));
            }
        }

        entries.sort_by(|a, b| {
            b.bytes_saved
                .cmp(&a.bytes_saved)
                .then_with(|| b.gc_bytes_saved.cmp(&a.gc_bytes_saved))
                .then_with(|| b.total_padding.cmp(&a.total_padding))
                .then_with(|| a.struct_name.cmp(&b.struct_name))
        });

        self.last_workspace_entries = entries.clone();
        Ok(entries)
    }

    fn set_architecture(&mut self, arch: Architecture, ctx: &Invocation) {
        self.settings.architecture = arch;
        self.cache = None;
        let _ = host::storage::set(STORAGE_ARCH, arch.as_str());
        self.sync_active_editor(ctx);
    }

    fn set_strategy(&mut self, strategy: OptimizationStrategy, ctx: &Invocation) {
        self.settings.strategy = strategy;
        self.cache = None;
        let _ = host::storage::set(STORAGE_STRATEGY, strategy.as_str());
        self.sync_active_editor(ctx);
    }

    fn set_enabled(&mut self, enabled: bool, ctx: &Invocation) {
        self.settings.enabled = enabled;
        self.cache = None;
        let _ = host::storage::set(STORAGE_ENABLED, if enabled { "true" } else { "false" });
        self.sync_active_editor(ctx);
    }

    fn set_show_memory_map(&mut self, show: bool, ctx: &Invocation) {
        self.settings.show_memory_map = show;
        let _ = host::storage::set(STORAGE_SHOW_MAP, if show { "true" } else { "false" });
        self.sync_active_editor(ctx);
    }
}

impl Plugin for GoMemoryPlugin {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        self.reload_settings();
        self.initialized = true;
        let _ = host::subscribe(EventKind::FileOpened);
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::EditorFocused);
        let _ = host::subscribe(EventKind::SettingsChanged);
        let _ = host::subscribe(EventKind::CaretMoved);
        let _ = host::subscribe_paths("document-changed", &["**/*.go"]);
        self.update_status_bar(None);
        Ok(())
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        self.ensure_settings();
        match id {
            "open-visualizer" => {
                host::reveal_view(VIEW_ID)?;
                self.sync_active_editor(ctx);
                Ok(None)
            }
            "toggle-enabled" => {
                let next = !self.settings.enabled;
                self.set_enabled(next, ctx);
                let msg = if next {
                    "Go Memory Layout Visualizer enabled."
                } else {
                    "Go Memory Layout Visualizer disabled."
                };
                host::notify(NotificationLevel::Info, "Go Memory Layout", msg);
                Ok(Some(msg.into()))
            }
            "toggle-memory-map" => {
                let next = !self.settings.show_memory_map;
                self.set_show_memory_map(next, ctx);
                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({ "op": "tab", "tab": "inspector" }).to_string(),
                );
                let msg = if next {
                    "Graphical memory map shown."
                } else {
                    "Graphical memory map hidden."
                };
                Ok(Some(msg.into()))
            }
            "optimize-struct" => self.optimize_single_struct(ctx, arg, false),
            "optimize-file" => self.optimize_all_in_file(ctx, false),
            "preview-diff" => {
                self.open_native_diff(ctx, arg.filter(|s| !s.trim().is_empty()))?;
                Ok(None)
            }
            "inspect-struct" => {
                host::reveal_view(VIEW_ID)?;
                self.sync_active_editor(ctx);
                if let Some(name) = arg.map(str::trim).filter(|s| !s.is_empty()) {
                    let _ = host::post_view_message(
                        VIEW_ID,
                        &json!({ "op": "selectStruct", "name": name }).to_string(),
                    );
                }
                Ok(None)
            }
            "toggle-architecture" => {
                let chosen = if let Some(a) = arg.and_then(Architecture::from_str) {
                    a
                } else {
                    let items: Vec<PickItem> = Architecture::all()
                        .iter()
                        .map(|&a| {
                            let desc = if a == self.settings.architecture {
                                "current"
                            } else {
                                a.label()
                            };
                            PickItem::new(a.as_str(), a.as_str()).description(desc)
                        })
                        .collect();
                    let Some(key) = host::pick("Select Go Target Architecture", &items)? else {
                        return Err(Error::Cancelled);
                    };
                    Architecture::from_str(&key).unwrap_or(Architecture::Amd64)
                };
                self.set_architecture(chosen, ctx);
                let msg = format!("Target architecture set to {}.", chosen.as_str());
                host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
                Ok(Some(msg))
            }
            "toggle-strategy" => {
                let next = match self.settings.strategy {
                    OptimizationStrategy::BalancedGc => OptimizationStrategy::SizeOnly,
                    OptimizationStrategy::SizeOnly => OptimizationStrategy::BalancedGc,
                };
                self.set_strategy(next, ctx);
                let msg = format!("Optimization strategy: {}", next.label());
                host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
                Ok(Some(msg))
            }
            "compare-architectures" => {
                host::reveal_view(VIEW_ID)?;
                self.sync_active_editor(ctx);
                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({ "op": "tab", "tab": "compare" }).to_string(),
                );
                Ok(None)
            }
            "analyze-workspace" => {
                host::reveal_view(VIEW_ID)?;
                let entries = self.scan_workspace(ctx)?;
                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({
                        "op": "workspaceResult",
                        "arch": self.settings.architecture.as_str(),
                        "entries": entries,
                    })
                    .to_string(),
                );
                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({ "op": "tab", "tab": "workspace" }).to_string(),
                );
                Ok(Some(format!("Scanned {} Go struct(s).", entries.len())))
            }
            "export-report" => {
                let items = vec![
                    PickItem::new("markdown", "Markdown Report (.md)"),
                    PickItem::new("json", "JSON Report (.json)"),
                    PickItem::new("csv", "CSV Spreadsheet (.csv)"),
                    PickItem::new("ascii", "ASCII Byte Map (selected/first struct)"),
                ];
                let Some(fmt_key) = host::pick("Export Go Memory Layout Report", &items)? else {
                    return Err(Error::Cancelled);
                };
                if fmt_key == "ascii" {
                    return self.run_command("copy-ascii-map", ctx, arg);
                }
                let fmt = ReportFormat::from_str(&fmt_key).unwrap_or(ReportFormat::Markdown);
                let editor = Self::active_go_editor(ctx)
                    .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
                let path = editor.path();
                let doc = editor.document()?;
                let project = ctx.project().or_else(|| host::project_of(&path));
                let arch = self.settings.architecture;
                let strategy = self.settings.strategy;
                let (_, layouts) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
                let content = render_file_report(&path, arch, strategy, layouts, fmt);
                host::copy_to_clipboard(&content)?;
                let msg = format!("Copied {} report to clipboard.", fmt.extension().to_uppercase());
                host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
                Ok(Some(msg))
            }
            "copy-ascii-map" => {
                let editor = Self::active_go_editor(ctx)
                    .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
                let path = editor.path();
                let doc = editor.document()?;
                let caret_line = editor
                    .selections()
                    .ok()
                    .and_then(|s| s.first().map(|r| r.start.line));
                let project = ctx.project().or_else(|| host::project_of(&path));
                let (_, layouts) = self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
                let target = Self::resolve_target_struct(layouts, arg, caret_line)
                    .ok_or_else(|| Error::NotFound("No Go struct found".into()))?;
                let mut text = render_ascii_map(target, 16);
                if !target.optimization.is_optimal {
                    text.push_str("\n\n");
                    text.push_str(&render_optimized_ascii_map(target, 16));
                }
                host::copy_to_clipboard(&text)?;
                let msg = format!("Copied ASCII memory map for {} to clipboard.", target.name);
                host::notify(NotificationLevel::Info, "Go Memory Layout", &msg);
                Ok(Some(msg))
            }
            _ => Err(Error::NotFound(format!("unknown command: {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        self.ensure_settings();
        let mut should_sync = false;
        let mut settings_changed = false;
        let mut caret_line: Option<(String, u32)> = None;

        for ev in events {
            match ev {
                Event::FileOpened(p) | Event::FileSaved(p) if is_go_path(p) => {
                    should_sync = true;
                }
                Event::EditorFocused(Some(p)) if is_go_path(p) => {
                    should_sync = true;
                }
                Event::EditorFocused(None) => {
                    should_sync = true;
                }
                Event::DocumentChanged(dc) if is_go_path(&dc.path) => {
                    should_sync = true;
                }
                Event::Other { kind, data } if kind == "settings-changed" => {
                    let _ = data;
                    settings_changed = true;
                    should_sync = true;
                }
                Event::Other { kind, data } if kind == "caret-moved" => {
                    if let Ok(v) = serde_json::from_str::<Value>(data) {
                        let settled = v.get("settled").and_then(Value::as_bool).unwrap_or(false);
                        let p = v.get("path").and_then(Value::as_str).unwrap_or("");
                        let line = v.get("line").and_then(Value::as_u64).unwrap_or(0) as u32;
                        if settled && is_go_path(p) {
                            caret_line = Some((p.to_owned(), line));
                        }
                    }
                }
                _ => {}
            }
        }

        if settings_changed {
            self.reload_settings();
        }
        if should_sync {
            self.sync_active_editor(ctx);
        }
        if let Some((path, line)) = caret_line {
            if let Some(cached) = self.cache.as_ref().filter(|c| c.path == path) {
                if let Some(st) = cached
                    .layouts
                    .iter()
                    .find(|s| line >= s.line && line <= s.end_line)
                {
                    let _ = host::post_view_message(
                        VIEW_ID,
                        &json!({ "op": "selectStruct", "name": st.name, "line": line }).to_string(),
                    );
                }
            }
        }
    }
}

impl InlayHints for GoMemoryPlugin {
    fn inlay_hints(&mut self, doc: &Document, range: Range) -> Vec<InlayHint> {
        self.ensure_settings();
        if !self.settings.enabled || !self.settings.show_inline_annotations || !is_go_path(&doc.path) {
            return Vec::new();
        }

        let project = host::project_of(&doc.path);
        let arch = self.settings.architecture;
        let (_, layouts) = self.analyze_document(&doc.path, doc.version, &doc.text, project.as_ref());
        let lines: Vec<&str> = doc.text.split('\n').collect();
        let mut hints = Vec::new();

        for s in layouts {
            if s.end_line < range.start.line || s.line > range.end.line {
                continue;
            }
            if let Some(line_str) = lines.get(s.line as usize) {
                let col = line_str.encode_utf16().count() as u32;
                let summary = if s.optimization.bytes_saved > 0 {
                    format!(
                        "{}B · {}% packed · save {}B ({})",
                        s.total_size,
                        s.pack_score_pct,
                        s.optimization.bytes_saved,
                        arch.as_str()
                    )
                } else if s.optimization.gc_bytes_saved > 0 {
                    format!(
                        "{}B · {}% packed · -{}B GC scan",
                        s.total_size, s.pack_score_pct, s.optimization.gc_bytes_saved
                    )
                } else {
                    format!("{}B · {}% packed · optimal", s.total_size, s.pack_score_pct)
                };
                let tip = format!(
                    "Size: {} B (heap class {} B) | Align: {} B | Padding: {} B | GC ptrdata: {} B | Cache lines: {}",
                    s.total_size,
                    s.heap_size_class,
                    s.alignment,
                    s.total_padding,
                    s.gc_ptr_bytes,
                    s.cache_lines
                );
                hints.push(
                    InlayHint::new(Position::new(s.line, col), summary)
                        .kind(InlayKind::Type)
                        .tooltip(tip)
                        .padding_left(),
                );
            }

            for f in &s.fields {
                if f.line < range.start.line || f.line > range.end.line {
                    continue;
                }
                let Some(line_str) = lines.get(f.line as usize) else {
                    continue;
                };
                let col = line_str.encode_utf16().count() as u32;
                let pad_note = if f.padding_after > 0 {
                    format!(" +{}B pad", f.padding_after)
                } else {
                    String::new()
                };
                let label = format!(
                    "[{}..{}] {}B{}",
                    f.offset,
                    f.offset + f.size,
                    f.size,
                    pad_note
                );
                let tip = format!(
                    "{}.{}: {} | offset {}..{} | size {}B | align {}B | padding after {}B | CL #{}{}",
                    s.name,
                    f.name,
                    f.type_name,
                    f.offset,
                    f.offset + f.size,
                    f.size,
                    f.alignment,
                    f.padding_after,
                    f.cache_line_start,
                    if f.is_pointer_bearing { " | GC pointer" } else { "" }
                );
                hints.push(
                    InlayHint::new(Position::new(f.line, col), label)
                        .kind(InlayKind::Other)
                        .tooltip(tip)
                        .padding_left(),
                );
            }
        }

        hints
    }
}

impl HoverProvider for GoMemoryPlugin {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        self.ensure_settings();
        if !self.settings.enabled || !is_go_path(&doc.path) {
            return None;
        }

        let project = host::project_of(&doc.path);
        let arch = self.settings.architecture.as_str();
        let compact_map = self.settings.compact_hover_map;
        let (_, layouts) = self.analyze_document(&doc.path, doc.version, &doc.text, project.as_ref());
        let st = layouts
            .iter()
            .find(|s| at.line >= s.line && at.line <= s.end_line)?;

        if at.line == st.line {
            let opt_line = if st.optimization.bytes_saved > 0 {
                format!(
                    "**Optimization available:** {} B → **{} B** (save **{} B**, pack {}% → **{}%**)",
                    st.total_size,
                    st.optimization.optimized_size,
                    st.optimization.bytes_saved,
                    st.pack_score_pct,
                    st.optimization.optimized_pack_score_pct,
                )
            } else if st.optimization.gc_bytes_saved > 0 {
                format!(
                    "**GC scan optimization:** `ptrdata` {} B → **{} B** (-{} B)",
                    st.gc_ptr_bytes,
                    st.optimization.optimized_gc_ptr_bytes,
                    st.optimization.gc_bytes_saved,
                )
            } else {
                "**Layout is optimal** for this architecture.".to_owned()
            };

            let ascii = render_hover_map(st, compact_map);
            let md = format!(
                "### Go Memory Layout — `{}` (`{arch}`)\n\n\
                | Size | Align | Padding | Pack Score | Heap Class | GC `ptrdata` | Cache Lines |\n\
                |---:|---:|---:|---:|---:|---:|---:|\n\
                | **{} B** | {} B | {} B | {}% | {} B | {} B | {} |\n\n\
                {}\n\n\
                ```text\n{}\n```",
                st.name,
                st.total_size,
                st.alignment,
                st.total_padding,
                st.pack_score_pct,
                st.heap_size_class,
                st.gc_ptr_bytes,
                st.cache_lines,
                opt_line,
                ascii
            );
            return Some(Hover::new(md));
        }

        let field = st
            .fields
            .iter()
            .find(|f| at.line >= f.line && at.line <= f.end_line)?;

        let mut notes = Vec::new();
        if field.padding_after > 0 {
            notes.push(format!("Adds **{} B** padding after this field.", field.padding_after));
        }
        if field.straddles_cache_line {
            notes.push(format!(
                "Straddles 64B cache-line boundary (**CL #{} → CL #{}**).",
                field.cache_line_start, field.cache_line_end
            ));
        }
        if field.is_pointer_bearing {
            notes.push("Pointer-bearing field (scanned by Go GC).".to_owned());
        }
        if field.is_unknown_type {
            notes.push("External/unresolved type — assumed pointer-sized.".to_owned());
        }
        let notes_md = if notes.is_empty() {
            String::new()
        } else {
            format!("\n\n{}", notes.join("  \n"))
        };

        let md = format!(
            "**`{}.{}`** (`{}`) · `{arch}`\n\n\
            - **Offset:** `0x{:02x}..0x{:02x}` (bytes `{}..{}`)\n\
            - **Size:** {} B · **Alignment:** {} B · **Cache Line:** #{}\n\
            - **Padding before / after:** {} B / {} B{}",
            st.name,
            field.name,
            field.type_name,
            field.offset,
            field.offset + field.size,
            field.offset,
            field.offset + field.size,
            field.size,
            field.alignment,
            field.cache_line_start,
            field.padding_before,
            field.padding_after,
            notes_md
        );
        Some(Hover::new(md))
    }
}

impl LanguageFeatures for GoMemoryPlugin {
    fn code_lenses(&mut self, doc: &Document) -> Vec<CodeLens> {
        self.ensure_settings();
        if !self.settings.enabled || !self.settings.show_code_lenses || !is_go_path(&doc.path) {
            return Vec::new();
        }

        let project = host::project_of(&doc.path);
        let (_, layouts) = self.analyze_document(&doc.path, doc.version, &doc.text, project.as_ref());
        let mut lenses = Vec::new();

        for s in layouts {
            let range = Range::new(Position::new(s.line, 0), Position::new(s.line, 0));
            if s.optimization.bytes_saved > 0 {
                lenses.push(CodeLens {
                    range,
                    title: format!(
                        "Optimize layout (save {}B: {}B → {}B)",
                        s.optimization.bytes_saved, s.total_size, s.optimization.optimized_size
                    ),
                    command: "optimize-struct".into(),
                    argument: Some(s.name.clone()),
                });
            } else if s.optimization.gc_bytes_saved > 0 {
                lenses.push(CodeLens {
                    range,
                    title: format!(
                        "Optimize GC scan (-{}B ptrdata)",
                        s.optimization.gc_bytes_saved
                    ),
                    command: "optimize-struct".into(),
                    argument: Some(s.name.clone()),
                });
            }

            lenses.push(CodeLens {
                range,
                title: format!("Memory map ({}B · {}%)", s.total_size, s.pack_score_pct),
                command: "inspect-struct".into(),
                argument: Some(s.name.clone()),
            });
        }

        lenses
    }
}

impl Providers for GoMemoryPlugin {
    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        self.ensure_settings();
        if !self.settings.enabled || !is_go_path(&doc.path) {
            return Vec::new();
        }

        let project = host::project_of(&doc.path);
        let (parsed_structs, layouts) = {
            let (p, l) = self.analyze_document(&doc.path, doc.version, &doc.text, project.as_ref());
            (p.structs.clone(), l.to_vec())
        };

        let mut actions = Vec::new();

        for (parsed, layout) in parsed_structs.iter().zip(layouts.iter()) {
            if layout.optimization.is_optimal {
                continue;
            }
            if selection.end.line < layout.line || selection.start.line > layout.end_line {
                continue;
            }
            if let Some(edit) = build_struct_edit(&doc.text, parsed, &layout.optimization.reordered_indices) {
                let title = if layout.optimization.bytes_saved > 0 {
                    format!(
                        "Go Memory: Optimize '{}' layout (save {} B)",
                        layout.name, layout.optimization.bytes_saved
                    )
                } else {
                    format!(
                        "Go Memory: Optimize '{}' GC pointer scan (-{} B)",
                        layout.name, layout.optimization.gc_bytes_saved
                    )
                };
                actions.push(CodeAction {
                    title,
                    kind: Some("quickfix".into()),
                    preferred: true,
                    edits: vec![(doc.path.clone(), vec![edit])],
                    data: None,
                });
            }
        }

        let all_edits = build_all_struct_edits(&doc.text, &parsed_structs, &layouts);
        if all_edits.len() > 1 {
            let total_saved: usize = all_edits.iter().map(|(_, _, b)| *b).sum();
            let edits: Vec<TextEdit> = all_edits.into_iter().map(|(_, e, _)| e).collect();
            actions.push(CodeAction {
                title: format!("Go Memory: Optimize all structs in file (save {total_saved} B)"),
                kind: Some("refactor".into()),
                preferred: false,
                edits: vec![(doc.path.clone(), edits)],
                data: None,
            });
        }

        actions
    }
}

impl DiagnosticsProvider for GoMemoryPlugin {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        self.ensure_settings();
        if !self.settings.enabled || !is_go_path(&doc.path) {
            return Vec::new();
        }

        let project = host::project_of(&doc.path);
        let warn_threshold = self.settings.padding_warning_threshold;
        let show_cl = self.settings.show_cache_line_warnings;
        let show_gc = self.settings.show_gc_scan_hints;
        let (_, layouts) = self.analyze_document(&doc.path, doc.version, &doc.text, project.as_ref());
        let lines: Vec<&str> = doc.text.split('\n').collect();
        let mut out = Vec::new();

        for s in layouts {
            let struct_range = line_range(&lines, s.line);
            if s.optimization.bytes_saved > 0 {
                let severity = if s.optimization.bytes_saved >= warn_threshold {
                    Severity::Warning
                } else {
                    Severity::Hint
                };
                let msg = format!(
                    "Struct '{}' wastes {} B in padding ({}% packed); reordering fields shrinks it from {} B to {} B (saves {} B).",
                    s.name,
                    s.total_padding,
                    s.pack_score_pct,
                    s.total_size,
                    s.optimization.optimized_size,
                    s.optimization.bytes_saved
                );
                out.push(Diagnostic::new(struct_range, severity, msg).code("go-mem-padding"));
            } else if show_gc && s.optimization.gc_bytes_saved > 0 {
                let msg = format!(
                    "Struct '{}' has {} B of GC ptrdata; moving pointer fields ahead of scalars shrinks GC scan prefix to {} B (-{} B).",
                    s.name,
                    s.gc_ptr_bytes,
                    s.optimization.optimized_gc_ptr_bytes,
                    s.optimization.gc_bytes_saved
                );
                out.push(Diagnostic::new(struct_range, Severity::Hint, msg).code("go-mem-gc-scan"));
            }

            if s.has_trailing_zero_sized_trap {
                if let Some(last) = s.fields.last() {
                    let msg = format!(
                        "Trailing zero-sized field '{}' in '{}' forces +1 B + alignment tail padding ({} B). Move zero-sized fields to the front.",
                        last.name, s.name, s.trailing_padding
                    );
                    out.push(
                        Diagnostic::new(line_range(&lines, last.line), Severity::Warning, msg)
                            .code("go-mem-zero-tail"),
                    );
                }
            }

            if show_cl && s.cache_lines > 1 {
                let msg = format!(
                    "Struct '{}' spans {} 64-byte cache lines ({} B total{}).",
                    s.name,
                    s.cache_lines,
                    s.total_size,
                    if s.has_false_sharing_risk {
                        "; sync/atomic field shares cache line with mutable fields (false-sharing risk)"
                    } else {
                        ""
                    }
                );
                out.push(Diagnostic::new(struct_range, Severity::Info, msg).code("go-mem-cacheline"));

                for f in &s.fields {
                    if f.straddles_cache_line {
                        let msg = format!(
                            "Field '{}.{}' ({} B at offset {}) straddles 64-byte cache lines #{} and #{}.",
                            s.name, f.name, f.size, f.offset, f.cache_line_start, f.cache_line_end
                        );
                        out.push(
                            Diagnostic::new(line_range(&lines, f.line), Severity::Info, msg)
                                .code("go-mem-cacheline-straddle"),
                        );
                    }
                }
            }

            if out.len() >= MAX_DIAGNOSTICS {
                break;
            }
        }

        out.truncate(MAX_DIAGNOSTICS);
        out
    }
}

impl Views for GoMemoryPlugin {
    fn render(&mut self, view: &str, _viewport: Option<Viewport>, _ctx: &Invocation) -> Result<View, Error> {
        if view != VIEW_ID {
            return Err(Error::NotFound(view.into()));
        }
        Ok(View::message("Go Memory Layout Visualizer"))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW_ID {
            return Err(Error::NotFound(view.into()));
        }
        let ViewEvent::Message(raw) = event else {
            return Ok(());
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return Ok(());
        };
        let Some(op) = v.get("op").and_then(Value::as_str) else {
            return Ok(());
        };

        match op {
            "ready" | "refresh" => {
                self.sync_active_editor(ctx);
            }
            "setArch" => {
                if let Some(arch) = v.get("arch").and_then(Value::as_str).and_then(Architecture::from_str) {
                    self.set_architecture(arch, ctx);
                }
            }
            "setStrategy" => {
                if let Some(st) = v
                    .get("strategy")
                    .and_then(Value::as_str)
                    .and_then(OptimizationStrategy::from_str)
                {
                    self.set_strategy(st, ctx);
                }
            }
            "toggleEnabled" => {
                let next = v
                    .get("enabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(!self.settings.enabled);
                self.set_enabled(next, ctx);
            }
            "toggleMemoryMap" => {
                let next = v
                    .get("showMemoryMap")
                    .and_then(Value::as_bool)
                    .unwrap_or(!self.settings.show_memory_map);
                self.set_show_memory_map(next, ctx);
            }
            "jumpToLine" => {
                let line = v.get("line").and_then(Value::as_u64).unwrap_or(0) as u32;
                let path = v
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Self::active_go_editor(ctx).map(|e| e.path()))
                    .or_else(|| self.last_active_go_path.clone());
                if let Some(p) = path {
                    let _ = host::open_location(&p, line, 0);
                }
            }
            "optimizeStruct" => {
                let name = v.get("name").and_then(Value::as_str);
                self.optimize_single_struct(ctx, name, true)?;
            }
            "optimizeAll" => {
                self.optimize_all_in_file(ctx, true)?;
            }
            "previewDiff" => {
                let name = v.get("name").and_then(Value::as_str);
                self.open_native_diff(ctx, name)?;
            }
            "copyAscii" => {
                let text = v.get("text").and_then(Value::as_str).unwrap_or("");
                if !text.is_empty() {
                    host::copy_to_clipboard(text)?;
                    host::notify(
                        NotificationLevel::Info,
                        "Go Memory Layout",
                        "Copied ASCII memory map to clipboard.",
                    );
                }
            }
            "compareArch" => {
                let struct_name = v.get("name").and_then(Value::as_str).unwrap_or("");
                if let Some(editor) = Self::active_go_editor(ctx) {
                    if let Ok(doc) = editor.document() {
                        let parsed = parse_go_file(&doc.text);
                        if let Some(rows) = MemoryCalculator::compare_architectures(
                            &parsed,
                            struct_name,
                            self.settings.strategy,
                            self.settings.use_known_stdlib_types,
                        ) {
                            let _ = host::post_view_message(
                                VIEW_ID,
                                &json!({
                                    "op": "archCompareResult",
                                    "structName": struct_name,
                                    "rows": rows,
                                })
                                .to_string(),
                            );
                        }
                    }
                }
            }
            "scanWorkspace" => {
                let entries = self.scan_workspace(ctx)?;
                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({
                        "op": "workspaceResult",
                        "arch": self.settings.architecture.as_str(),
                        "entries": entries,
                    })
                    .to_string(),
                );
            }
            "exportReport" => {
                let scope = v.get("scope").and_then(Value::as_str).unwrap_or("file");
                let fmt = v
                    .get("format")
                    .and_then(Value::as_str)
                    .and_then(ReportFormat::from_str)
                    .unwrap_or(ReportFormat::Markdown);

                let (filename, content) = if scope == "workspace" {
                    let entries = if self.last_workspace_entries.is_empty() {
                        self.scan_workspace(ctx)?
                    } else {
                        self.last_workspace_entries.clone()
                    };
                    (
                        format!("go-memory-workspace.{}", fmt.extension()),
                        render_workspace_report(
                            self.settings.architecture,
                            self.settings.strategy,
                            &entries,
                            fmt,
                        ),
                    )
                } else {
                    let editor = Self::active_go_editor(ctx)
                        .ok_or_else(|| Error::Invalid("Focus a Go (.go) file first".into()))?;
                    let path = editor.path();
                    let doc = editor.document()?;
                    let project = ctx.project().or_else(|| host::project_of(&path));
                    let arch = self.settings.architecture;
                    let strategy = self.settings.strategy;
                    let (_, layouts) =
                        self.analyze_document(&path, doc.version, &doc.text, project.as_ref());
                    (
                        format!("go-memory-report.{}", fmt.extension()),
                        render_file_report(&path, arch, strategy, layouts, fmt),
                    )
                };

                let _ = host::post_view_message(
                    VIEW_ID,
                    &json!({
                        "op": "exportReady",
                        "filename": filename,
                        "content": content,
                    })
                    .to_string(),
                );
            }
            _ => {}
        }
        Ok(())
    }
}

fn register_sibling_package_types(project: &Project, file_path: &str, calc: &mut MemoryCalculator) {
    let Some(dir) = Path::new(file_path).parent() else {
        return;
    };
    let Ok(root) = project.root() else {
        return;
    };
    let Ok(rel_dir) = dir.strip_prefix(&root) else {
        return;
    };
    let rel_str = rel_dir.to_string_lossy().replace('\\', "/");
    let glob = if rel_str.is_empty() {
        "*.go".to_owned()
    } else {
        format!("{rel_str}/*.go")
    };
    let Ok(siblings) = project.find_files(&glob, 32) else {
        return;
    };
    for sib in siblings {
        if sib == file_path || sib.ends_with("_test.go") {
            continue;
        }
        if Path::new(&sib).parent() != Some(dir) {
            continue;
        }
        if let Ok(text) = project.read_file(&sib) {
            let parsed = parse_go_file(&text);
            calc.register_file(&parsed);
        }
    }
}

fn is_go_path(path: &str) -> bool {
    path.ends_with(".go")
}

fn is_ignored_go_path(path: &str) -> bool {
    path.contains("/vendor/")
        || path.contains("\\vendor\\")
        || path.contains("/.git/")
        || path.contains("/node_modules/")
}

fn line_range(lines: &[&str], line: u32) -> Range {
    let line_str = lines.get(line as usize).copied().unwrap_or("");
    let start_col = line_str
        .char_indices()
        .find(|(_, c)| !c.is_whitespace())
        .map(|(b, _)| line_str[..b].encode_utf16().count() as u32)
        .unwrap_or(0);
    let end_col = line_str.encode_utf16().count() as u32;
    Range::new(Position::new(line, start_col), Position::new(line, end_col))
}

register_plugin!(
    GoMemoryPlugin,
    views,
    providers,
    hover,
    inlay_hints,
    diagnostics,
    language_features
);

#[cfg(test)]
mod tests {
    use super::*;
    use openidea_plugin::mock::MockHost;

    const SAMPLE_GO: &str = r#"package demo

type Sparse struct {
	Active bool
	ID     uint64
	Tag    uint8
	Name   string
}
"#;

    #[test]
    fn inlay_hints_hover_diagnostics_and_quickfix_work_with_mock_host() {
        let mock = MockHost::install();
        mock.open_editor("/project/demo.go", "go", SAMPLE_GO, &[(2, 0, 2, 0)]);

        let mut plugin = GoMemoryPlugin::default();
        let doc = Document {
            path: "/project/demo.go".into(),
            language: "go".into(),
            version: 1,
            text: SAMPLE_GO.into(),
        };

        let hints = plugin.inlay_hints(
            &doc,
            Range::new(Position::new(0, 0), Position::new(20, 0)),
        );
        assert!(hints.iter().any(|h| h.label.contains("40B") && h.label.contains("save 8B")));
        assert!(hints.iter().any(|h| h.label.contains("+7B pad")));

        let hover = plugin.hover(&doc, Position::new(2, 5)).expect("struct hover");
        assert!(hover.markdown.contains("Sparse"));
        assert!(hover.markdown.contains("40 B"));
        assert!(hover.markdown.contains("0008  "));

        mock.refresh_diagnostics(&mut plugin);
        let diags = &mock.provider_diagnostics()["/project/demo.go"];
        assert!(diags.iter().any(|d| d.code.as_deref() == Some("go-mem-padding")));

        let lenses = plugin.code_lenses(&doc);
        assert_eq!(lenses.len(), 2);
        assert!(lenses[0].title.contains("Optimize layout"));

        let actions = plugin.code_actions(&doc, Range::new(Position::new(3, 0), Position::new(3, 5)));
        assert_eq!(actions.len(), 1);
        assert!(actions[0].preferred);
    }

    #[test]
    fn commands_optimize_diff_toggle_and_view_bridge_work() {
        let mock = MockHost::install();
        mock.set_project_root(Some("/project"));
        mock.add_file("/project/demo.go", SAMPLE_GO);
        mock.open_editor("/project/demo.go", "go", SAMPLE_GO, &[(3, 2, 3, 2)]);

        let mut plugin = GoMemoryPlugin::default();
        let inv = mock.invocation();

        // Toggle memory map via command
        plugin.run_command("toggle-memory-map", &inv, None).unwrap();
        assert!(!plugin.settings.show_memory_map);
        plugin.run_command("toggle-memory-map", &inv, None).unwrap();
        assert!(plugin.settings.show_memory_map);

        // Copy ASCII map
        plugin.run_command("copy-ascii-map", &inv, Some("Sparse")).unwrap();
        assert!(mock.clipboard().unwrap().contains("Sparse  40B"));

        // View ready & optimizeStruct message
        plugin
            .handle(
                VIEW_ID,
                ViewEvent::Message(r#"{"op":"ready"}"#.into()),
                &inv,
            )
            .unwrap();
        assert!(!mock.view_messages().is_empty());

        plugin
            .handle(
                VIEW_ID,
                ViewEvent::Message(r#"{"op":"optimizeStruct","name":"Sparse"}"#.into()),
                &inv,
            )
            .unwrap();
        let updated = mock.editor_text();
        assert!(updated.contains("ID     uint64"));
        let re_parsed = parse_go_file(&updated);
        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&re_parsed);
        let layout = calc.calculate_struct(&re_parsed.structs[0], OptimizationStrategy::BalancedGc);
        assert_eq!(layout.total_size, 32);

        // Toggle enabled off clears decorations
        plugin.run_command("toggle-enabled", &inv, None).unwrap();
        assert!(!plugin.settings.enabled);
        assert!(mock.styled_decorations().is_empty());
    }

    fn apply_preferred_quickfix(source: &str, cursor_line: u32) -> Option<String> {
        let mock = MockHost::install();
        mock.open_editor("/project/demo.go", "go", source, &[(cursor_line, 0, cursor_line, 0)]);

        let mut plugin = GoMemoryPlugin::default();
        let doc = Document {
            path: "/project/demo.go".into(),
            language: "go".into(),
            version: 1,
            text: source.into(),
        };

        let actions = plugin.code_actions(
            &doc,
            Range::new(Position::new(cursor_line, 0), Position::new(cursor_line, 0)),
        );
        let preferred = actions
            .into_iter()
            .find(|a| a.preferred && a.kind.as_deref() == Some("quickfix"))?;
        let edits = preferred
            .edits
            .iter()
            .find(|(path, _)| path == "/project/demo.go")
            .map(|(_, edits)| edits.as_slice())?;
        Some(apply_edits_to_string(source, edits))
    }

    fn assert_go_compiles(source: &str, label: &str) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static COUNTER: AtomicUsize = AtomicUsize::new(0);

        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir();
        let go_path = dir.join(format!("openidea_gomem_{pid}_{seq}_{label}.go"));
        let obj_path = dir.join(format!("openidea_gomem_{pid}_{seq}_{label}.o"));

        std::fs::write(&go_path, source).expect("write temp go file");
        let result = std::process::Command::new("go")
            .args(["tool", "compile", "-o"])
            .arg(&obj_path)
            .arg(&go_path)
            .output();

        let _ = std::fs::remove_file(&go_path);
        let _ = std::fs::remove_file(&obj_path);

        match result {
            Ok(output) => {
                assert!(
                    output.status.success(),
                    "go tool compile failed for {label}:\nstderr:\n{}\nsource:\n{source}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => panic!("failed to spawn `go tool compile` for {label}: {err}"),
        }
    }

    #[test]
    fn quickfix_reorders_inline_struct_preserving_nested_anonymous_struct_fields() {
        let src = "package demo\ntype Outer struct { A bool; Inner struct { X int64; Y bool }; Z byte; B int64 }\nvar _ = Outer{A: true, Z: 1}\n";
        let updated = apply_preferred_quickfix(src, 1).expect("preferred quickfix edit");

        assert!(
            updated.contains("Inner struct { X int64; Y bool }"),
            "Inner struct must stay intact, got:\n{updated}"
        );

        let re_parsed = parse_go_file(&updated);
        assert_eq!(re_parsed.structs.len(), 1);
        let outer = &re_parsed.structs[0];
        assert_eq!(outer.name, "Outer");
        let field_names: Vec<&str> = outer.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(field_names, vec!["Inner", "B", "A", "Z"]);
        assert_eq!(outer.fields[0].type_name, "struct { X int64; Y bool }");

        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&re_parsed);
        let layout = calc.calculate_struct(outer, OptimizationStrategy::BalancedGc);
        assert_eq!(layout.total_size, 32);
        assert_eq!(layout.optimization.bytes_saved, 0);

        assert_go_compiles(&updated, "nested_inline");
    }

    #[test]
    fn quickfix_preserves_struct_tags_and_block_comments_in_inline_struct() {
        let src = concat!(
            "package demo\n",
            "type Tagged struct { A bool `json:\"a;b\" xml:\"x}y\"`; /* keep;1 */ B int64 `json:\"b;c\"` /* keep;2 */; C byte \"tag;z\" }\n",
            "var _ = Tagged{A: true, B: 1, C: 2}\n",
        );
        let updated = apply_preferred_quickfix(src, 1).expect("preferred quickfix edit");

        assert!(updated.contains("`json:\"a;b\" xml:\"x}y\"`"), "got:\n{updated}");
        assert!(updated.contains("`json:\"b;c\"`"), "got:\n{updated}");
        assert!(updated.contains("\"tag;z\""), "got:\n{updated}");
        assert!(updated.contains("/* keep;1 */"), "got:\n{updated}");
        assert!(updated.contains("/* keep;2 */"), "got:\n{updated}");

        let re_parsed = parse_go_file(&updated);
        assert_eq!(re_parsed.structs.len(), 1);
        let tagged = &re_parsed.structs[0];
        let names: Vec<&str> = tagged.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["B", "A", "C"]);

        let mut calc = MemoryCalculator::new(Architecture::Amd64, true);
        calc.register_file(&re_parsed);
        let layout = calc.calculate_struct(tagged, OptimizationStrategy::BalancedGc);
        assert_eq!(layout.total_size, 16);
        assert_eq!(layout.optimization.bytes_saved, 0);

        assert_go_compiles(&updated, "tagged_inline");
    }

    #[test]
    fn quickfix_preserves_trailing_comment_with_brace_on_inline_struct() {
        let src = "package demo\ntype WithComment struct { A bool; B int64; C byte } // note: { not; a } struct\nvar _ = WithComment{A: true, B: 1, C: 2}\n";
        let updated = apply_preferred_quickfix(src, 1).expect("preferred quickfix edit");

        assert_eq!(
            updated,
            "package demo\ntype WithComment struct { B int64; A bool; C byte } // note: { not; a } struct\nvar _ = WithComment{A: true, B: 1, C: 2}\n"
        );
        assert_go_compiles(&updated, "trailing_comment_inline");
    }

    #[test]
    fn quickfix_declines_edit_for_unbalanced_inline_struct() {
        let src = "package demo\ntype Broken struct { A bool; Inner struct { X int64; Y bool ; B int64 }\n";
        assert_eq!(apply_preferred_quickfix(src, 1), None);
    }
}
