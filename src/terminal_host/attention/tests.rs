use super::*;
use crate::{
    domain::{LaunchCommand, ProviderId, SourceId},
    terminal_host::{PlatformRegistration, ViewDisplay, tests::with_test_connections},
};

fn platform() -> PlatformRegistration {
    PlatformRegistration {
        version: session_focus::REGISTRATION_VERSION,
        payload: r#"{"version":1,"window":{"instance":"fixture","stable_id":"abc"},"pane":null}"#
            .into(),
    }
}

fn key(id: &str) -> SessionKey {
    SessionKey {
        provider: ProviderId("codex".into()),
        source_id: SourceId("fixture".into()),
        native_id: id.into(),
    }
}

fn open(manager: &mut Manager, key: &SessionKey) -> u64 {
    assert_eq!(
        manager
            .launch_for_navigation(
                &LaunchCommand {
                    executable: "/bin/sleep".into(),
                    cwd: std::env::current_dir().unwrap(),
                    args: vec!["60".into()],
                    env: Vec::new(),
                },
                Some(key.clone()),
                "fixture".into(),
                false,
            )
            .unwrap(),
        None,
    );
    let terminal = manager.active.unwrap();
    manager.publish_display(Some(terminal)).unwrap();
    terminal
}

fn observation(item: AttentionItem, first_observed_ns: u64) -> Option<AttentionObservation> {
    Some(AttentionObservation {
        item,
        first_observed_ns: Some(first_observed_ns),
        hosted_waiting_sequence: None,
    })
}

fn select(
    manager: &Manager,
    excluded: &[AttentionTarget],
    expected: &SessionKey,
    terminal: u64,
) -> AttentionDestination {
    let selection = manager.select_attention(excluded).unwrap().unwrap();
    assert_eq!(&selection.target.session, expected);
    assert_eq!(selection.destination.key.as_ref(), Some(expected));
    assert_eq!(selection.destination.terminal, terminal);
    selection
}

fn visit(manager: &Manager, selection: &AttentionDestination) {
    assert!(manager.revalidate_attention(selection).unwrap());
    assert!(manager.finish_attention(selection, true).unwrap());
    assert!(!manager.finish_attention(selection, true).unwrap());
}

#[test]
fn command_connections_share_priority_cycle_and_failed_focus_exclusions() {
    with_test_connections(|[(mut a, _), (mut b, _), (mut c, _)]| {
        for view in [&mut a, &mut b, &mut c] {
            view.register_view(Some(platform())).unwrap();
        }
        let (ka, kb, kc) = (key("a"), key("b"), key("c"));
        let (ta, tb, tc) = (open(&mut a, &ka), open(&mut b, &kb), open(&mut c, &kc));
        let now = monotonic_ns().unwrap();
        assert!(
            a.publish_attention(
                ta,
                &ka,
                observation(
                    AttentionItem::Completed("turn".into()),
                    now.saturating_sub(6_000_000_000)
                )
            )
            .unwrap()
        );
        // Reverse publication order. Priority and time come from the observation.
        assert!(
            c.publish_attention(
                tc,
                &kc,
                observation(
                    AttentionItem::Waiting("request".into()),
                    now.saturating_sub(1_000_000_000)
                )
            )
            .unwrap()
        );
        assert!(
            b.publish_attention(
                tb,
                &kb,
                observation(
                    AttentionItem::Waiting("request".into()),
                    now.saturating_sub(2_000_000_000)
                )
            )
            .unwrap()
        );

        let failed = select(&a, &[], &kb, tb);
        assert!(a.revalidate_attention(&failed).unwrap());
        assert!(!a.finish_attention(&failed, false).unwrap());
        assert!(!b.revalidate_attention(&failed).unwrap());
        let fallback = select(&a, std::slice::from_ref(&failed.target), &kc, tc);
        visit(&a, &fallback);
        let retry = select(&c, &[], &kb, tb);
        visit(&c, &retry);
        let completion = select(&b, &[], &ka, ta);
        assert!(b.revalidate_attention(&completion).unwrap());
        assert!(!b.finish_attention(&completion, false).unwrap());

        assert!(
            b.publish_attention(
                tb,
                &kb,
                observation(AttentionItem::Waiting("fresh".into()), now)
            )
            .unwrap()
        );
        let fresh = select(&c, &[], &kb, tb);
        assert_eq!(fresh.target.item, AttentionItem::Waiting("fresh".into()));
        visit(&c, &fresh);
        visit(&b, &select(&b, &[], &ka, ta));
        visit(&a, &select(&a, &[], &kc, tc));
        assert_eq!(
            (a.active, b.active, c.active),
            (Some(ta), Some(tb), Some(tc))
        );
    });
}

#[test]
fn publication_and_review_follow_the_exact_hosted_session() {
    with_test_connections(|[(mut a, _), (mut b, b_worker), (mut c, _)]| {
        a.register_view(Some(platform())).unwrap();
        b.register_view(Some(platform())).unwrap();
        c.register_view(Some(platform())).unwrap();
        let (ka, kb, kc) = (key("a"), key("b"), key("c"));
        let (ta, tb, tc) = (open(&mut a, &ka), open(&mut b, &kb), open(&mut c, &kc));
        let now = monotonic_ns().unwrap();
        let turn = observation(AttentionItem::Completed("turn".into()), now);
        assert!(b.publish_attention(tb, &kb, turn.clone()).unwrap());

        assert!(!a.publish_attention(tb, &kb, None).unwrap());
        assert!(!b.publish_attention(tb, &ka, None).unwrap());
        assert!(!a.publish_attention(ta, &kb, None).unwrap());
        assert!(!b.acknowledge_attention(tb, &kb, "old").unwrap());
        let pending = select(&c, &[], &kb, tb);
        assert!(c.revalidate_attention(&pending).unwrap());

        b.publish_display(None).unwrap();
        assert!(!b.publish_attention(tb, &kb, None).unwrap());
        assert!(!c.revalidate_attention(&pending).unwrap());
        assert!(!c.finish_attention(&pending, true).unwrap());
        assert!(c.select_attention(&[]).unwrap().is_none());

        // Restore the same display, then change input controllers while the
        // old controller still has its earlier token in its catalog.
        b.publish_display(Some(tb)).unwrap();
        let pending = select(&c, &[], &kb, tb);
        assert!(c.revalidate_attention(&pending).unwrap());
        a.spectate(crate::terminal_host::NavigationTarget::new(tb, Some(&kb)))
            .unwrap();
        assert!(a.activate(tb));
        a.publish_display(Some(tb)).unwrap();
        assert!(!b.publish_attention(tb, &kb, None).unwrap());
        assert!(!b.acknowledge_attention(tb, &kb, "turn").unwrap());
        assert!(!c.finish_attention(&pending, true).unwrap());
        let moved = select(&c, &[], &kb, tb);
        assert_eq!(moved.target.item, AttentionItem::Completed("turn".into()));
        assert!(a.acknowledge_attention(tb, &kb, "turn").unwrap());
        assert!(!c.revalidate_attention(&moved).unwrap());
        assert!(c.select_attention(&[]).unwrap().is_none());

        drop(b);
        b_worker.join().unwrap();
        a.publish_display(None).unwrap();
        assert!(c.select_attention(&[]).unwrap().is_none());
        a.publish_display(Some(tb)).unwrap();
        assert!(a.publish_attention(tb, &kb, turn).unwrap());
        assert!(c.select_attention(&[]).unwrap().is_none());

        assert!(
            a.publish_attention(
                tb,
                &kb,
                observation(AttentionItem::Completed("later".into()), now)
            )
            .unwrap()
        );
        let later = select(&c, &[], &kb, tb);
        assert_eq!(later.target.item, AttentionItem::Completed("later".into()));
        a.register_view(Some(PlatformRegistration {
            version: 1,
            payload: "{}".into(),
        }))
        .unwrap();
        assert!(!c.revalidate_attention(&later).unwrap());
        assert!(c.select_attention(&[]).unwrap().is_none());
        assert_eq!(c.active, Some(tc));
    });
}

#[test]
fn flag_only_wait_keeps_its_identity_when_the_controller_changes() {
    with_test_connections(|[(mut a, _), (mut b, _), (mut observer, _)]| {
        for view in [&mut a, &mut b, &mut observer] {
            view.register_view(Some(platform())).unwrap();
        }
        let key = key("flag-only");
        let terminal = open(&mut a, &key);
        let now = monotonic_ns().unwrap();
        let first = AttentionItem::Waiting(format!("{FLAG_WAITING_PREFIX}{terminal}:first"));
        let later = AttentionItem::Waiting(format!("{FLAG_WAITING_PREFIX}{terminal}:later"));
        assert!(
            a.publish_attention(terminal, &key, observation(first.clone(), now))
                .unwrap()
        );

        b.spectate(crate::terminal_host::NavigationTarget::new(
            terminal,
            Some(&key),
        ))
        .unwrap();
        assert!(b.activate(terminal));
        b.publish_display(Some(terminal)).unwrap();
        assert!(
            b.publish_attention(terminal, &key, observation(later.clone(), now))
                .unwrap()
        );
        assert_eq!(select(&observer, &[], &key, terminal).target.item, first);

        assert!(b.publish_attention(terminal, &key, None).unwrap());
        assert!(observer.select_attention(&[]).unwrap().is_none());
        assert!(
            b.publish_attention(terminal, &key, observation(later.clone(), now))
                .unwrap()
        );
        assert_eq!(select(&observer, &[], &key, terminal).target.item, later);
    });
}

#[test]
fn selection_is_one_use_and_bounded_per_command_connection() {
    with_test_connections(|[(mut a, _), (mut b, _), (observer, _)]| {
        a.register_view(Some(platform())).unwrap();
        b.register_view(Some(platform())).unwrap();
        let (ka, kb) = (key("a"), key("b"));
        let (ta, tb) = (open(&mut a, &ka), open(&mut b, &kb));
        let now = monotonic_ns().unwrap();
        assert!(
            b.publish_attention(
                tb,
                &kb,
                observation(AttentionItem::Waiting("b".into()), now)
            )
            .unwrap()
        );
        assert!(observer.select_attention(&[]).unwrap().is_none());
        assert!(
            a.publish_attention(
                ta,
                &ka,
                observation(AttentionItem::Waiting("b".repeat(MAX_ITEM_BYTES + 1)), now)
            )
            .is_err()
        );
        let first = select(&a, &[], &kb, tb);
        assert!(!a.finish_attention(&first, true).unwrap());
        let next = select(&a, &[], &kb, tb);
        let newest = select(&a, &[], &kb, tb);
        assert!(!a.revalidate_attention(&next).unwrap());
        assert!(!a.finish_attention(&next, true).unwrap());
        assert!(
            a.select_attention(&vec![next.target; MAX_ATTENTION_EXCLUSIONS + 1])
                .is_err()
        );
        visit(&a, &newest);
    });
}

#[test]
fn host_revalidates_waiting_evidence_and_prunes_ended_sessions() {
    use crate::terminal_host::{ClientState, Request};

    let mut host = Host::default();
    for client in [1, 2] {
        host.clients.insert(client, ClientState::default());
        host.request(client, Request::RegisterView(Some(platform())))
            .unwrap();
    }
    let key = key("waiting");
    let script = r#"import os, tty
tty.setraw(0)
waiting = b'\x1b]7501;state=blocked:app=codex:kind=permission\x07'
os.write(1, waiting)
os.read(0, 1)
os.write(1, b'\x1b]7501;state=working:app=codex\x07' + waiting)
os.read(0, 1)
"#;
    let terminal = host
        .manager
        .host_launch(
            1,
            &LaunchCommand {
                executable: "/usr/bin/python3".into(),
                cwd: std::env::current_dir().unwrap(),
                args: vec!["-c".into(), script.into()],
                env: Vec::new(),
            },
            Some(key.clone()),
            "waiting fixture".into(),
            (24, 80),
            false,
        )
        .unwrap();
    let (id, token) = (terminal.id, terminal.control.unwrap());
    host.request(
        1,
        Request::PublishDisplay(Box::new(ViewDisplay {
            terminal: Some(id),
            ..ViewDisplay::default()
        })),
    )
    .unwrap();

    let publish = |host: &mut Host, sequence| {
        host.publish_attention(
            1,
            id,
            token,
            key.clone(),
            Some(AttentionObservation {
                item: AttentionItem::Waiting(format!("hosted:{id}:{sequence}")),
                first_observed_ns: None,
                hosted_waiting_sequence: Some(sequence),
            }),
        )
    };
    let poll_until = |host: &mut Host, condition: &dyn Fn(&Manager) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !condition(&host.manager) {
            assert!(Instant::now() < deadline, "host fixture timed out");
            std::thread::sleep(Duration::from_millis(5));
            host.tick();
        }
    };

    poll_until(&mut host, &|manager| manager.host_waiting(id).is_some());
    assert!(publish(&mut host, 1));
    let first = host.select_attention(2, Vec::new()).unwrap();
    assert!(host.revalidate_attention(2, first.ticket));

    host.manager.host_input(1, id, token, vec![b'x']).unwrap();
    poll_until(&mut host, &|manager| {
        manager
            .host_waiting(id)
            .is_some_and(|item| item.sequence == 2)
    });
    assert!(!host.revalidate_attention(2, first.ticket));
    assert!(!host.finish_attention(2, first.ticket, true));
    assert!(!publish(&mut host, 1));
    assert!(host.select_attention(2, Vec::new()).is_none());
    assert!(publish(&mut host, 2));
    assert!(host.select_attention(2, Vec::new()).is_some());

    host.manager.host_input(1, id, token, vec![b'x']).unwrap();
    poll_until(&mut host, &|manager| !manager.host_has_session(id));
    assert!(host.attention.published.is_empty());
    assert!(host.select_attention(2, Vec::new()).is_none());
}
