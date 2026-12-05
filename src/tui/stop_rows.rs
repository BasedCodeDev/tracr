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

    pub(super) fn expire(&mut self, now: Instant) -> bool {
        let before = self.0.len();
        self.0
            .retain(|_, row| row.expires.is_none_or(|end| end > now));
        self.0.len() != before
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.iter().filter_map(|row| row.expires).min()
    }
}

impl Feedback {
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
            StopStatus::Failed(reason) => (reason.as_str(), WAITING_COLOR),
        };
        (label, Style::default().fg(color))
    }

    pub(super) fn spans(&self, title: &str, width: usize) -> Vec<Span<'static>> {
        let (label, style) = self.label();
        let title = ellipsize(title.to_owned(), (width / 2).max(1));
        vec![
            Span::styled(title, Style::default().add_modifier(Modifier::BOLD)),
            Span::styled(" · ", Style::default().add_modifier(Modifier::DIM)),
            Span::styled(label.to_owned(), style),
        ]
    }

    pub(super) fn lines(
        &self,
        mut prefix: Vec<Span<'static>>,
        title: &str,
        width: usize,
    ) -> Vec<Line<'static>> {
        let indent: usize = prefix.iter().map(Span::width).sum();
        let mut spans = self.spans(title, width.saturating_sub(indent));
        let label = spans.pop().expect("status span");
        prefix.extend(spans);
        let start: usize = prefix.iter().map(Span::width).sum();
        let mut wrapped =
            crate::info_content::wrap(&label.content, width.saturating_sub(start).max(1))
                .into_iter();
        prefix.push(Span::styled(
            wrapped.next().unwrap_or_default(),
            label.style,
        ));
        let mut lines = vec![Line::from(prefix)];
        lines.extend(wrapped.map(|text| {
            Line::from(vec![
                Span::raw(" ".repeat(start)),
                Span::styled(text, label.style),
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
        view.record_stop_updates(&browser, vec![(child, StopStatus::Stopped)]);
        assert_eq!(
            view.open_sessions.as_ref().unwrap().selected.as_ref(),
            Some(&next)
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
        view.record_stop_updates(
            &browser,
            vec![(sibling, StopStatus::Failed("Command still running".into()))],
        );
        assert!(view.stop_rows.expire(until));
        assert!(
            !activity::rows(&browser, &view.stop_rows)
                .iter()
                .any(|row| row.session.key == key)
        );
        let reason = view.stop_rows.get(&next).unwrap();
        let lines = reason.lines(Vec::new(), "A very long session title", 22);
        assert!(lines[0].to_string().contains("… · Command"));
        assert!(
            lines
                .iter()
                .any(|line| line.to_string().contains("running"))
        );
    }
}
