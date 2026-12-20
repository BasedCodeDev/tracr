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
            StopStatus::Failed(_) => None,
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
        for feedback in self.0.values_mut().filter(|row| row.in_progress()) {
            feedback.status = StopStatus::Failed(format!(
                "Unverified · {reason} Last step: {}. Check the session before retrying.",
                feedback.label().0
            ));
        }
    }

    pub(super) fn clear_progress(&mut self) {
        self.0.retain(|_, row| !row.in_progress());
    }

    pub(super) fn dismiss_failure(&mut self, key: &SessionKey) {
        if self.get(key).is_some_and(|row| row.failure().is_some()) {
            self.0.remove(key);
        }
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
        matches!(self.status, StopStatus::Progress(_))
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
        for prefix in ["Still running · ", "Unverified · "] {
            if let Some(detail) = reason.strip_prefix(prefix) {
                let summary = Self::failure_label(detail);
                return &reason[..prefix.len() + summary.len()];
            }
        }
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
    async fn unresolved_child_survives_refresh_and_reconnect_until_dismissed_or_retried() {
        let (mut browser, _) = fixture().await;
        browser.specs[0] = crate::browser::SourceSpec::Codex {
            binary: "fixture".into(),
            source: crate::config::SourceConfig {
                id: crate::domain::SourceId("test".into()),
                home: "/fixture".into(),
            },
        };
        browser.state_path = Some("/state/browser-state.json".into());
        let parent = add_session(
            &mut browser,
            "Parent",
            "/repo",
            "/repo",
            "/repo/.git",
            RuntimeStatus::Unloaded,
            1,
        );
        let mut child = browser.saved_session(&parent).unwrap();
        child.key.native_id = "disappeared".into();
        child.title = "Child".into();
        let key = child.key.clone();
        let mut view = View {
            focus: 1,
            ..Default::default()
        };
        browser.selected = Some(parent.clone());
        assert_eq!(
            release_targets(&browser, &view).unwrap()[0].session.key,
            parent
        );
        view.stop_rows
            .update((browser.saved_session(&parent).unwrap(), StopStatus::Stopped));
        view.stop_rows.update((
            child.clone(),
            StopStatus::Failed("Still running · Command remains".into()),
        ));
        view.stop_rows.clear_progress();
        assert!(view.stop_rows.get(&parent).unwrap().stopped());
        view.open_sessions = Some(OpenSessionPicker {
            selected: Some(key.clone()),
            ..Default::default()
        });
        view.expire_stop_rows(&browser, Instant::now() + Duration::from_secs(90));
        assert!(view.stop_rows.deadline().is_none());
        view.select_dialog_area(true);
        browser.sources[0]
            .live
            .insert(key.clone(), RuntimeStatus::Running);
        let _ = activity::rows(&browser, &view.stop_rows);
        browser.sources[0].live.remove(&key);
        view.select_dialog_area(false);
        assert!(view.single_stop.is_none());
        assert_eq!(
            view.stop_rows.get(&key).unwrap().failure(),
            Some("Still running · Command remains")
        );
        assert_eq!(
            handle_key(&mut browser, &mut view, KeyCode::Delete.into()),
            Action::OpenSessionRelease
        );
        assert_eq!(
            release_targets(&browser, &view).unwrap()[0].session.key,
            key
        );
        view.stop_rows
            .update((child, StopStatus::Progress("Checking writer".into())));
        for c in ['i', 's'] {
            handle_key(&mut browser, &mut view, KeyCode::Char(c).into());
        }
        let reason = view.stop_rows.get(&key).unwrap().failure().unwrap();
        assert!(reason.starts_with("Unverified · Stop cancelled."));
        assert!(reason.contains("Checking writer"));
        handle_key(&mut browser, &mut view, KeyCode::Char('d').into());
        assert!(view.stop_rows.is_empty());
        assert!(view.info.is_none());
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
