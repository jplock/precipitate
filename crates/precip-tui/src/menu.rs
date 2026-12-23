//! Row menus of actions, and exports.

use crate::{App, MergePrompt, Pending, PickerMode, TuiError};
use precip_db::export::{ScheduleExport, SizingExport, WorkloadsExport};
use precip_engine::schedule::Status;
use precip_types::PairKey;
use ratatui::widgets::ListState;

/// One thing the user can do from a row menu. Only the actions that make
/// sense for the row are offered, and the ones that change more than a
/// single pair, or record an outcome, ask once more before they act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Action {
    AgreeDate,
    ChangeDate,
    Done,
    DidNotHappen,
    RolledBack,
    ShowResources,
    ChangeDisposition,
    PairSettings,
    MergeInto,
    DefaultDisposition,
    DefaultDispositionApply,
    Regroup,
    Prune,
    PruneAll,
}

impl Action {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Action::AgreeDate => "Agree a date with the owners",
            Action::ChangeDate => "Agree a different date",
            Action::Done => "It's done",
            Action::DidNotHappen => "It didn't happen",
            Action::RolledBack => "It was rolled back to the cloud",
            Action::ShowResources => "Show its resources",
            Action::ChangeDisposition => "Change its disposition",
            Action::PairSettings => "Its migration settings",
            Action::MergeInto => "Fold it into another workload",
            Action::DefaultDisposition => "Change the default disposition",
            Action::DefaultDispositionApply => {
                "Change the default and apply it to untouched pairs"
            }
            Action::Regroup => "Regroup the latest scan",
            Action::Prune => "Remove pairs the latest scan no longer has",
            Action::PruneAll => "Remove stale pairs, even ones set by hand",
        }
    }

    pub(crate) fn help(self) -> &'static str {
        match self {
            Action::AgreeDate => {
                "Pick one of the proposed dates. Once agreed, the tool never moves it."
            }
            Action::ChangeDate => {
                "Replace the agreed date with another. The old day is freed for someone else."
            }
            Action::Done => {
                "The migration finished today. The pair leaves the calendar."
            }
            Action::DidNotHappen => {
                "The agreed day passed without the move. A new date is proposed."
            }
            Action::RolledBack => {
                "The migration was undone. The pair goes back on the calendar."
            }
            Action::ShowResources => {
                "The instances, volumes, groups and services placed in this pair."
            }
            Action::ChangeDisposition => {
                "Rehost, replatform, retire and so on. Decides whether it is sized and scheduled."
            }
            Action::PairSettings => {
                "Wave, duration, weight, allowed days, earliest date, dependencies and freezes."
            }
            Action::MergeInto => {
                "This name is really another workload. Resources move there on regroup."
            }
            Action::DefaultDisposition => {
                "What newly discovered pairs start as. Existing pairs keep theirs."
            }
            Action::DefaultDispositionApply => {
                "Also changes every pair whose disposition nobody set by hand."
            }
            Action::Regroup => {
                "Run the grouping again on the latest scan, for example after a merge."
            }
            Action::Prune => {
                "Drops pairs with no resources any more, except ones someone set a disposition on."
            }
            Action::PruneAll => {
                "Drops every pair with no resources any more, including ones set by hand."
            }
        }
    }

    /// Actions that record an outcome or touch many pairs ask once more.
    pub(crate) fn needs_confirmation(self) -> bool {
        match self {
            Action::AgreeDate
            | Action::ChangeDate
            | Action::ShowResources
            | Action::ChangeDisposition
            | Action::PairSettings
            | Action::MergeInto
            | Action::DefaultDisposition => false,
            Action::Done
            | Action::DidNotHappen
            | Action::RolledBack
            | Action::DefaultDispositionApply
            | Action::Regroup
            | Action::Prune
            | Action::PruneAll => true,
        }
    }
}

pub(crate) struct ActionMenu {
    pub title: String,
    /// The pair the actions are for, when a row is selected.
    pub pair: Option<PairKey>,
    pub actions: Vec<Action>,
    pub state: ListState,
    /// The action waiting for a second Enter.
    pub confirming: Option<Action>,
}

/// What an export writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportKind {
    Workloads,
    Sizing,
    Schedule,
}

/// Typing the path an export goes to. The extension picks the format.
pub(crate) struct ExportPrompt {
    pub kind: ExportKind,
    pub text: String,
    /// The path exists; a second Enter overwrites it.
    pub confirming_overwrite: bool,
}

impl App {
    /// Ask where to write an export of `kind`, offering a file name in
    /// its usual format.
    pub(crate) fn open_export(&mut self, kind: ExportKind) {
        let (what, ext) = match kind {
            ExportKind::Workloads => ("workloads", "csv"),
            ExportKind::Sizing => ("sizing", "csv"),
            ExportKind::Schedule => ("schedule", "ics"),
        };
        self.popups.open(ExportPrompt {
            kind,
            text: format!("precip-{}-{what}.{ext}", self.context.workspace),
            confirming_overwrite: false,
        });
    }

    /// Enter in the export prompt: write the file, after a second Enter
    /// when it already exists.
    pub(crate) fn apply_export(&mut self) -> Result<(), TuiError> {
        let Some(p) = self.popups.get_mut::<ExportPrompt>() else {
            return Ok(());
        };
        let path = camino::Utf8PathBuf::from(p.text.trim());
        if path.as_str().is_empty() {
            self.note("type a file name ending in .csv, .json or .ics");
            return Ok(());
        }
        if path.exists() && !p.confirming_overwrite {
            p.confirming_overwrite = true;
            return Ok(());
        }
        let kind = p.kind;
        self.popups.close::<ExportPrompt>();
        let ext = path.extension().unwrap_or_default().to_lowercase();
        let workloads = WorkloadsExport(&self.workloads);
        let sizing = self.sizing.as_ref().map(|v| SizingExport {
            profile: &v.profile,
            assumptions: &v.assumptions,
            result: &v.result,
            inputs: &v.inputs,
        });
        let schedule =
            self.schedule.as_ref().map(|v| ScheduleExport(&v.schedule));
        let text = match (kind, ext.as_str()) {
            (ExportKind::Workloads, "csv") => Some(workloads.csv()),
            (ExportKind::Workloads, "json") => Some(workloads.json()?),
            (ExportKind::Sizing, "csv") => sizing.map(|s| s.csv()),
            (ExportKind::Sizing, "json") => {
                sizing.map(|s| s.json()).transpose()?
            }
            (ExportKind::Schedule, "csv") => schedule.map(|s| s.csv()),
            (ExportKind::Schedule, "json") => {
                schedule.map(|s| s.json()).transpose()?
            }
            (ExportKind::Schedule, "ics") => schedule.map(|s| {
                s.ics(&self.context.workspace, jiff::Timestamp::now())
            }),
            (_, other) => {
                self.note(format!(
                    ".{other} is not a format this export knows; use .csv, .json or .ics"
                ));
                return Ok(());
            }
        };
        let Some(text) = text else { return Ok(()) };
        match std::fs::write(&path, text) {
            Ok(()) => self.note(format!("wrote {path}")),
            Err(e) => self.note(format!("could not write {path}: {e}")),
        }
        Ok(())
    }

    pub(crate) fn show_menu(
        &mut self,
        title: String,
        pair: Option<PairKey>,
        actions: Vec<Action>,
    ) {
        let mut state = ListState::default();
        state.select(Some(0));
        self.popups.open(ActionMenu {
            title,
            pair,
            actions,
            state,
            confirming: None,
        });
    }

    /// Enter in the action menu: run the action, or ask first.
    pub(crate) fn action_menu_enter(&mut self) -> Result<(), TuiError> {
        let Some(m) = self.popups.get_mut::<ActionMenu>() else {
            return Ok(());
        };
        let Some(action) = m.state.selected().and_then(|i| m.actions.get(i))
        else {
            return Ok(());
        };
        let action = *action;
        if action.needs_confirmation() && m.confirming != Some(action) {
            m.confirming = Some(action);
            return Ok(());
        }
        let pair = m.pair.clone();
        self.popups.close::<ActionMenu>();
        match (action, pair) {
            (Action::AgreeDate | Action::ChangeDate, Some(pair)) => {
                let waiting = match &self.store {
                    Some(store) => tokio::runtime::Handle::current()
                        .block_on(store.unfinished_dependencies(&pair))?,
                    None => Vec::new(),
                };
                if let Some(dep) = waiting.first() {
                    self.note(format!(
                        "{pair} waits for {dep}, which has not migrated; agree that date first"
                    ));
                } else {
                    self.open_date_picker();
                }
            }
            (Action::Done, Some(pair)) => {
                self.change_status(&pair, Status::Migrated, None, None)?
            }
            (Action::DidNotHappen, Some(pair)) => {
                self.ask_reason(Pending::Missed { pair })
            }
            (Action::RolledBack, Some(pair)) => {
                self.change_status(&pair, Status::RolledBack, None, None)?
            }
            (Action::ShowResources, _) => {
                if self.expanded.is_none() {
                    self.toggle_expand()?;
                }
            }
            (Action::ChangeDisposition, Some(pair)) => {
                self.open_picker(PickerMode::Pair(pair))
            }
            (Action::PairSettings, Some(pair)) => {
                self.open_pair_editor(&pair)?
            }
            (Action::MergeInto, Some(pair)) => {
                self.popups.open(MergePrompt {
                    alias: pair.workload,
                    text: String::new(),
                });
            }
            (Action::DefaultDisposition, _) => {
                self.open_picker(PickerMode::Default { apply: false });
            }
            (Action::DefaultDispositionApply, _) => {
                self.open_picker(PickerMode::Default { apply: true });
            }
            (Action::Regroup, _) => self.regroup()?,
            (Action::Prune, _) => self.prune(true)?,
            (Action::PruneAll, _) => self.prune(false)?,
            (
                Action::AgreeDate
                | Action::ChangeDate
                | Action::Done
                | Action::DidNotHappen
                | Action::RolledBack
                | Action::ChangeDisposition
                | Action::PairSettings
                | Action::MergeInto,
                None,
            ) => {}
        }
        Ok(())
    }
}
