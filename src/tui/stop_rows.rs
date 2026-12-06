use super::*;
use crate::{
    domain::{SessionKey, SessionSummary},
    session_release_ui::{StopStatus, StopUpdate},
};
use std::time::Instant;

#[derive(Default)]
pub struct StopRows(BTreeMap<SessionKey, Feedback>);

pub(super) struct Feedback {
    pub session: SessionSummary,
    status: StopStatus,
    expires: Option<Instant>,
}

impl StopRows {
    pub(super) fn update(&mut self, (session, status): StopUpdate) {
        let duration = match status {
            StopStatus::Progress(_) => None,
            StopStatus::Stopped => Some(Duration::from_secs(4)),
            StopStatus::Failed(_) => Some(Duration::from_secs(20)),
        };
        self.0.insert(
            session.key.clone(),
            Feedback {
                session,
                status,
                expires: duration.map(|duration| Instant::now() + duration),
            },
        );
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn sessions(&self) -> impl Iterator<Item = &SessionSummary> {
        self.iter().map(|row| &row.session)
    }

    pub(super) fn get(&self, key: &SessionKey) -> Option<&Feedback> {
        self.0.get(key)
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = &Feedback> {
        self.0.values()
    }

    pub(super) fn fail_pending(&mut self, reason: &str) {
        let expires = Instant::now() + Duration::from_secs(20);
        for feedback in self.0.values_mut().filter(|row| row.in_progress()) {
            feedback.status = StopStatus::Failed(format!("Stop incomplete. {reason}"));
            feedback.expires = Some(expires);
        }
    }

    pub(super) fn clear_progress(&mut self) {
        self.0.retain(|_, row| row.expires.is_some());
    }

    pub(super) fn expire(&mut self, now: Instant) {
        self.0
            .retain(|_, row| row.expires.is_none_or(|end| end > now));
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.iter().filter_map(|row| row.expires).min()
    }
}

impl Feedback {
    pub(super) fn failure(&self) -> Option<&str> {
        if let StopStatus::Failed(reason) = &self.status {
            Some(reason)
        } else {
            None
        }
    }
    pub(super) fn in_progress(&self) -> bool {
        self.expires.is_none()
    }
    pub(super) fn stopped(&self) -> bool {
        self.status == StopStatus::Stopped
    }

    fn label(&self) -> (&str, Style) {
        let (label, color) = match &self.status {
            StopStatus::Progress(step) => (step.as_str(), Color::Cyan),
            StopStatus::Stopped => ("Stopped", IDLE_COLOR),
            StopStatus::Failed(reason) => (Self::failure_label(reason), WAITING_COLOR),
        };
        (label, Style::default().fg(color))
    }

    fn failure_label(reason: &str) -> &str {
        for label in [
            "Terminal closed · session unverified",
            "Terminal closed · External holder",
            "External holder",
            "Terminal host update required",
            "Managed holder changed",
        ] {
            if reason.starts_with(label) {
                return label;
            }
        }
        if let Some((summary, _)) = reason.split_once(". ")
            && (summary.starts_with("Terminal closed ·") || summary.ends_with(" still loaded"))
        {
            return summary;
        }
        reason
    }

    fn title_and_status_width(title: &str, width: usize) -> (Span<'static>, usize) {
        let title = Span::styled(
            ellipsize(title.to_owned(), (width / 2).max(1)),
            Style::default().add_modifier(Modifier::BOLD),
        );
        let status_width = width.saturating_sub(title.width() + 3).max(1);
        (title, status_width)
    }

    pub(super) fn spans(&self, title: &str, width: usize) -> Vec<Span<'static>> {
        let (label, style) = self.label();
        let (title, status_width) = Self::title_and_status_width(title, width);
        vec![
            Span::styled(ellipsize(label.to_owned(), status_width), style),
            Span::raw(" · "),
            title,
        ]
    }

    pub(super) fn lines(
        &self,
        mut prefix: Vec<Span<'static>>,
        title: &str,
        width: usize,
    ) -> Vec<Line<'static>> {
        let indent: usize = prefix.iter().map(Span::width).sum();
        let (label, style) = self.label();
        let (title, status_width) =
            Self::title_and_status_width(title, width.saturating_sub(indent));
        let mut wrapped = crate::info_content::wrap(label, status_width).into_iter();
        prefix.extend([
            Span::styled(wrapped.next().unwrap_or_default(), style),
            Span::raw(" · "),
            title,
        ]);
        let mut lines = vec![Line::from(prefix)];
        lines.extend(wrapped.map(|text| {
            Line::from(vec![
                Span::raw(" ".repeat(indent)),
                Span::styled(text, style),
            ])
        }));
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::RuntimeStatus,
        git_sessions::tests::{add_session, fixture},
    };

    #[test]
    fn recovery_rows_show_a_short_outcome_while_info_keeps_the_diagnostic() {
        for (detail, label) in [
            (
                "External holder (PID 17) still holds Build.",
                "External holder",
            ),
            (
                "Terminal closed · session unverified. Codex timed out.",
                "Terminal closed · session unverified",
            ),
            (
                "2 stopped, 1 still loaded. Build: External holder (PID 17).",
                "2 stopped, 1 still loaded",
            ),
        ] {
            assert_eq!(Feedback::failure_label(detail), label);
        }
    }

    #[tokio::test]
    async fn verified_row_keeps_its_identity_through_refresh_and_expires_independently() {
        let (mut browser, _) = fixture().await;
        let mut view = View::default();
        let key = add_session(
            &mut browser,
            "Build",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            1,
        );
        let next = add_session(
            &mut browser,
            "Review",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Idle,
            2,
        );
        let child = browser.saved_session(&key).unwrap();
        let sibling = browser.saved_session(&next).unwrap();
        view.open_sessions = Some(OpenSessionPicker {
            selected: Some(key.clone()),
            ..Default::default()
        });
        view.hidden_dialogs.open_sessions = Some(OpenSessionPicker {
            selected: Some(next.clone()),
            ..Default::default()
        });
        view.stop_rows.update((child, StopStatus::Stopped));
        assert_eq!(
            view.open_sessions.as_ref().unwrap().selected.as_ref(),
            Some(&key)
        );
        assert_eq!(
            view.hidden_dialogs
                .open_sessions
                .as_ref()
                .unwrap()
                .selected
                .as_ref(),
            Some(&next)
        );
        browser.sources[0].live.remove(&key);
        let rows = activity::rows(&browser, &view.stop_rows);
        assert!(
            rows.iter()
                .any(|row| row.session.key == key && !row.is_open)
        );
        let until = view.stop_rows.deadline().unwrap();
        view.stop_rows
            .update((sibling, StopStatus::Failed("Command still running".into())));
        assert!(view.expire_stop_rows(&browser, until));
        assert_eq!(
            view.open_sessions.as_ref().unwrap().selected.as_ref(),
            Some(&next)
        );
        assert!(
            !activity::rows(&browser, &view.stop_rows)
                .iter()
                .any(|row| row.session.key == key)
        );
        let reason = view.stop_rows.get(&next).unwrap();
        let lines = reason.lines(Vec::new(), "A very long session title", 22);
        assert!(lines[0].to_string().starts_with("Command · "));
        assert!(
            lines
                .iter()
                .any(|line| line.to_string().contains("running"))
        );
    }
}
