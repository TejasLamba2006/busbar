use regex::Regex;

/// Compile a Go (RE2) pattern with RE2's ASCII-only `\b`, `\d`, `\s`, `\w`.
///
/// The Rust engine defaults to Unicode classes, so `\d` would match Arabic-Indic
/// digits and `\b` would treat accented letters as word characters; either lets
/// a detector disagree with the Go one on the same bytes.
pub fn go_regex(pattern: &str) -> Result<Regex, regex::Error> {
    let mut out = String::with_capacity(pattern.len() + 16);
    let mut in_class = false;
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let Some(n) = chars.next() else {
                    out.push('\\');
                    break;
                };
                match (n, in_class) {
                    ('d', false) => out.push_str("[0-9]"),
                    ('d', true) => out.push_str("0-9"),
                    ('s', false) => out.push_str("[\\t\\n\\x0C\\r ]"),
                    ('s', true) => out.push_str("\\t\\n\\x0C\\r "),
                    ('w', false) => out.push_str("[0-9A-Za-z_]"),
                    ('w', true) => out.push_str("0-9A-Za-z_"),
                    ('b', false) => out.push_str("(?-u:\\b)"),
                    _ => {
                        out.push('\\');
                        out.push(n);
                    }
                }
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                // A leading `^` and a literal `]` right after it belong to the class.
                let rest = chars.as_str();
                if let Some(r) = rest.strip_prefix('^') {
                    out.push('^');
                    chars = r.chars();
                }
                if chars.as_str().starts_with(']') {
                    out.push_str("\\]");
                    chars.next();
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    Regex::new(&out)
}

/// Compile a built-in pattern; a typo here is a programming error caught by the
/// detector tests, so it falls back to a never-matching regex instead of panicking.
pub fn builtin(pattern: &str) -> Regex {
    go_regex(pattern).unwrap_or_else(|_| never())
}

/// A regex that matches nothing.
pub fn never() -> Regex {
    Regex::new(r"\b\B").unwrap_or_else(|_| unreachable!("static never-match regex"))
}
