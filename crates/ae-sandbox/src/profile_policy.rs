//! Compile-time and test validator for Seatbelt profile policy files.

/// Validates a Seatbelt profile text against baseline hardening rules.
///
/// Requires `(version 1)` and `(deny default)`, forbids `(allow ipc-posix-shm...)`,
/// and requires every `(allow mach-lookup ...)` rule to filter strictly by one or
/// more exact `(global-name "...")` literals with no wildcards, prefixes, or regexes.
///
/// # Errors
/// Returns a diagnostic describing the first violated rule.
pub(crate) fn validate_seatbelt_profile(name: &str, content: &str) -> Result<(), String> {
    let code = strip_comments_and_collapse_ws(content);

    if !code.contains("(version 1)") {
        return Err(format!("{name}: missing `(version 1)`"));
    }
    if !code.contains("(deny default)") {
        return Err(format!("{name}: missing `(deny default)`"));
    }
    if code.contains("(allow ipc-posix-shm") {
        return Err(format!(
            "{name}: `(allow ipc-posix-shm...)` is forbidden; pass descriptors instead"
        ));
    }

    let mut rest = code.as_str();
    while let Some(idx) = rest.find("(allow mach-lookup") {
        let after_kw = &rest[idx + "(allow mach-lookup".len()..];
        let boundary_ok = after_kw
            .chars()
            .next()
            .is_some_and(|ch| ch == ')' || ch.is_whitespace());
        if !boundary_ok {
            rest = after_kw;
            continue;
        }
        let rule = extract_balanced_form(&rest[idx..])
            .ok_or_else(|| format!("{name}: unbalanced `(allow mach-lookup ...)` form"))?;
        validate_mach_lookup_rule(name, rule)?;
        rest = &rest[idx + rule.len()..];
    }

    Ok(())
}

/// Strips `;` line comments and normalizes whitespace outside double-quoted
/// literals so extra spaces or line breaks cannot bypass rule matching.
fn strip_comments_and_collapse_ws(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut pending_space = false;

    for line in content.lines() {
        for ch in line.chars() {
            if in_string {
                out.push(ch);
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == '"' {
                    in_string = false;
                }
                continue;
            }
            if ch == ';' {
                break;
            }
            if ch.is_whitespace() {
                if !out.is_empty() && !out.ends_with('(') {
                    pending_space = true;
                }
                continue;
            }
            if pending_space && ch != ')' {
                out.push(' ');
            }
            pending_space = false;
            if ch == '"' {
                in_string = true;
            }
            out.push(ch);
        }
        if !in_string && !out.is_empty() && !out.ends_with('(') {
            pending_space = true;
        }
    }

    out
}

fn extract_balanced_form(src: &str) -> Option<&str> {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, ch) in src.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '(' => depth += 1,
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&src[..=offset]);
                }
            }
            _ => {}
        }
    }
    None
}

fn validate_mach_lookup_rule(name: &str, rule: &str) -> Result<(), String> {
    let inner = rule
        .strip_prefix("(allow mach-lookup")
        .and_then(|s| s.strip_suffix(')'))
        .map(str::trim)
        .ok_or_else(|| format!("{name}: malformed mach-lookup rule `{rule}`"))?;
    if inner.is_empty() {
        return Err(format!(
            "{name}: unfiltered `(allow mach-lookup)` is forbidden"
        ));
    }
    if inner.contains("global-name-prefix") || inner.contains("global-name-regex") {
        return Err(format!(
            "{name}: wildcard mach-lookup filter is forbidden in `{rule}`"
        ));
    }
    let mut found_exact = false;
    let mut cursor = inner;
    while !cursor.is_empty() {
        let Some(form) = extract_balanced_form(cursor) else {
            return Err(format!("{name}: unexpected token in `{rule}`"));
        };
        let body = form
            .strip_prefix("(global-name")
            .and_then(|s| s.strip_suffix(')'))
            .map(str::trim)
            .ok_or_else(|| {
                format!(
                    "{name}: only exact `(global-name \"...\")` filters are permitted in `{rule}`"
                )
            })?;
        let Some(quoted) = body.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            return Err(format!("{name}: non-literal global-name filter `{form}`"));
        };
        if quoted.is_empty() || quoted.contains('*') || quoted.contains('"') {
            return Err(format!("{name}: invalid global-name literal `{form}`"));
        }
        found_exact = true;
        cursor = cursor[form.len()..].trim_start();
    }
    if !found_exact {
        return Err(format!(
            "{name}: unfiltered `(allow mach-lookup)` is forbidden"
        ));
    }
    Ok(())
}
