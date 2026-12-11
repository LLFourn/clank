//! What an OpenCode launch's config does to clank's plugin. OpenCode 2.1.4
//! unloads a location's services, plugins included, after
//! `experimental.location_idle_timeout` without session activity (default
//! "60 minutes"). clank's parked wait and its recovery helper are children
//! of the plugin, not sessions or background jobs, so they do not keep the
//! location loaded: an idle agent would go deaf. Every composed OpenCode
//! environment therefore carries the timeout as `false` through
//! `OPENCODE_CONFIG_CONTENT`, which OpenCode loads after every config file
//! (docs/harness-support.toml, OpenCode's `stop` entry).

use std::collections::BTreeMap;

use serde_json::Value;

pub(crate) const CONFIG_CONTENT: &str = "OPENCODE_CONFIG_CONTENT";
const EXPERIMENTAL: &str = "experimental";
const IDLE_TIMEOUT: &str = "location_idle_timeout";
const DEFAULT_TIMEOUT: &str = "60 minutes";

/// The `OPENCODE_CONFIG_CONTENT` a launch from this process would inherit
/// when its profile sets none.
pub(super) fn inherited_config_content() -> Option<String> {
    std::env::var(CONFIG_CONTENT).ok()
}

/// Disable OpenCode's idle unload in `env`, the profile's environment over
/// the tool defaults. The config content is the profile's, else the
/// inherited one, else empty; the launch replaces whatever it inherited, so
/// inherited content is merged in rather than dropped. A timeout the
/// content already sets is kept, and content that is not a JSON object, or
/// whose `experimental` is not one, is carried unchanged.
pub(super) fn keep_location_loaded(env: &mut BTreeMap<String, String>, inherited: Option<String>) {
    let content = env
        .get(CONFIG_CONTENT)
        .cloned()
        .or(inherited)
        .unwrap_or_else(|| "{}".into());
    let merged = with_unload_disabled(&content).unwrap_or(content);
    env.insert(CONFIG_CONTENT.into(), merged);
}

fn with_unload_disabled(content: &str) -> Option<String> {
    let mut root: Value = serde_json::from_str(content).ok()?;
    let experimental = root
        .as_object_mut()?
        .entry(EXPERIMENTAL)
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()?;
    if experimental.contains_key(IDLE_TIMEOUT) {
        return None;
    }
    experimental.insert(IDLE_TIMEOUT.into(), Value::Bool(false));
    Some(root.to_string())
}

/// Whether an OpenCode run under a composed environment unloads an idle
/// location, as far as that environment says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdleUnload {
    Disabled,
    /// The content does not set it, so OpenCode's config files decide.
    Unset,
    /// After this long, as the content spells it.
    After(String),
    /// The content cannot be read for it; config files decide.
    Unknown(String),
}

pub(crate) fn idle_unload(env: &BTreeMap<String, String>) -> IdleUnload {
    let Some(content) = env.get(CONFIG_CONTENT) else {
        return IdleUnload::Unset;
    };
    let Ok(root) = serde_json::from_str::<Value>(content) else {
        return IdleUnload::Unknown(format!("{CONFIG_CONTENT} is not JSON clank can read"));
    };
    let Some(root) = root.as_object() else {
        return IdleUnload::Unknown(format!("{CONFIG_CONTENT} is not a JSON object"));
    };
    let experimental = match root.get(EXPERIMENTAL) {
        None => return IdleUnload::Unset,
        Some(Value::Object(e)) => e,
        Some(_) => {
            return IdleUnload::Unknown(format!(
                "{CONFIG_CONTENT}'s `{EXPERIMENTAL}` is not a JSON object"
            ));
        }
    };
    match experimental.get(IDLE_TIMEOUT) {
        None => IdleUnload::Unset,
        Some(Value::Bool(false)) => IdleUnload::Disabled,
        Some(Value::String(s)) => IdleUnload::After(s.clone()),
        Some(Value::Number(n)) => IdleUnload::After(n.to_string()),
        Some(other) => IdleUnload::Unknown(format!(
            "{CONFIG_CONTENT} sets `{EXPERIMENTAL}.{IDLE_TIMEOUT}` to {other}, which OpenCode \
             does not take"
        )),
    }
}

/// What a launch under `env`, selecting OpenCode's server with `server`
/// (the profile's `--standalone` or `--server <url>`), does about the idle
/// unload. It describes the launch, not a server already running.
pub(crate) fn describe(env: &BTreeMap<String, String>, server: &[String]) -> (IdleUnload, String) {
    let unload = idle_unload(env);
    let setting = match &unload {
        IdleUnload::Disabled => format!(
            "this launch sets `{EXPERIMENTAL}.{IDLE_TIMEOUT}` to false, so OpenCode does not \
             unload clank's plugin from an idle location"
        ),
        IdleUnload::Unset => format!(
            "this launch does not set `{EXPERIMENTAL}.{IDLE_TIMEOUT}`, so OpenCode's own config \
             decides; by default OpenCode unloads clank's plugin, and the agent's wait with it, \
             after {DEFAULT_TIMEOUT} without session activity"
        ),
        IdleUnload::After(after) => format!(
            "this launch sets `{EXPERIMENTAL}.{IDLE_TIMEOUT}` to {after}: after that long \
             without session activity OpenCode unloads clank's plugin, and the agent's wait \
             with it"
        ),
        IdleUnload::Unknown(why) => format!(
            "{why}, so clank leaves it as it is and cannot tell whether OpenCode unloads clank's \
             plugin from an idle location (it does after {DEFAULT_TIMEOUT} unless a config \
             disables it)"
        ),
    };
    let reach = if server.iter().any(|a| a == "--standalone") {
        "; its private server takes this launch's environment".to_string()
    } else if let Some(url) = server_url(server) {
        format!(
            "; but the server at {url} was started elsewhere and keeps the setting it was \
             started with"
        )
    } else {
        "; OpenCode's shared service takes it only when this launch starts the service: one \
         already running keeps the setting of whatever started it"
            .to_string()
    };
    (unload, setting + &reach)
}

fn server_url(server: &[String]) -> Option<&str> {
    let mut it = server.iter();
    while let Some(arg) = it.next() {
        if let Some(url) = arg.strip_prefix("--server=") {
            return Some(url);
        }
        if arg == "--server" {
            return it.next().map(String::as_str);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(profile: Option<&str>, inherited: Option<&str>) -> Value {
        let mut env = BTreeMap::new();
        if let Some(p) = profile {
            env.insert(CONFIG_CONTENT.to_string(), p.to_string());
        }
        keep_location_loaded(&mut env, inherited.map(str::to_string));
        serde_json::from_str(&env[CONFIG_CONTENT]).unwrap()
    }

    fn carried(profile: Option<&str>, inherited: Option<&str>) -> String {
        let mut env = BTreeMap::new();
        if let Some(p) = profile {
            env.insert(CONFIG_CONTENT.to_string(), p.to_string());
        }
        keep_location_loaded(&mut env, inherited.map(str::to_string));
        env[CONFIG_CONTENT].clone()
    }

    #[test]
    fn no_content_anywhere_gets_the_unload_disabled() {
        assert_eq!(
            merged(None, None),
            serde_json::json!({"experimental": {"location_idle_timeout": false}})
        );
    }

    #[test]
    fn the_profiles_keys_and_its_other_experimental_keys_are_kept() {
        assert_eq!(
            merged(
                Some(r#"{"model":"m/k","experimental":{"background_compaction":true}}"#),
                None
            ),
            serde_json::json!({
                "model": "m/k",
                "experimental": {"background_compaction": true, "location_idle_timeout": false}
            })
        );
    }

    #[test]
    fn an_inherited_content_is_merged_when_the_profile_sets_none() {
        assert_eq!(
            merged(None, Some(r#"{"model":"inherited/m"}"#)),
            serde_json::json!({
                "model": "inherited/m",
                "experimental": {"location_idle_timeout": false}
            })
        );
    }

    #[test]
    fn the_profiles_content_replaces_an_inherited_one() {
        assert_eq!(
            merged(
                Some(r#"{"model":"p/m"}"#),
                Some(r#"{"model":"inherited/m"}"#)
            ),
            serde_json::json!({"model": "p/m", "experimental": {"location_idle_timeout": false}})
        );
    }

    #[test]
    fn a_timeout_the_content_sets_is_its_own_choice() {
        for set in [
            r#"{"experimental":{"location_idle_timeout":"30 minutes"}}"#,
            r#"{"experimental":{"location_idle_timeout":false}}"#,
        ] {
            assert_eq!(carried(Some(set), None), set);
            assert_eq!(carried(None, Some(set)), set);
        }
    }

    #[test]
    fn content_that_is_not_an_object_is_carried_unchanged() {
        for odd in [
            "not json",
            "[1]",
            "\"x\"",
            "",
            r#"{"experimental":"on"}"#,
            r#"{"experimental":[]}"#,
        ] {
            assert_eq!(carried(Some(odd), None), odd, "{odd:?}");
            assert_eq!(carried(None, Some(odd)), odd, "{odd:?}");
        }
    }

    fn unload(content: Option<&str>) -> IdleUnload {
        idle_unload(
            &content
                .map(|c| BTreeMap::from([(CONFIG_CONTENT.to_string(), c.to_string())]))
                .unwrap_or_default(),
        )
    }

    #[test]
    fn the_unload_is_read_from_the_composed_content() {
        assert_eq!(
            unload(Some(r#"{"experimental":{"location_idle_timeout":false}}"#)),
            IdleUnload::Disabled
        );
        assert_eq!(
            unload(Some(
                r#"{"experimental":{"location_idle_timeout":"30 minutes"}}"#
            )),
            IdleUnload::After("30 minutes".into())
        );
        assert_eq!(
            unload(Some(r#"{"experimental":{"location_idle_timeout":5000}}"#)),
            IdleUnload::After("5000".into())
        );
        for default in [None, Some("{}"), Some(r#"{"experimental":{}}"#)] {
            assert_eq!(unload(default), IdleUnload::Unset, "{default:?}");
        }
        for odd in [
            "not json",
            "[1]",
            r#"{"experimental":"on"}"#,
            r#"{"experimental":{"location_idle_timeout":true}}"#,
        ] {
            assert!(
                matches!(unload(Some(odd)), IdleUnload::Unknown(_)),
                "{odd:?}"
            );
        }
    }

    #[test]
    fn the_description_names_which_server_takes_the_setting() {
        let env = BTreeMap::from([(
            CONFIG_CONTENT.to_string(),
            r#"{"experimental":{"location_idle_timeout":false}}"#.to_string(),
        )]);
        let says = |server: &[&str]| {
            let server: Vec<String> = server.iter().map(|s| s.to_string()).collect();
            describe(&env, &server).1
        };
        assert!(says(&["--standalone"]).contains("private server takes"));
        assert!(says(&["--server", "http://h:1"]).contains("server at http://h:1"));
        assert!(says(&["--server=http://h:2"]).contains("server at http://h:2"));
        assert!(says(&[]).contains("one already running keeps"));
    }
}
