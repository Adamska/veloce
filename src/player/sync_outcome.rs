//! Applies finished subtitle synchronizations and tells the viewer what changed.

use super::Player;
use crate::subsync::{SyncOutcome, bridge::Kept, language};

impl Player {
    pub(super) fn apply_sync(
        &mut self,
        outcomes: Vec<(String, Option<SyncOutcome>)>,
        choose: bool,
    ) {
        let mut reliable: Vec<(String, SyncOutcome)> = Vec::new();
        let mut first = None;
        for (name, outcome) in outcomes {
            first.get_or_insert_with(|| name.clone());
            match outcome {
                Some(outcome) if outcome.is_reliable() => {
                    log::info!(
                        "synced {name}: {} (confidence {:.1})",
                        outcome.retiming.describe(),
                        outcome.confidence
                    );
                    self.subtitles.retime(&name, &outcome.retiming);
                    reliable.push((name, outcome));
                }
                Some(outcome) => log::warn!(
                    "{name} did not sync reliably (confidence {:.1}), timing unchanged",
                    outcome.confidence
                ),
                None => log::warn!("{name}: nothing in the video to sync against"),
            }
        }
        let shown = self.subtitles.selected_external();
        let target = if choose {
            self.choose_synced(shown, &reliable)
        } else {
            first
        };
        let Some(target) = target else {
            if choose {
                self.warn("None of the subtitles in the folder could be synced reliably");
            }
            return;
        };
        match reliable.iter().find(|(name, _)| *name == target) {
            Some((_, outcome)) => {
                if self.subtitles.selected_external().as_ref() == Some(&target) {
                    self.subtitles.delay = 0;
                }
                let prefix = if choose {
                    format!("{target} ")
                } else {
                    String::new()
                };
                self.notify(if outcome.retiming.is_identity() {
                    format!("Subtitles {prefix}already in sync")
                } else {
                    format!("Subtitles {prefix}synced: {}", outcome.retiming.describe())
                });
            }
            None => self.warn(format!(
                "Could not sync {target} reliably, timing unchanged"
            )),
        }
    }

    /// Applies the word-by-word pass over the timing pass, for the lines heard in `spoken`.
    pub(super) fn apply_placed(
        &mut self,
        spoken: &str,
        results: Vec<(String, Result<SyncOutcome, Kept>)>,
        choose: bool,
    ) {
        let shown = self.subtitles.selected_external();
        let target = if choose {
            shown
        } else {
            results.first().map(|(name, _)| name.clone())
        };
        for (name, result) in results {
            let on_screen = target.as_ref() == Some(&name);
            match result {
                Ok(outcome) => {
                    log::info!("placed {name}: {}", outcome.describe());
                    self.subtitles.retime(&name, &outcome.retiming);
                    if on_screen {
                        self.subtitles.delay = 0;
                        self.notify(format!("Subtitles synced: {}", outcome.describe()));
                    }
                }
                Err(Kept::NoBridge(written)) => {
                    log::info!("{name}: no {spoken} subtitles to bridge from");
                    if on_screen {
                        let written = written.map_or_else(
                            || "These subtitles".to_owned(),
                            |code| format!("{} subtitles", language::name(&code)),
                        );
                        self.warn(format!(
                            "{written} on {} dialogue: add {} subtitles to the folder to place \
                             every line, timing only for now",
                            language::name(spoken),
                            language::name(spoken)
                        ));
                    }
                }
                Err(kept) => log::info!("{name}: kept the timing pass ({kept:?})"),
            }
        }
    }

    /// The folder file to show: the one on screen if it synced or is in the chosen language,
    /// otherwise the file that synced best.
    fn choose_synced(
        &mut self,
        shown: Option<String>,
        reliable: &[(String, SyncOutcome)],
    ) -> Option<String> {
        if let Some(shown) = shown {
            let synced = reliable.iter().any(|(name, _)| *name == shown);
            let wanted = self
                .subtitles
                .preferred(std::slice::from_ref(&shown))
                .is_some();
            if synced || wanted {
                return Some(shown);
            }
        }
        let best = reliable
            .iter()
            .max_by(|a, b| a.1.confidence.total_cmp(&b.1.confidence))
            .map(|(name, _)| name.clone())?;
        self.subtitles.select_external(&best);
        Some(best)
    }
}
