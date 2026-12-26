use crate::caps::{self, Capabilities};
use crate::models;
use std::collections::BTreeMap;
use std::sync::{LazyLock, RwLock};

static CUSTOM_CAPS: LazyLock<RwLock<BTreeMap<(String, String), Capabilities>>> =
    LazyLock::new(|| RwLock::new(BTreeMap::new()));

fn static_catalog_owns_model(provider: &str, model: &str) -> bool {
    let Some(ids) = models::provider_models_for(provider) else {
        return false;
    };
    ids.iter()
        .any(|id| id == model || model.rsplit_once('/').is_some_and(|(_, tail)| tail == id))
}

/// Stores custom capability data only for models outside provider static catalogs.
pub fn set_custom_model_caps(provider: &str, model: &str, value: Capabilities) {
    if static_catalog_owns_model(provider, model) {
        return;
    }
    let Ok(mut rows) = CUSTOM_CAPS.write() else {
        return;
    };
    rows.insert((provider.to_owned(), model.to_owned()), value.clone());
    if let Some((_, base)) = model.rsplit_once('/') {
        rows.insert((provider.to_owned(), base.to_owned()), value);
    }
}

fn declared_caps(
    flags: &BTreeMap<String, bool>,
    context_window: i64,
    max_output: i64,
    dashboard: bool,
) -> Capabilities {
    let on = |name: &str| flags.get(name).copied().unwrap_or(false);
    let mut caps = Capabilities {
        vision: on("vision"),
        reasoning: on("reasoning"),
        search: on("search"),
        tools: on("tools"),
        image_output: on("image") || on("imageOutput"),
        audio_input: on("audio") || on("audioInput"),
        video_input: on("videoInput"),
        audio_output: on("audioOutput"),
        video_output: on("videoOutput"),
        context_window: u32::try_from(context_window).unwrap_or(0),
        max_output: u32::try_from(max_output).unwrap_or(0),
        ..Capabilities::default()
    };
    if dashboard {
        caps.jailbreak = on("jailbreak") || on("uncensored") || on("unrestricted");
        caps.pdf = on("pdf");
    }
    caps
}

/// Go `registerCustomModelCaps`: `/v1/models` publishes a custom row's saved flags and limits under
/// the public prefix, and under the provider id when that differs.
pub fn register_custom_model_caps(
    prefix: &str,
    provider_id: &str,
    model: &str,
    flags: Option<&BTreeMap<String, bool>>,
    context_window: i64,
    max_output: i64,
) {
    let flags = flags.filter(|flags| !flags.is_empty());
    if flags.is_none() && context_window == 0 && max_output == 0 {
        return;
    }
    let caps = declared_caps(
        flags.unwrap_or(&BTreeMap::new()),
        context_window,
        max_output,
        false,
    );
    set_custom_model_caps(prefix, model, caps.clone());
    if prefix != provider_id {
        set_custom_model_caps(provider_id, model, caps);
    }
}

/// Go dashboard `publishCustomModelCaps`: `/api/models/caps` publishes a custom row under its
/// stored provider alias, including the jailbreak and pdf flags.
pub fn publish_custom_model_caps(
    alias: &str,
    model: &str,
    flags: Option<&BTreeMap<String, bool>>,
    context_window: i64,
    max_output: i64,
) {
    let caps = declared_caps(
        flags.unwrap_or(&BTreeMap::new()),
        context_window,
        max_output,
        true,
    );
    set_custom_model_caps(alias, model, caps);
}

/// Returns custom capabilities stored for an exact or provider-qualified model ID.
pub fn get_custom_model_caps(provider: &str, model: &str) -> Option<Capabilities> {
    let rows = CUSTOM_CAPS.read().ok()?;
    rows.get(&(provider.to_owned(), model.to_owned()))
        .or_else(|| {
            model
                .rsplit_once('/')
                .and_then(|(_, base)| rows.get(&(provider.to_owned(), base.to_owned())))
        })
        .cloned()
}

/// Clears process-local custom capability rows.
pub fn clear_custom_model_caps() {
    if let Ok(mut rows) = CUSTOM_CAPS.write() {
        rows.clear();
    }
}

/// Returns resolved capabilities with a stored custom row applied when available.
pub fn get_capabilities_for_model(provider: &str, model: &str) -> Capabilities {
    get_custom_model_caps(provider, model)
        .unwrap_or_else(|| caps::get_capabilities_for_model(provider, model))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_audio_and_video_flags_reach_the_capabilities() {
        let flags = ["audioInput", "videoInput", "audioOutput", "videoOutput"]
            .map(|name| (name.to_owned(), true))
            .into();
        register_custom_model_caps("media-flags", "media-flags", "m1", Some(&flags), 0, 0);
        let caps = get_custom_model_caps("media-flags", "m1").expect("stored");
        assert!(caps.audio_input && caps.video_input && caps.audio_output && caps.video_output);
    }
}
