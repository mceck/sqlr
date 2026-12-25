//! Closing the dialog of a running job hides it: the job goes on, the status bar shows it
//! with its Stop, and the dialog comes back when there is something to read.

use sqlr_engine::JobId;
use sqlr_ui::ToastKind;

use crate::app::SqlrApp;
use crate::job_failure::JobFailure;

/// The dismiss button of a dialog whose job runs.
pub(crate) const RUN_IN_BACKGROUND: &str = "Run in background";

/// What a dialog does this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Draw,
    /// Stay open without drawing.
    Hidden,
    Close,
}

/// Whether a job's dialog is hidden, and what to tell the user about its job.
#[derive(Default)]
pub(crate) struct Background {
    hidden: bool,
    notice: Option<(ToastKind, String)>,
}

impl Background {
    /// The step of a dialog just polled: a hidden one waits for its job (`running`), then
    /// tells its outcome and closes. After a failure, or an outcome with details
    /// (`outcome` is `None`), it shows itself again.
    pub(crate) fn step(
        &mut self,
        ctx: &egui::Context,
        name: &str,
        running: bool,
        outcome: Option<&Result<String, JobFailure>>,
    ) -> Step {
        if !self.hidden {
            return Step::Draw;
        }
        if running {
            // The status bar follows its progress.
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
            return Step::Hidden;
        }
        self.notice = match outcome {
            Some(Ok(text)) => Some((ToastKind::Success, format!("{name}: {text}"))),
            Some(Err(JobFailure::Cancelled(left))) => {
                Some((ToastKind::Info, format!("{name} was stopped: {left}")))
            }
            _ => {
                self.hidden = false;
                return Step::Draw;
            }
        };
        Step::Close
    }

    /// The user closed the dialog: hides it and answers `true` while its job runs.
    pub(crate) fn hide(&mut self, running: bool) -> bool {
        self.hidden = running;
        running
    }

    /// Shows a hidden dialog again; `false` when it was not hidden.
    pub(crate) fn reveal(&mut self) -> bool {
        std::mem::take(&mut self.hidden)
    }

    pub(crate) fn take_notice(&mut self) -> Option<(ToastKind, String)> {
        self.notice.take()
    }
}

/// A dialog that runs one job.
pub(crate) trait JobDialog {
    fn background(&mut self) -> &mut Background;
    /// The running job, and what it is ("Restore of shop").
    fn running_job(&self) -> Option<(JobId, String)>;
}

impl SqlrApp {
    fn job_dialogs(&mut self) -> impl Iterator<Item = &mut dyn JobDialog> {
        fn slot<D: JobDialog>(dialog: &mut Option<D>) -> Option<&mut dyn JobDialog> {
            dialog.as_mut().map(|d| d as &mut dyn JobDialog)
        }
        [
            slot(&mut self.dump_dialog),
            slot(&mut self.restore_dialog),
            slot(&mut self.import_dialog),
            slot(&mut self.transfer_wizard),
            slot(&mut self.datagen_dialog),
        ]
        .into_iter()
        .flatten()
    }

    /// The first job running behind a hidden dialog, for the status bar.
    pub(crate) fn hidden_job(&mut self) -> Option<(JobId, String)> {
        self.job_dialogs()
            .find_map(|d| d.background().hidden.then(|| d.running_job()).flatten())
    }

    /// The tabs whose query quitting would stop.
    pub(crate) fn running_query_tabs(&self) -> Vec<String> {
        self.dock
            .iter_all_tabs()
            .filter(|(_, tab)| tab.is_running(&self.engine))
            .map(|(_, tab)| tab.title.clone())
            .collect()
    }

    /// What quitting would stop: the jobs of the dialogs, hidden or not, and the exports.
    pub(crate) fn running_jobs(&mut self) -> Vec<String> {
        let mut names: Vec<String> = self
            .job_dialogs()
            .filter_map(|d| d.running_job())
            // "Dump of shop", in a sentence.
            .map(|(_, name)| {
                let mut chars = name.chars();
                let first = chars.next().map(|c| c.to_lowercase().to_string());
                format!("the {}{}", first.unwrap_or_default(), chars.as_str())
            })
            .collect();
        let exports = self
            .jobs
            .iter()
            .filter(|j| matches!(j.what, crate::transfer_dialogs::JobWhat::Export))
            .count();
        if exports > 0 {
            names.push(if exports == 1 {
                "an export".into()
            } else {
                format!("{exports} exports")
            });
        }
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hidden_dialog_waits_then_tells_or_comes_back() {
        let ctx = egui::Context::default();
        let mut b = Background::default();
        assert!(!b.hide(false), "nothing runs: it closes");
        assert_eq!(b.step(&ctx, "Dump of a", true, None), Step::Draw);
        assert!(b.hide(true));
        assert_eq!(b.step(&ctx, "Dump of a", true, None), Step::Hidden);
        let done = Ok("Dumped to /x".to_string());
        assert_eq!(b.step(&ctx, "Dump of a", false, Some(&done)), Step::Close);
        assert_eq!(
            b.take_notice(),
            Some((ToastKind::Success, "Dump of a: Dumped to /x".into()))
        );
        let stopped = Err(JobFailure::Cancelled("no file was written".into()));
        assert_eq!(
            b.step(&ctx, "Dump of a", false, Some(&stopped)),
            Step::Close
        );
        assert_eq!(
            b.take_notice(),
            Some((
                ToastKind::Info,
                "Dump of a was stopped: no file was written".into()
            ))
        );
        let failed = Err(JobFailure::Disappeared);
        assert_eq!(b.step(&ctx, "Dump of a", false, Some(&failed)), Step::Draw);
        assert!(!b.reveal(), "it is shown already");
        assert!(b.take_notice().is_none());
    }
}
