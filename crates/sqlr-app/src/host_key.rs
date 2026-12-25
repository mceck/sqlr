//! The question about an SSH server whose key is not known yet: the person compares its
//! fingerprint, as with `ssh`, and only that key is trusted.

use egui::RichText;
use sqlr_engine::UnknownHostKey;
use sqlr_ui::theme::{self, Spacing, icons};

use crate::app::SqlrApp;
use crate::login::WaitingRun;

/// The connect of `conn` stopped at a server that is not known.
pub(crate) struct HostKeyPrompt {
    pub(crate) conn: String,
    pub(crate) key: UnknownHostKey,
    /// The run that waited for the connection.
    pub(crate) resume: Option<WaitingRun>,
}

/// Asks about `key`: `Some(true)` to trust it, `Some(false)` when the question was closed.
pub(crate) fn host_key_dialog(ctx: &egui::Context, key: &UnknownHostKey) -> Option<bool> {
    let response = theme::Dialog::new("host_key_prompt", icons::KEY, "Unknown SSH server")
        .subtitle("sqlr has not connected to it before")
        .width(480.0)
        .show(ctx, |d| {
            d.body(|ui| {
                ui.add(
                    egui::Label::new(format!("{}:{} answered with the key", key.host, key.port))
                        .wrap(),
                );
                ui.add_space(Spacing::S);
                ui.add(egui::Label::new(RichText::new(&key.fingerprint).monospace()).wrap());
                ui.add_space(Spacing::M);
                theme::hint(
                    ui,
                    "Trust it only if it is the fingerprint of your server: another machine \
                     could be answering in its place. sqlr will remember it and warn you if it \
                     changes.",
                );
            });
            d.footer(|f| {
                let trust = f.primary("Trust and connect", None);
                f.cancel();
                trust
            })
        });
    if response.inner {
        Some(true)
    } else {
        response.closed.then_some(false)
    }
}

impl SqlrApp {
    pub(crate) fn host_key_ui(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &self.host_key_prompt else {
            return;
        };
        let Some(trust) = host_key_dialog(ctx, &prompt.key) else {
            return;
        };
        let Some(prompt) = self.host_key_prompt.take() else {
            return;
        };
        if !trust {
            return;
        }
        self.engine.trust_host_key(&prompt.key);
        // A run that met the unknown server starts again only if none of it ran.
        let resume = prompt
            .resume
            .filter(|(tab, _)| self.run_never_started(*tab));
        if self.connect(&prompt.conn)
            && let Some((tab, kind)) = resume
        {
            self.start_kind(tab, &prompt.conn, kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;

    use super::*;

    fn asked() -> Harness<'static, Option<bool>> {
        let key = UnknownHostKey {
            host: "bastion".into(),
            port: 2222,
            fingerprint: "SHA256:abc".into(),
        };
        let mut h = Harness::builder().with_size((900.0, 600.0)).build_ui_state(
            move |ui, answer: &mut Option<bool>| {
                if answer.is_none() {
                    *answer = host_key_dialog(ui.ctx(), &key);
                }
            },
            None,
        );
        h.run_steps(3);
        h
    }

    #[test]
    fn the_question_shows_the_server_and_its_fingerprint() {
        let mut h = asked();
        h.get_by_label("bastion:2222 answered with the key");
        h.get_by_label("SHA256:abc");
        h.get_by_label("Trust and connect").click();
        h.run_steps(3);
        assert_eq!(*h.state(), Some(true));
    }

    #[test]
    fn closing_the_question_trusts_nothing() {
        let mut h = asked();
        h.get_by_label("Cancel").click();
        h.run_steps(3);
        assert_eq!(*h.state(), Some(false));
        let mut h = asked();
        h.key_press(egui::Key::Escape);
        h.run_steps(3);
        assert_eq!(*h.state(), Some(false));
    }
}
