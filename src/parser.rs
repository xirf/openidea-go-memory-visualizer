use crate::types::{ParsedField, ParsedFile, ParsedStruct};

const MAX_STRUCTS_PER_FILE: usize = 512;
const MAX_BRACE_DEPTH: usize = 64;

/// Parse a Go source file for structs, type aliases, interfaces, and integer constants.
pub fn parse_go_file(source: &str) -> ParsedFile {
    let mut result = ParsedFile::default();
    let line_starts = compute_line_starts(source);
    let bytes = source.as_bytes();
    let len = bytes.len();

    let mut i = 0;
    let mut brace_depth = 0usize;

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }

        // Track top-level vs nested brace depth for safety.
        match bytes[i] {
            b'{' => {
                brace_depth = brace_depth.saturating_add(1);
                i += 1;
                continue;
            }
            b'}' => {
                brace_depth = brace_depth.saturating_sub(1);
                i += 1;
                continue;
            }
            b'"' | b'`' | b'\'' => {
                i = skip_string_or_rune(bytes, i);
                continue;
            }
            _ => {}
        }

        if brace_depth == 0 && starts_with_keyword(bytes, i, b"package") {
            let after_kw = skip_ws_inline(bytes, i + 7);
            let (ident, next_i) = read_ident(source, after_kw);
            if !ident.is_empty() && result.package_name.is_none() {
                result.package_name = Some(ident.to_owned());
            }
            i = next_i;
            continue;
        }

        if brace_depth == 0 && starts_with_keyword(bytes, i, b"const") {
            i = parse_const_decl(source, i + 5, &mut result.consts);
            continue;
        }

        if brace_depth == 0 && starts_with_keyword(bytes, i, b"type") {
            i = parse_type_decl(source, &line_starts, i + 4, &mut result);
            if result.structs.len() >= MAX_STRUCTS_PER_FILE {
                break;
            }
            continue;
        }

        // Advance past identifier or single byte.
        if is_ident_start(bytes[i]) {
            while i < len && is_ident_cont(bytes[i]) {
                i += 1;
            }
        } else {
            i += 1;
        }
    }

    result
}

fn parse_type_decl(source: &str, line_starts: &[usize], start: usize, out: &mut ParsedFile) -> usize {
    let bytes = source.as_bytes();
    let mut i = skip_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return i;
    }

    if bytes[i] == b'(' {
        i += 1;
        while i < bytes.len() {
            i = skip_ws_and_comments(bytes, i);
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b')' {
                return i + 1;
            }
            if bytes[i] == b';' {
                i += 1;
                continue;
            }
            let next = parse_single_type_spec(source, line_starts, i, out);
            if next <= i {
                i += 1;
            } else {
                i = next;
            }
            if out.structs.len() >= MAX_STRUCTS_PER_FILE {
                break;
            }
        }
        return i;
    }

    parse_single_type_spec(source, line_starts, i, out)
}

fn parse_single_type_spec(
    source: &str,
    line_starts: &[usize],
    start: usize,
    out: &mut ParsedFile,
) -> usize {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = skip_ws_and_comments(bytes, start);
    let (name, after_name) = read_ident(source, i);
    if name.is_empty() {
        return advance_to_eol_or_semi(bytes, i);
    }
    let decl_offset = i;
    i = skip_ws_inline(bytes, after_name);

    // Optional generic type parameters: `[T any, K comparable]`
    if i < len && bytes[i] == b'[' {
        i = skip_balanced(bytes, i, b'[', b']');
        i = skip_ws_inline(bytes, i);
    }

    // Optional `=` for type alias: `type Foo = Bar`
    let mut is_alias = false;
    if i < len && bytes[i] == b'=' {
        is_alias = true;
        i = skip_ws_inline(bytes, i + 1);
    }

    if i >= len {
        return i;
    }

    if starts_with_keyword(bytes, i, b"struct") {
        let after_kw = skip_ws_and_comments(bytes, i + 6);
        if after_kw < len && bytes[after_kw] == b'{' {
            let balanced_end = skip_balanced_checked(bytes, after_kw, b'{', b'}');
            let body_end = balanced_end.unwrap_or(len);
            if !is_alias {
                let decl_line = offset_to_line(line_starts, decl_offset);
                let end_line = offset_to_line(line_starts, body_end.saturating_sub(1));
                let body_span = balanced_end.and_then(|end| {
                    let close = end.checked_sub(1)?;
                    (close > after_kw && bytes.get(close) == Some(&b'}'))
                        .then_some((after_kw, close))
                });
                let body_start = after_kw + 1;
                let body_close = body_end.saturating_sub(1).max(body_start);
                let fields = parse_struct_body(
                    source,
                    line_starts,
                    body_start,
                    body_close,
                    decl_line == end_line,
                );
                out.structs.push(ParsedStruct {
                    name: name.to_owned(),
                    line: decl_line,
                    end_line,
                    body_span,
                    fields,
                    is_inline_single_line: decl_line == end_line,
                });
            }
            return body_end;
        }
    }

    if starts_with_keyword(bytes, i, b"interface") {
        let after_kw = skip_ws_and_comments(bytes, i + 9);
        out.interfaces.push(name.to_owned());
        if after_kw < len && bytes[after_kw] == b'{' {
            return skip_balanced(bytes, after_kw, b'{', b'}');
        }
        return after_kw;
    }

    // Read type target until end of line / `;` / `)` (balanced brackets/parens).
    let target_start = i;
    let target_end = scan_type_expr_end(bytes, i);
    let target = clean_type_text(&source[target_start..target_end]);
    if !target.is_empty() {
        out.aliases.push((name.to_owned(), target));
    }
    target_end
}

pub(crate) fn parse_struct_body(
    source: &str,
    line_starts: &[usize],
    body_start: usize,
    body_end: usize,
    is_single_line: bool,
) -> Vec<ParsedField> {
    let mut fields = Vec::new();
    let bytes = source.as_bytes();
    let mut i = body_start;
    let mut shared_group_counter = 0usize;

    while i < body_end {
        i = skip_ws_and_comments_bounded(bytes, i, body_end);
        if i >= body_end {
            break;
        }
        if bytes[i] == b';' {
            i += 1;
            continue;
        }

        let stmt_start = i;
        let stmt_end = find_field_stmt_end(bytes, i, body_end);
        if stmt_end <= stmt_start {
            i += 1;
            continue;
        }

        let raw_stmt = &source[stmt_start..stmt_end];
        let mut parsed = parse_field_statement(
            raw_stmt,
            stmt_start,
            line_starts,
            &mut shared_group_counter,
            is_single_line,
        );
        fields.append(&mut parsed);

        i = stmt_end;
        if i < body_end && (bytes[i] == b';' || bytes[i] == b'\n') {
            i += 1;
        }
    }

    fields
}

fn find_field_stmt_end(bytes: &[u8], start: usize, limit: usize) -> usize {
    let mut i = start;
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;

    while i < limit {
        match bytes[i] {
            b'"' | b'`' | b'\'' => {
                i = skip_string_or_rune(bytes, i).min(limit);
                continue;
            }
            b'/' if i + 1 < limit && bytes[i + 1] == b'/' => {
                // Line comment terminates only when top-level.
                if brace == 0 && paren == 0 && bracket == 0 {
                    return i;
                }
                i = advance_to_eol(bytes, i + 2).min(limit);
                continue;
            }
            b'/' if i + 1 < limit && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i + 2).min(limit);
                continue;
            }
            b'{' => {
                brace = (brace + 1).min(MAX_BRACE_DEPTH);
                i += 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                i += 1;
            }
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket += 1;
                i += 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                i += 1;
            }
            b'\n' | b';' if brace == 0 && paren == 0 && bracket == 0 => {
                return i;
            }
            _ => {
                i += 1;
            }
        }
    }

    limit
}

fn parse_field_statement(
    raw: &str,
    stmt_offset: usize,
    line_starts: &[usize],
    shared_group_counter: &mut usize,
    _is_single_line: bool,
) -> Vec<ParsedField> {
    let trimmed_end_raw = raw.trim_end();
    if trimmed_end_raw.is_empty() {
        return Vec::new();
    }

    let stmt_span = Some((stmt_offset, stmt_offset + trimmed_end_raw.len()));
    let start_line = offset_to_line(line_starts, stmt_offset);
    let end_offset = stmt_offset + trimmed_end_raw.len().saturating_sub(1);
    let end_line = offset_to_line(line_starts, end_offset);

    // Strip comments before extracting trailing raw-string / quoted tag (`...`).
    let uncommented = strip_comments(trimmed_end_raw);
    let (without_tag, tag) = extract_trailing_tag(&uncommented);
    let core = without_tag.trim().to_owned();
    if core.is_empty() {
        return Vec::new();
    }

    // Check for embedded field vs named field(s).
    // Embedded fields have no separate type token after the identifier/selector:
    //   `sync.Mutex`, `*http.Request`, `pkg.Generic[T]`, `Embedded`
    // Named fields start with one or more comma-separated identifiers followed by a type:
    //   `ID uint64`, `a, b, c int32`, `Meta struct { ... }`
    let bytes = core.as_bytes();
    let (first_tok, after_first) = read_ident(&core, 0);

    // Embedded pointer (`*T`) or non-ident start cannot be a named field.
    if first_tok.is_empty() {
        let embedded_name = extract_embedded_name(&core);
        return vec![ParsedField {
            name: embedded_name,
            type_name: clean_type_text(&core),
            line: start_line,
            end_line,
            stmt_span,
            is_embedded: true,
            tag,
            comment: None,
            shared_line_group: 0,
        }];
    }

    let mut pos = skip_ws_any(bytes, after_first);
    // Embedded selector (`pkg.Type`) or embedded generic (`Box[T]`) has `.` or `[`
    // immediately after the identifier (or after whitespace only for `.`? No, Go selectors
    // don't allow spaces before `[` on generic embedded types, whereas `Data [16]byte`
    // has whitespace before `[`).
    let is_embedded_selector =
        after_first < bytes.len() && (bytes[after_first] == b'.' || bytes[after_first] == b'[');
    if pos >= bytes.len() || is_embedded_selector {
        let embedded_name = extract_embedded_name(&core);
        return vec![ParsedField {
            name: embedded_name,
            type_name: clean_type_text(&core),
            line: start_line,
            end_line,
            stmt_span,
            is_embedded: true,
            tag,
            comment: None,
            shared_line_group: 0,
        }];
    }

    // Collect comma-separated names (`a, b, c Type`).
    let mut names = vec![first_tok.to_owned()];
    while pos < bytes.len() && bytes[pos] == b',' {
        pos = skip_ws_any(bytes, pos + 1);
        let (next_name, after_next) = read_ident(&core, pos);
        if next_name.is_empty() {
            break;
        }
        names.push(next_name.to_owned());
        pos = skip_ws_any(bytes, after_next);
    }

    let type_part = clean_type_text(&core[pos..]);
    if type_part.is_empty() {
        return Vec::new();
    }

    let group = if names.len() > 1 {
        *shared_group_counter += 1;
        *shared_group_counter
    } else {
        0
    };

    names
        .into_iter()
        .map(|name| ParsedField {
            name,
            type_name: type_part.clone(),
            line: start_line,
            end_line,
            stmt_span,
            is_embedded: false,
            tag: tag.clone(),
            comment: None,
            shared_line_group: group,
        })
        .collect()
}

fn extract_trailing_tag(s: &str) -> (&str, Option<String>) {
    let trimmed = s.trim_end();
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut last_top_level_tag: Option<(usize, usize)> = None;

    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'`' if brace == 0 && paren == 0 && bracket == 0 => {
                if let Some(next) = skip_closed_string_or_rune(bytes, i) {
                    last_top_level_tag = Some((i, next));
                    i = next;
                } else {
                    break;
                }
            }
            b'"' | b'`' | b'\'' => {
                i = skip_string_or_rune(bytes, i);
            }
            b'{' => {
                brace += 1;
                i += 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                i += 1;
            }
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket += 1;
                i += 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    if let Some((open_idx, close_end)) = last_top_level_tag {
        if close_end == bytes.len() && open_idx > 0 {
            return (&trimmed[..open_idx], Some(trimmed[open_idx..close_end].to_owned()));
        }
    }
    (trimmed, None)
}

fn extract_embedded_name(type_expr: &str) -> String {
    let no_ptr = type_expr.trim().trim_start_matches('*').trim();
    let no_generics = no_ptr.split('[').next().unwrap_or(no_ptr);
    no_generics
        .rsplit('.')
        .next()
        .unwrap_or(no_generics)
        .trim()
        .to_owned()
}

fn parse_const_decl(source: &str, start: usize, out: &mut Vec<(String, usize)>) -> usize {
    let bytes = source.as_bytes();
    let mut i = skip_ws_and_comments(bytes, start);
    if i >= bytes.len() {
        return i;
    }

    if bytes[i] == b'(' {
        i += 1;
        while i < bytes.len() {
            i = skip_ws_and_comments(bytes, i);
            if i >= bytes.len() {
                break;
            }
            if bytes[i] == b')' {
                return i + 1;
            }
            i = parse_const_spec(source, i, out);
        }
        return i;
    }

    parse_const_spec(source, i, out)
}

fn parse_const_spec(source: &str, start: usize, out: &mut Vec<(String, usize)>) -> usize {
    let bytes = source.as_bytes();
    let line_end = advance_to_eol_or_semi(bytes, start);
    let raw = strip_comments(&source[start..line_end]);
    if let Some((lhs, rhs)) = raw.split_once('=') {
        let name = lhs.split_whitespace().next().unwrap_or("").trim();
        if !name.is_empty() && is_ident(name) {
            if let Some(val) = eval_simple_int_expr(rhs.trim()) {
                out.push((name.to_owned(), val));
            }
        }
    }
    if line_end < bytes.len() && bytes[line_end] == b';' {
        line_end + 1
    } else {
        line_end
    }
}

fn eval_simple_int_expr(expr: &str) -> Option<usize> {
    let expr = expr.trim();
    if let Some((a, b)) = expr.split_once("<<") {
        let base = parse_int_literal(a.trim())?;
        let shift = parse_int_literal(b.trim())?;
        return base.checked_shl(u32::try_from(shift).ok()?);
    }
    if let Some((a, b)) = expr.split_once('*') {
        return parse_int_literal(a.trim())?.checked_mul(parse_int_literal(b.trim())?);
    }
    if let Some((a, b)) = expr.split_once('+') {
        return parse_int_literal(a.trim())?.checked_add(parse_int_literal(b.trim())?);
    }
    parse_int_literal(expr)
}

fn parse_int_literal(s: &str) -> Option<usize> {
    let clean: String = s.chars().filter(|&c| c != '_').collect();
    if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = clean.strip_prefix("0b").or_else(|| clean.strip_prefix("0B")) {
        usize::from_str_radix(bin, 2).ok()
    } else if let Some(oct) = clean.strip_prefix("0o").or_else(|| clean.strip_prefix("0O")) {
        usize::from_str_radix(oct, 8).ok()
    } else {
        clean.parse::<usize>().ok()
    }
}

pub(crate) fn clean_type_text(raw: &str) -> String {
    let stripped = strip_comments(raw);
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = false;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim().to_owned()
}

fn strip_comments(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'`' | b'\'' => {
                let next = skip_string_or_rune(bytes, i);
                out.push_str(&raw[i..next]);
                i = next;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i = advance_to_eol(bytes, i + 2);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                out.push(' ');
                i = skip_block_comment(bytes, i + 2);
            }
            _ => {
                let ch = raw[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

fn compute_line_starts(source: &str) -> Vec<usize> {
    let mut starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            starts.push(idx + 1);
        }
    }
    starts
}

pub(crate) fn offset_to_line(line_starts: &[usize], offset: usize) -> u32 {
    match line_starts.binary_search(&offset) {
        Ok(idx) => idx as u32,
        Err(idx) => idx.saturating_sub(1) as u32,
    }
}

fn starts_with_keyword(bytes: &[u8], i: usize, kw: &[u8]) -> bool {
    if i + kw.len() > bytes.len() {
        return false;
    }
    if &bytes[i..i + kw.len()] != kw {
        return false;
    }
    if i > 0 && is_ident_cont(bytes[i - 1]) {
        return false;
    }
    if i + kw.len() < bytes.len() && is_ident_cont(bytes[i + kw.len()]) {
        return false;
    }
    true
}

fn skip_ws_and_comments(bytes: &[u8], i: usize) -> usize {
    skip_ws_and_comments_bounded(bytes, i, bytes.len())
}

fn skip_ws_and_comments_bounded(bytes: &[u8], mut i: usize, limit: usize) -> usize {
    while i < limit {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i = advance_to_eol(bytes, i + 2).min(limit);
        } else if i + 1 < limit && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i = skip_block_comment(bytes, i + 2).min(limit);
        } else {
            break;
        }
    }
    i
}

fn skip_ws_inline(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    i
}

fn skip_ws_any(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn advance_to_eol(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn advance_to_eol_or_semi(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b';' {
        if matches!(bytes[i], b'"' | b'`' | b'\'') {
            i = skip_string_or_rune(bytes, i);
        } else {
            i += 1;
        }
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    while i + 1 < bytes.len() {
        if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            return i + 2;
        }
        i += 1;
    }
    bytes.len()
}

pub(crate) fn skip_closed_string_or_rune(bytes: &[u8], start: usize) -> Option<usize> {
    let quote = bytes[start];
    let mut i = start + 1;
    if quote == b'`' {
        while i < bytes.len() {
            if bytes[i] == b'`' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return Some(i + 1);
        }
        if bytes[i] == b'\n' {
            return None;
        }
        i += 1;
    }
    None
}

fn skip_string_or_rune(bytes: &[u8], start: usize) -> usize {
    if let Some(end) = skip_closed_string_or_rune(bytes, start) {
        return end;
    }
    let quote = bytes[start];
    let mut i = start + 1;
    if quote != b'`' {
        while i < bytes.len() {
            if bytes[i] == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            }
            if bytes[i] == b'\n' {
                return i;
            }
            i += 1;
        }
    }
    bytes.len()
}

fn skip_balanced_checked(bytes: &[u8], start: usize, open: u8, close: u8) -> Option<usize> {
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'`' | b'\'' => {
                i = skip_string_or_rune(bytes, i);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i = advance_to_eol(bytes, i + 2);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i + 2);
            }
            b if b == open => {
                depth += 1;
                i += 1;
            }
            b if b == close => {
                depth -= 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (depth == 0).then_some(i)
}

fn skip_balanced(bytes: &[u8], start: usize, open: u8, close: u8) -> usize {
    skip_balanced_checked(bytes, start, open, close).unwrap_or(bytes.len())
}

fn scan_type_expr_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    let mut brace = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'`' | b'\'' => {
                i = skip_string_or_rune(bytes, i);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                if brace == 0 && paren == 0 && bracket == 0 {
                    return i;
                }
                i = advance_to_eol(bytes, i + 2);
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i = skip_block_comment(bytes, i + 2);
            }
            b'{' => {
                brace += 1;
                i += 1;
            }
            b'}' => {
                brace = brace.saturating_sub(1);
                i += 1;
            }
            b'(' => {
                paren += 1;
                i += 1;
            }
            b')' => {
                if paren == 0 && brace == 0 && bracket == 0 {
                    return i;
                }
                paren = paren.saturating_sub(1);
                i += 1;
            }
            b'[' => {
                bracket += 1;
                i += 1;
            }
            b']' => {
                bracket = bracket.saturating_sub(1);
                i += 1;
            }
            b'\n' | b';' if brace == 0 && paren == 0 && bracket == 0 => {
                return i;
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn read_ident(source: &str, start: usize) -> (&str, usize) {
    let bytes = source.as_bytes();
    if start >= bytes.len() || !is_ident_start(bytes[start]) {
        return ("", start);
    }
    let mut i = start + 1;
    while i < bytes.len() && is_ident_cont(bytes[i]) {
        i += 1;
    }
    (&source[start..i], i)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && is_ident_start(b[0]) && b[1..].iter().all(|&c| is_ident_cont(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_structs_aliases_interfaces_and_consts() {
        let src = r#"
package demo

const (
    bufSize = 1 << 4
    maxTag  = 0x20
)

type UserID = int64
type Reader interface { Read([]byte) (int, error) }

type (
    Header struct {
        Flags uint8 `json:"flags;a{b}"`
        Seq   uint64
    }
    Inline struct { a bool; b int64 }
)

type Generic[T any] struct {
    sync.Mutex
    a, b int32
    Meta struct {
        Code uint16
        ID   int64
    }
    Data [bufSize]byte
}
"#;
        let parsed = parse_go_file(src);
        assert_eq!(parsed.package_name.as_deref(), Some("demo"));
        assert_eq!(parsed.consts, vec![("bufSize".into(), 16), ("maxTag".into(), 32)]);
        assert_eq!(parsed.aliases, vec![("UserID".into(), "int64".into())]);
        assert_eq!(parsed.interfaces, vec!["Reader".to_string()]);
        assert_eq!(parsed.structs.len(), 3);

        let header = &parsed.structs[0];
        assert_eq!(header.name, "Header");
        assert_eq!(header.fields.len(), 2);
        assert_eq!(header.fields[0].tag.as_deref(), Some("`json:\"flags;a{b}\"`"));

        let inline = &parsed.structs[1];
        assert_eq!(inline.name, "Inline");
        assert!(inline.is_inline_single_line);
        assert_eq!(inline.fields.len(), 2);

        let generic = &parsed.structs[2];
        assert_eq!(generic.name, "Generic");
        assert_eq!(generic.fields.len(), 5);
        assert!(generic.fields[0].is_embedded);
        assert_eq!(generic.fields[0].type_name, "sync.Mutex");
        assert_eq!(generic.fields[1].name, "a");
        assert_eq!(generic.fields[2].name, "b");
        assert_eq!(generic.fields[1].shared_line_group, generic.fields[2].shared_line_group);
        assert!(generic.fields[3].type_name.starts_with("struct {"));
        assert_eq!(generic.fields[4].type_name, "[bufSize]byte");
    }
}
