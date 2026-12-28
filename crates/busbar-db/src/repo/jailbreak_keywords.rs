use super::misc::JailbreakKeyword;
use std::collections::HashMap;
use std::fmt;
use std::sync::{LazyLock, RwLock};

const PARTIAL: &str = "partial";
const REGEX: &str = "regex";
const DELIMITERS: &str = "/-_:. ";

#[derive(Clone, Debug)]
pub struct KeywordRule {
    pub preset_id: String,
    pub text: String,
    mode: String,
    regex: Option<regex::Regex>,
}

impl KeywordRule {
    pub fn new(preset_id: &str, keyword: &JailbreakKeyword) -> Result<Self, regex::Error> {
        let regex = (keyword.mode == REGEX)
            .then(|| {
                regex::RegexBuilder::new(&keyword.text)
                    .case_insensitive(true)
                    .build()
            })
            .transpose()?;
        Ok(Self {
            preset_id: preset_id.to_owned(),
            text: keyword.text.clone(),
            mode: keyword.mode.clone(),
            regex,
        })
    }

    pub fn matches(&self, id: &str) -> bool {
        if id.is_empty() || self.text.is_empty() {
            return false;
        }
        match self.mode.as_str() {
            PARTIAL => id.to_lowercase().contains(&self.text),
            REGEX => self.regex.as_ref().is_some_and(|re| re.is_match(id)),
            _ => word_matches(id, &self.text),
        }
    }
}

pub fn word_matches(id: &str, keyword: &str) -> bool {
    let id = id.to_lowercase();
    let keyword = keyword.to_lowercase();
    let mut from = 0;
    while from <= id.len().saturating_sub(keyword.len()) {
        let Some(offset) = id[from..].find(&keyword) else {
            return false;
        };
        let start = from + offset;
        let end = start + keyword.len();
        if (start == 0 || is_delimiter(id.as_bytes()[start - 1]))
            && (end == id.len() || is_delimiter(id.as_bytes()[end]))
        {
            return true;
        }
        from = start + 1;
    }
    false
}

fn is_delimiter(byte: u8) -> bool {
    DELIMITERS.as_bytes().contains(&byte)
}

static ALIAS_BINDING: LazyLock<RwLock<HashMap<String, String>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

pub fn canonical_binding_id(id: &str) -> String {
    let Some((prefix, rest)) = id.split_once('/') else {
        return id.to_owned();
    };
    if rest.is_empty() {
        return id.to_owned();
    }
    if let Some(canonical) = ALIAS_BINDING
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(prefix)
    {
        return format!("{canonical}/{rest}");
    }
    let canonical = busbar_providers::registry::resolve_alias(prefix);
    if canonical == prefix {
        id.to_owned()
    } else {
        format!("{canonical}/{rest}")
    }
}

pub fn register_provider_alias(alias: &str, canonical: &str) {
    ALIAS_BINDING
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(alias.to_owned(), canonical.to_owned());
}

impl fmt::Display for KeywordRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.preset_id, self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_boundaries_are_case_insensitive() {
        assert!(word_matches("providerx/DeepSeek-4-pro", "deepseek"));
        assert!(word_matches("deepseek-v4", "deepseek"));
        assert!(!word_matches("deepseekia", "deepseek"));
        assert!(!word_matches("provider/deepseeker", "deepseek"));
        assert!(word_matches("openai/gpt-4o", "gpt-4o"));
    }

    #[test]
    fn modes_match_and_regex_is_compiled_once() {
        let word = KeywordRule::new(
            "p",
            &JailbreakKeyword {
                text: "DeepSeek".into(),
                mode: String::new(),
            },
        )
        .expect("word");
        let partial = KeywordRule::new(
            "p",
            &JailbreakKeyword {
                text: "seek".into(),
                mode: PARTIAL.into(),
            },
        )
        .expect("partial");
        let regex = KeywordRule::new(
            "p",
            &JailbreakKeyword {
                text: "gpt-[0-9]+".into(),
                mode: REGEX.into(),
            },
        )
        .expect("regex");
        assert!(word.matches("provider/deepseek-v4"));
        assert!(partial.matches("provider/deepseekia"));
        assert!(regex.matches("openai/gpt-4o"));
        assert!(
            KeywordRule::new(
                "p",
                &JailbreakKeyword {
                    text: "[".into(),
                    mode: REGEX.into()
                }
            )
            .is_err()
        );
    }
}
