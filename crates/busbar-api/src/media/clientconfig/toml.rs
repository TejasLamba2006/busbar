//! Format-preserving TOML editing on top of `toml_edit`.

use toml_edit::{DocumentMut, Item, Table, Value, value};

fn walk<'a>(doc: &'a mut DocumentMut, path: &[String]) -> Option<&'a mut Table> {
    let mut table = doc.as_table_mut();
    for key in path {
        table = table.get_mut(key)?.as_table_mut()?;
    }
    Some(table)
}

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>()
        .map_err(|error| format!("config parse failure: {error}"))
}

/// A JSON scalar literal as a TOML value (integers and booleans only: the
/// adapters write nothing else through `ValueJSON` into TOML).
fn json_value(raw: &str) -> Result<Value, String> {
    match serde_json::from_str::<serde_json::Value>(raw) {
        Ok(serde_json::Value::Number(number)) => number
            .as_i64()
            .map(Value::from)
            .ok_or_else(|| format!("unsupported number {raw}")),
        Ok(serde_json::Value::Bool(flag)) => Ok(Value::from(flag)),
        Ok(serde_json::Value::String(text)) => Ok(Value::from(text)),
        _ => Err(format!("unsupported structure: {raw}")),
    }
}

fn set_value(text: &str, path: &[String], new: Value) -> Result<String, String> {
    let mut doc = parse(text)?;
    let (key, parents) = path.split_last().ok_or("empty key path")?;
    let mut table = doc.as_table_mut();
    for parent in parents {
        let entry = table.entry(parent).or_insert_with(|| {
            let mut created = Table::new();
            created.set_implicit(true);
            Item::Table(created)
        });
        table = entry
            .as_table_mut()
            .ok_or_else(|| format!("{parent}: not a table"))?;
    }
    let old = table.get(key);
    if old
        .and_then(Item::as_value)
        .is_some_and(|current| current.to_string().trim() == new.to_string().trim())
    {
        return Ok(text.to_owned());
    }
    if old
        .and_then(Item::as_value)
        .is_some_and(|current| current.as_array().is_some() || current.as_inline_table().is_some())
    {
        return Err(format!("{key}: unsupported TOML container value"));
    }
    let mut replacement = value(new);
    if let (Some(original), Some(replacement)) =
        (old.and_then(Item::as_value), replacement.as_value_mut())
    {
        *replacement.decor_mut() = original.decor().clone();
    }
    // Assigning through the existing slot keeps the key's own decor (the comment line above it).
    match table.get_mut(key) {
        Some(slot) => *slot = replacement,
        None => {
            table.insert(key, replacement);
        }
    }
    Ok(doc.to_string())
}

pub(super) fn set_string(text: &str, path: &[String], new: &str) -> Result<String, String> {
    set_value(text, path, Value::from(new))
}

pub(super) fn set_json(text: &str, path: &[String], raw: &str) -> Result<String, String> {
    set_value(text, path, json_value(raw)?)
}

/// Removes the key or table at `path`; a missing path is already deleted.
pub(super) fn delete(text: &str, path: &[String]) -> Result<String, String> {
    let mut doc = parse(text)?;
    let Some((key, parents)) = path.split_last() else {
        return Ok(text.to_owned());
    };
    let Some(table) = walk(&mut doc, parents) else {
        return Ok(text.to_owned());
    };
    // The comment lines above a removed key stay in the file: they move to the next key.
    let comment = table
        .key(key)
        .and_then(|found| found.leaf_decor().prefix())
        .and_then(|prefix| prefix.as_str())
        .filter(|prefix| prefix.contains('#'))
        .map(str::to_owned);
    let next = comment.as_ref().and_then(|_| {
        let mut keys = table.iter().map(|(name, _)| name);
        keys.find(|name| *name == key)?;
        keys.next().map(str::to_owned)
    });
    if table.remove(key).is_none() {
        return Ok(text.to_owned());
    }
    if let (Some(comment), Some(next)) = (comment, next)
        && let Some(mut next_key) = table.key_mut(&next)
    {
        let existing = next_key
            .leaf_decor()
            .prefix()
            .and_then(|prefix| prefix.as_str())
            .unwrap_or_default()
            .to_owned();
        next_key.leaf_decor_mut().set_prefix(format!("{comment}{existing}"));
    }
    Ok(doc.to_string())
}

/// The raw text of a scalar at `path`, quotes trimmed.
pub(super) fn string_at(text: &str, path: &[&str]) -> Option<String> {
    let doc = parse(text).ok()?;
    let mut item = doc.as_item();
    for key in path {
        item = item.get(key)?;
    }
    item.as_value().map(|found| {
        found
            .to_string()
            .trim()
            .trim_matches(['"', '\''])
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::set_string;
    use rand::{Rng, SeedableRng, rngs::StdRng};

    // go: internal/clientconfig/tomlp_gate_test.go::TestPatchTOMLNeverWritesDocumentStrictParserRejects
    #[test]
    fn toml_patch_outputs_always_parse_as_documents() {
        let mut rng = StdRng::seed_from_u64(7);
        let paths: &[&[&str]] = &[
            &["root0"], &["root1"],
            &["t", "k1"], &["t", "zz"],
            &["s0", "k2"], &["s0", "new"],
            &["a0", "b", "k3"], &["a0", "c", "k4"],
            &["zzz", "deep", "key"],
            &["k0"], &["k1"], &["k2"],
            &["s0", "k0"], &["t", "k0"],
        ];

        let mut patched = 0;
        for _ in 0..6000 {
            let Some(source) = random_valid_toml(&mut rng) else {
                continue;
            };
            let path = paths[rng.random_range(0..paths.len())]
                .iter()
                .map(|part| (*part).to_owned())
                .collect::<Vec<_>>();
            if let Ok(output) = set_string(&source, &path, "http://new/v1") {
                patched += 1;
                assert!(
                    output.parse::<toml_edit::DocumentMut>().is_ok(),
                    "accepted invalid TOML; source: {source:?}, key path {path:?}, output: {output:?}"
                );
            }
        }
        assert!(patched > 0, "no document was patched; generator broken");
    }

    fn random_valid_toml(rng: &mut StdRng) -> Option<String> {
        use std::fmt::Write as _;

        let mut source = String::new();
        if rng.random_bool(0.5) {
            writeln!(source, "root{} = \"r\"", rng.random_range(0..3)).unwrap();
        }
        let mut seen = std::collections::HashSet::new();
        for index in 0..rng.random_range(1..4) {
            let header = match rng.random_range(0..4) {
                0 => format!("[s{index}]"),
                1 => format!("[a{}.b]", rng.random_range(0..3)),
                2 => format!("[[arr{}]]", rng.random_range(0..2)),
                _ => "[t]".to_owned(),
            };
            if !header.starts_with("[[") && !seen.insert(header.clone()) {
                continue;
            }
            writeln!(source, "{header}").unwrap();
            for _ in 0..=rng.random_range(0..3) {
                if rng.random_range(0..4) == 0 {
                    writeln!(
                        source,
                        "k{}.sub = \"v{}\"",
                        rng.random_range(0..50),
                        rng.random_range(0..9)
                    )
                    .unwrap();
                } else {
                    writeln!(
                        source,
                        "k{} = \"v{}\"",
                        rng.random_range(0..50),
                        rng.random_range(0..9)
                    )
                    .unwrap();
                }
            }
        }
        source
            .parse::<toml_edit::DocumentMut>()
            .is_ok()
            .then_some(source)
    }
}
