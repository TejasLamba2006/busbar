//! Surgical YAML editing for the omp `models.yml`: only the `providers`
//! mapping's child blocks are replaced or removed; the rest of the file is
//! byte-identical.

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn is_blank_or_comment(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty() || trimmed.starts_with('#')
}

fn is_providers_key(line: &str) -> bool {
    line.starts_with("providers:")
}

/// Whether a provider line opens the entry `name`, spelled plain or in single or double quotes.
fn names_provider(line: &str, name: &str) -> bool {
    let line = line.trim_start();
    [format!("{name}:"), format!("\"{name}\":"), format!("'{name}':")]
        .iter()
        .any(|key| line.starts_with(key.as_str()))
}
pub(super) fn valid_document(text: &str) -> bool {
    let mut providers_seen = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = indent_of(line);
        if line.contains('\t') || !balanced_flow(trimmed) {
            return false;
        }
        if is_providers_key(line) {
            if providers_seen || indent != 0 {
                return false;
            }
            providers_seen = true;
            let rest = line["providers:".len()..].trim();
            if !rest.is_empty() && rest != "{}" && !rest.starts_with('#') {
                return false;
            }
        }
    }
    !text.trim().starts_with("[") && (!text.trim().contains("providers:") || providers_seen)
}

fn balanced_flow(text: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let mut stack = Vec::new();
    // Last character outside quotes, and last one that was not a space: a quote only opens a
    // scalar at a token start (`don't` is plain text), and ` #` starts a comment.
    let mut previous = ' ';
    let mut token = ':';
    for ch in text.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' && quote == Some('"') {
            escaped = true;
            continue;
        }
        if let Some(active) = quote {
            if ch == active {
                quote = None;
            }
            continue;
        }
        if ch == '#' && previous == ' ' {
            break;
        }
        let starts_token = matches!(token, ':' | '-' | ',' | '[' | '{');
        previous = ch;
        if ch != ' ' {
            token = ch;
        }
        match ch {
            '"' | '\'' if starts_token => quote = Some(ch),
            '[' | '{' => stack.push(ch),
            ']' if stack.pop() != Some('[') => return false,
            '}' if stack.pop() != Some('{') => return false,
            _ => (),
        }
    }
    quote.is_none() && stack.is_empty()
}

/// `(start, end)` line range of the block beginning at `from`: the key line and
/// every following line indented deeper than `indent` (blank/comment lines
/// inside the block stay with it unless they trail it).
fn block_end(lines: &[&str], from: usize, indent: usize) -> usize {
    let mut end = from + 1;
    let mut cursor = from + 1;
    while cursor < lines.len() {
        let line = lines[cursor];
        if is_blank_or_comment(line) {
            cursor += 1;
            continue;
        }
        if indent_of(line) <= indent {
            break;
        }
        cursor += 1;
        end = cursor;
    }
    end
}

fn join(lines: &[String]) -> String {
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Updates an existing root-level YAML scalar and preserves any inline comment.
pub(super) fn set_root_string(text: &str, key: &str, value: &str) -> Result<String, String> {
    let mut output = String::with_capacity(text.len());
    let mut found = false;
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        if indent_of(body) == 0
            && let Some(rest) = body.strip_prefix(key).and_then(|rest| rest.strip_prefix(':'))
        {
            if found {
                return Err(format!("duplicate YAML key: {key}"));
            }
            let comment = rest.char_indices().find_map(|(index, character)| {
                (character == '#'
                    && rest[..index]
                        .chars()
                        .last()
                        .is_some_and(char::is_whitespace))
                .then_some(index)
            });
            let suffix = comment.map_or("", |index| &rest[index..]);
            output.push_str(key);
            output.push_str(": ");
            output.push_str(&super::yaml_quote(value));
            if !suffix.is_empty() {
                output.push(' ');
                output.push_str(suffix.trim_start());
            }
            output.push_str(&line[body.len()..]);
            found = true;
        } else {
            output.push_str(line);
        }
    }
    found.then_some(output).ok_or_else(|| format!("missing YAML key: {key}"))
}

/// Sets `providers.<name>` to the YAML flow mapping `flow`.
pub(super) fn set_provider(text: &str, name: &str, flow: &str) -> Result<String, String> {
    let entry = format!("{name}: {flow}");
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return Ok(format!("providers:\n  {entry}\n"));
    }
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().position(|line| is_providers_key(line)) else {
        let mut out = text.to_owned();
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("providers:\n  {entry}\n"));
        return Ok(out);
    };
    let rest = lines[at]["providers:".len()..].trim();
    let owned: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    if !rest.is_empty() && !rest.starts_with('#') {
        if rest != "{}" {
            return Err("unsupported structure: providers is not a block mapping".into());
        }
        let mut next = owned;
        next.splice(at..=at, ["providers:".to_owned(), format!("  {entry}")]);
        return Ok(join(&next));
    }
    let end = block_end(&lines, at, 0);
    let child_indent = lines[at + 1..end]
        .iter()
        .find(|line| !is_blank_or_comment(line))
        .map_or(2, |line| indent_of(line));
    let pad = " ".repeat(child_indent);
    let mut next = owned;
    if let Some(found) = (at + 1..end)
        .find(|index| indent_of(lines[*index]) == child_indent && names_provider(lines[*index], name))
    {
        let child_end = block_end(&lines, found, child_indent).min(end);
        let replacement = format!("{pad}{entry}");
        if next[found..child_end] == [replacement.clone()] {
            return Ok(text.to_owned());
        }
        next.splice(found..child_end, [replacement]);
    } else {
        next.insert(end, format!("{pad}{entry}"));
    }
    Ok(join(&next))
}

/// Removes `providers.<name>`; a missing entry is already deleted.
pub(super) fn delete_provider(text: &str, name: &str) -> Result<String, String> {
    let lines: Vec<&str> = text.lines().collect();
    let Some(at) = lines.iter().position(|line| is_providers_key(line)) else {
        return Ok(text.to_owned());
    };
    let end = block_end(&lines, at, 0);
    let child_indent = lines[at + 1..end]
        .iter()
        .find(|line| !is_blank_or_comment(line))
        .map_or(2, |line| indent_of(line));
    let Some(found) = (at + 1..end)
        .find(|index| indent_of(lines[*index]) == child_indent && names_provider(lines[*index], name))
    else {
        return Ok(text.to_owned());
    };
    let child_end = block_end(&lines, found, child_indent).min(end);
    let next: Vec<String> = lines[..found]
        .iter()
        .chain(&lines[child_end..])
        .map(|line| (*line).to_owned())
        .collect();
    Ok(join(&next))
}

#[cfg(test)]
mod valid_document_tests {
    use super::valid_document;

    #[test]
    fn accepts_ordinary_documents() {
        assert!(valid_document(
            "providers:\n  a: {id: \"x\"}\ntheme: dark\n"
        ));
        assert!(valid_document(
            "# don't edit\nnote: it's fine # isn't it\nproviders: {}\n"
        ));
        assert!(valid_document("name: 'it''s'\nlist: ['a', \"b]\"]\n"));
    }

    #[test]
    fn refuses_broken_documents() {
        assert!(!valid_document("providers:\n  a: {id: \"x\"\n"));
        assert!(!valid_document("providers:\n  a: \"open\n"));
        assert!(!valid_document("providers: {}\nproviders: {}\n"));
        assert!(!valid_document("providers:\n\ta: 1\n"));
    }
}
