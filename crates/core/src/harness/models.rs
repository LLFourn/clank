//! A harness's model and reasoning effort: how a launch pins them, which
//! raw launch arguments already choose them, and which line of the
//! session's own record says what model a turn ran on.
//!
//! A pin is configured intent. What a session's record says is an
//! observation of the past: the model its latest recorded turn ran on,
//! which an interactive switch since may have left behind. Neither stands
//! in for the other; an absent pin leaves the harness's own defaults.

/// What a harness offers for a model and an effort. Each part is a launch
/// claim in `docs/harness-support.toml`, by [`Models::claims`].
#[derive(Debug)]
pub struct Models {
    /// `None`: the harness takes no model at launch.
    pub model: Option<Setting>,
    /// `None`: the harness takes no reasoning effort at launch.
    pub effort: Option<Setting>,
    /// `None`: no record clank reads names the model.
    pub record: Option<Record>,
}

/// One launch setting.
#[derive(Debug)]
pub struct Setting {
    pub carrier: Carrier,
    /// Every spelling of the setting a raw launch argument may use.
    pub spellings: &'static [Spelling],
    /// The values the harness lists; empty where it lists none, and then
    /// any value is passed on for the harness to judge.
    pub values: &'static [&'static str],
}

/// How a pin is passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    /// `<flag> <value>`.
    Flag(&'static str),
    /// `<flag> <key>="<value>"`, an override of the harness's config key.
    Config {
        flag: &'static str,
        key: &'static str,
    },
}

/// A raw launch argument that chooses a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spelling {
    /// The flag alone, `<flag>=<value>`, and for a one-letter flag the
    /// value attached (`-mvalue`).
    Flag(&'static str),
    /// An override of `key` behind any of `flags`, as the next argument or
    /// attached.
    Config {
        flags: &'static [&'static str],
        key: &'static str,
    },
}

/// Where a session's record names its model.
#[derive(Debug)]
pub struct Record {
    /// The record and its line, as `docs/harness-support.toml` claims it.
    pub claim: &'static str,
    /// What one line of the record says, `None` for a line that says no
    /// model.
    pub read: fn(&str) -> Option<Evidence>,
}

/// What one record line says of the model a turn ran on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evidence {
    pub model: String,
    pub effort: Option<String>,
    /// When the line was written, as the record dates it.
    pub at: Option<String>,
    /// The session the line names, where it names one.
    pub session: Option<String>,
}

/// The pin a launch asks for. Either part absent leaves the harness's
/// own default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pin<'a> {
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
}

/// Why a pin cannot be launched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The harness has no launch setting for it.
    Unsupported { harness: &'static str, what: What },
    /// A value the harness does not list, or one no argv can carry.
    Value {
        harness: &'static str,
        what: What,
        value: String,
        allowed: &'static [&'static str],
    },
    /// A raw launch argument already chooses it.
    Raw {
        harness: &'static str,
        what: What,
        arg: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    Model,
    Effort,
}

impl What {
    pub fn as_str(self) -> &'static str {
        match self {
            What::Model => "model",
            What::Effort => "effort",
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Unsupported { harness, what } => write!(
                f,
                "{harness} takes no {} at launch; set it in {harness}'s own config instead",
                what.as_str()
            ),
            Refusal::Value {
                harness,
                what,
                value,
                allowed,
            } if !allowed.is_empty() => write!(
                f,
                "{harness} has no {} `{value}`; it takes one of: {}",
                what.as_str(),
                allowed.join(", ")
            ),
            Refusal::Value { what, value, .. } => write!(
                f,
                "`{value}` is not a {} a launch can pass: it is empty, starts with `-`, or \
                 holds a space, a quote or a backslash",
                what.as_str()
            ),
            Refusal::Raw { harness, what, arg } => write!(
                f,
                "the launch's own arguments already choose {harness}'s {} (`{arg}`); \
                 pin it with one or the other, not both",
                what.as_str()
            ),
        }
    }
}

impl Models {
    /// The arguments that pin `pin`, refused before anything is passed when
    /// the harness has no setting for a part, does not list its value, or
    /// `raw` (the launch's own arguments) already chooses it.
    pub fn args(
        &self,
        harness: &'static str,
        pin: Pin<'_>,
        raw: &[String],
    ) -> Result<Vec<String>, Refusal> {
        let mut out = Vec::new();
        for (what, value, setting) in [
            (What::Model, pin.model, &self.model),
            (What::Effort, pin.effort, &self.effort),
        ] {
            let Some(value) = value else { continue };
            let Some(setting) = setting else {
                return Err(Refusal::Unsupported { harness, what });
            };
            if !passable(value) || (!setting.values.is_empty() && !setting.values.contains(&value))
            {
                return Err(Refusal::Value {
                    harness,
                    what,
                    value: value.to_string(),
                    allowed: setting.values,
                });
            }
            if let Some(arg) = setting.chosen_in(raw) {
                return Err(Refusal::Raw { harness, what, arg });
            }
            match setting.carrier {
                Carrier::Flag(flag) => out.extend([flag.to_string(), value.to_string()]),
                Carrier::Config { flag, key } => {
                    out.extend([flag.to_string(), format!("{key}=\"{value}\"")])
                }
            }
        }
        Ok(out)
    }

    /// The launch claims `docs/harness-support.toml` holds for this
    /// harness, as (capability, value).
    pub fn claims(&self) -> [(&'static str, String); 3] {
        let setting = |s: &Option<Setting>| {
            s.as_ref()
                .map_or_else(|| "unsupported".to_string(), |s| s.carrier.claim())
        };
        [
            ("model_pin", setting(&self.model)),
            ("effort_pin", setting(&self.effort)),
            (
                "model_record",
                self.record.as_ref().map_or("none", |r| r.claim).to_string(),
            ),
        ]
    }
}

impl Carrier {
    fn claim(self) -> String {
        match self {
            Carrier::Flag(flag) => flag.to_string(),
            Carrier::Config { flag, key } => format!("{flag} {key}"),
        }
    }
}

impl Setting {
    /// The first raw argument that chooses this setting.
    fn chosen_in(&self, raw: &[String]) -> Option<String> {
        raw.iter().enumerate().find_map(|(i, arg)| {
            self.spellings
                .iter()
                .any(|s| s.chooses(arg, raw.get(i + 1).map(String::as_str)))
                .then(|| arg.clone())
        })
    }
}

impl Spelling {
    fn chooses(self, arg: &str, next: Option<&str>) -> bool {
        match self {
            Spelling::Flag(flag) => {
                arg == flag
                    || arg
                        .strip_prefix(flag)
                        .is_some_and(|rest| rest.starts_with('=') || one_letter(flag))
            }
            Spelling::Config { flags, key } => flags.iter().any(|flag| {
                let value = if arg == *flag {
                    next
                } else {
                    arg.strip_prefix(flag)
                        .map(|rest| rest.strip_prefix('=').unwrap_or(rest))
                };
                value
                    .and_then(|v| v.split_once('='))
                    .is_some_and(|(k, _)| k.trim() == key)
            }),
        }
    }
}

fn one_letter(flag: &str) -> bool {
    flag.len() == 2 && flag.starts_with('-') && !flag.starts_with("--")
}

/// A value an argv carries as one argument, which a config override also
/// embeds in a TOML string.
fn passable(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\'))
}

/// The string at `key` of a JSON object.
pub(crate) fn text<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key)?.as_str().filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODELS: Models = Models {
        model: Some(Setting {
            carrier: Carrier::Flag("--model"),
            spellings: &[Spelling::Flag("--model"), Spelling::Flag("-m")],
            values: &[],
        }),
        effort: Some(Setting {
            carrier: Carrier::Config {
                flag: "-c",
                key: "effort_key",
            },
            spellings: &[Spelling::Config {
                flags: &["-c", "--config"],
                key: "effort_key",
            }],
            values: &["low", "high"],
        }),
        record: None,
    };

    fn raw(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    fn pin<'a>(model: Option<&'a str>, effort: Option<&'a str>) -> Pin<'a> {
        Pin { model, effort }
    }

    #[test]
    fn each_part_is_passed_in_its_carrier() {
        assert_eq!(
            MODELS.args("T", pin(Some("m-1"), Some("high")), &[]),
            Ok(raw(&["--model", "m-1", "-c", "effort_key=\"high\""]))
        );
        assert_eq!(MODELS.args("T", Pin::default(), &[]), Ok(Vec::new()));
    }

    #[test]
    fn a_value_the_harness_does_not_list_is_refused() {
        let err = MODELS.args("T", pin(None, Some("ultra")), &[]).unwrap_err();
        assert_eq!(
            err.to_string(),
            "T has no effort `ultra`; it takes one of: low, high"
        );
    }

    #[test]
    fn a_value_no_argv_can_carry_is_refused() {
        for bad in ["", "-x", "a b", "a\"b", "a\\b"] {
            assert!(
                matches!(
                    MODELS.args("T", pin(Some(bad), None), &[]),
                    Err(Refusal::Value { .. })
                ),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn a_part_the_harness_lacks_is_refused() {
        let none = Models {
            model: None,
            effort: None,
            record: None,
        };
        assert_eq!(
            none.args("T", pin(Some("m"), None), &[]),
            Err(Refusal::Unsupported {
                harness: "T",
                what: What::Model
            })
        );
    }

    #[test]
    fn every_raw_spelling_of_a_pinned_setting_is_refused() {
        for args in [
            &["--model", "x"][..],
            &["--model=x"],
            &["-m", "x"],
            &["-mx"],
        ] {
            assert!(
                matches!(
                    MODELS.args("T", pin(Some("m"), None), &raw(args)),
                    Err(Refusal::Raw {
                        what: What::Model,
                        ..
                    })
                ),
                "{args:?}"
            );
        }
        for args in [
            &["-c", "effort_key=low"][..],
            &["--config", " effort_key = low"],
            &["--config=effort_key=low"],
            &["-ceffort_key=low"],
            &["-c=effort_key=low"],
        ] {
            assert!(
                matches!(
                    MODELS.args("T", pin(None, Some("low")), &raw(args)),
                    Err(Refusal::Raw {
                        what: What::Effort,
                        ..
                    })
                ),
                "{args:?}"
            );
        }
    }

    #[test]
    fn raw_arguments_choosing_something_else_are_left_alone() {
        let args = raw(&["--modelish", "-c", "other=1", "--profile", "deep"]);
        assert!(MODELS.args("T", pin(Some("m"), Some("low")), &args).is_ok());
        assert!(
            MODELS
                .args("T", Pin::default(), &raw(&["--model", "x"]))
                .is_ok(),
            "with no pin, the raw arguments are the launch's only word"
        );
    }
}
