//! Why a background job did not finish, as the dialogs that run jobs show it.

use sqlr_core::DriverError;
use sqlr_ui::theme;

/// A job that failed, was cancelled or vanished; the text is what the dialog shows.
#[derive(Debug, thiserror::Error)]
pub(crate) enum JobFailure {
    /// The job's own error.
    #[error(transparent)]
    Failed(#[from] DriverError),
    /// The person stopped the job; the text is what it left behind.
    #[error("Stopped: {0}")]
    Cancelled(String),
    /// The engine no longer knows the job.
    #[error("The job disappeared")]
    Disappeared,
}

impl JobFailure {
    /// A load the person stopped, after `kept` rows were written for good.
    pub(crate) fn stopped_load(kept: u64) -> Self {
        Self::Cancelled(match kept {
            0 => "nothing was written".into(),
            1 => "1 row already written stays".into(),
            n => format!("{} already written stay", sqlr_core::counted(n, "row")),
        })
    }

    /// Red is for what went wrong: a job the person stopped did not.
    pub(crate) fn color(&self, palette: &theme::Palette) -> egui::Color32 {
        match self {
            Self::Cancelled(_) => palette.text_muted,
            Self::Failed(_) | Self::Disappeared => palette.error,
        }
    }
}

#[cfg(test)]
mod tests {
    use sqlr_core::ErrorKind;

    use super::*;

    #[test]
    fn messages_are_what_the_dialogs_show() {
        let failed = JobFailure::from(DriverError::new(ErrorKind::Other, "boom"));
        assert_eq!(failed.to_string(), "boom");
        assert_eq!(
            JobFailure::stopped_load(0).to_string(),
            "Stopped: nothing was written"
        );
        assert_eq!(
            JobFailure::stopped_load(1).to_string(),
            "Stopped: 1 row already written stays"
        );
        assert_eq!(
            JobFailure::stopped_load(500).to_string(),
            "Stopped: 500 rows already written stay"
        );
        assert_eq!(JobFailure::Disappeared.to_string(), "The job disappeared");
        let palette = theme::Palette::dark();
        assert_eq!(failed.color(&palette), palette.error);
        assert_eq!(
            JobFailure::stopped_load(0).color(&palette),
            palette.text_muted
        );
    }
}
