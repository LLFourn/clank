//! An agent's model as its launch pins it and as its bound session's
//! record last says, side by side and never merged: a pin is what the next
//! start asks for, a record is what a past turn ran on.

use std::path::Path;

use crate::session_probe::RecordedModel;
use clank_core::agent_config::Session;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub(crate) struct ModelView {
    /// `None`: the tool's own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pinned_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pinned_effort: Option<String>,
    /// `None`: no session is bound, so there is no record to read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) recorded: Option<RecordedModel>,
}

impl ModelView {
    /// `desc`'s pin, and what `session`'s record says under `desc`'s
    /// launch in `repo`.
    pub(crate) fn of(
        repo: &Path,
        desc: &crate::cli::teams_config::AgentDescription,
        session: Option<&Session>,
        caller: &dyn crate::agent_env::Ambient,
    ) -> Self {
        let launch = desc.launch.as_ref();
        Self {
            pinned_model: launch.and_then(|l| l.model.clone()),
            pinned_effort: launch.and_then(|l| l.effort.clone()),
            recorded: session
                .map(|s| crate::session_probe::recorded_model(s, launch, repo, caller)),
        }
    }

    /// No pin and no session.
    pub(crate) fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    fn pinned(&self) -> Option<String> {
        match (&self.pinned_model, &self.pinned_effort) {
            (None, None) => None,
            (model, effort) => Some(
                [
                    model.clone(),
                    effort.as_ref().map(|e| format!("effort {e}")),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
            ),
        }
    }

    /// The record contradicts the pin, or cannot confirm it.
    fn pin_unconfirmed(&self) -> bool {
        match &self.recorded {
            Some(RecordedModel::Recorded {
                model,
                effort,
                before_bind,
                ..
            }) => {
                *before_bind
                    || self.pinned_model.as_ref().is_some_and(|p| p != model)
                    || self
                        .pinned_effort
                        .as_ref()
                        .is_some_and(|p| Some(p) != effort.as_ref())
            }
            _ => true,
        }
    }

    /// One phrase for an agent's row: the model its record last named and
    /// the pin where the record does not show it, `model unknown` for a
    /// bound session whose record says none, and nothing with neither a
    /// pin nor a binding.
    pub(crate) fn brief(&self) -> String {
        let seen = self.recorded.as_ref().map(|r| match r {
            RecordedModel::Recorded {
                model,
                effort,
                before_bind,
                ..
            } => format!(
                "{model}{}{}",
                effort
                    .as_ref()
                    .map(|e| format!(" · {e}"))
                    .unwrap_or_default(),
                if *before_bind {
                    " (before last start)"
                } else {
                    ""
                }
            ),
            RecordedModel::Unknown { .. } => "model unknown".to_string(),
        });
        let pin = self
            .pinned()
            .filter(|_| self.pin_unconfirmed())
            .map(|p| format!("pinned {p}"));
        [seen, pin]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// What the next start asks `tool` for.
    pub(crate) fn pinned_line(&self, tool: &str) -> String {
        match self.pinned() {
            Some(p) => format!("pinned {p}"),
            None => format!("no pin: {tool}'s own defaults"),
        }
    }

    /// What the bound session's record last said, `None` with no session.
    pub(crate) fn recorded_line(&self) -> Option<String> {
        Some(match self.recorded.as_ref()? {
            RecordedModel::Recorded {
                model,
                effort,
                at,
                before_bind,
            } => {
                let mut line = model.clone();
                if let Some(e) = effort {
                    line.push_str(&format!(" · effort {e}"));
                }
                if let Some(at) = at {
                    line.push_str(&format!(", at {at}"));
                }
                if *before_bind {
                    line.push_str(
                        "; before the session's latest start, which has taken no turn since",
                    );
                }
                line
            }
            RecordedModel::Unknown { why } => format!("unknown: {why}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded(model: &str, effort: Option<&str>, before_bind: bool) -> Option<RecordedModel> {
        Some(RecordedModel::Recorded {
            model: model.into(),
            effort: effort.map(Into::into),
            at: Some("2026-12-15T12:42:06Z".into()),
            before_bind,
        })
    }

    fn view(pin: Option<&str>, recorded: Option<RecordedModel>) -> ModelView {
        ModelView {
            pinned_model: pin.map(Into::into),
            pinned_effort: None,
            recorded,
        }
    }

    #[test]
    fn a_pin_the_record_shows_is_said_once() {
        assert_eq!(
            view(
                Some("gpt-6.3-astra"),
                recorded("gpt-6.3-astra", Some("xhigh"), false)
            )
            .brief(),
            "gpt-6.3-astra · xhigh"
        );
    }

    #[test]
    fn a_record_that_differs_from_the_pin_shows_both() {
        assert_eq!(
            view(Some("gpt-6.3-astra"), recorded("gpt-6-astra", None, false)).brief(),
            "gpt-6-astra, pinned gpt-6.3-astra"
        );
    }

    #[test]
    fn a_record_from_before_the_latest_start_does_not_confirm_the_pin() {
        assert_eq!(
            view(Some("m"), recorded("m", None, true)).brief(),
            "m (before last start), pinned m"
        );
    }

    #[test]
    fn an_unknown_record_is_said_and_no_binding_says_nothing() {
        let unknown = Some(RecordedModel::Unknown { why: "w".into() });
        assert_eq!(view(None, unknown.clone()).brief(), "model unknown");
        assert_eq!(view(Some("m"), unknown).brief(), "model unknown, pinned m");
        assert_eq!(view(None, None).brief(), "");
        assert_eq!(view(Some("m"), None).brief(), "pinned m");
    }

    #[test]
    fn no_pin_is_the_tools_own_default() {
        assert_eq!(
            view(None, None).pinned_line("codex"),
            "no pin: codex's own defaults"
        );
        let both = ModelView {
            pinned_model: Some("m".into()),
            pinned_effort: Some("high".into()),
            recorded: None,
        };
        assert_eq!(both.pinned_line("codex"), "pinned m · effort high");
        assert_eq!(both.recorded_line(), None);
    }
}
