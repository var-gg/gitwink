use super::*;

fn fresh() -> Session {
    Session {
        pending: true,
        ..Session::default()
    }
}

#[test]
fn panel_intro_only_confirmed_fresh_launch_shows_once_when_ready() {
    for (pending, intent, foreground, show) in [
        (true, Intent::Ordinary, true, true),
        (true, Intent::Ordinary, false, false),
        (true, Intent::Quiet, true, false),
        (false, Intent::Ordinary, true, false),
        (false, Intent::Quiet, true, false),
        (true, Intent::Explicit, false, true),
    ] {
        let mut session = Session {
            pending,
            ..Session::default()
        };
        assert_eq!(session.ready(intent, || foreground), show);
        assert!(!session.ready(intent, || panic!("must not replay")));
        assert_eq!(session.pending, pending);
        assert!(session.token.is_none());
    }
}

#[test]
fn panel_intro_early_tray_summon_and_control_take_precedence_over_ready() {
    for tray in [false, true] {
        let mut session = fresh();
        let ticket = session.interrupt();
        if tray {
            assert!(session.shown(ticket, true));
        }
        assert!(!session.ready(Intent::Ordinary, || panic!("already activated")));
        assert_eq!(session.frame().token.is_some(), tray);
        session.interrupt();
        assert!(!session.shown(ticket, true));
        assert!(session.frame().token.is_none());
        assert!(session.pending);
    }
}

#[test]
fn panel_intro_no_ack_on_hidden_stale_control_or_failed_presentation() {
    let mut session = fresh();
    assert!(!session.ready(Intent::Quiet, || panic!("never probe")));
    let failed = session.interrupt();
    assert!(!session.shown(failed, false));
    assert!(session.token.is_none());
    let request = session.interrupt();
    assert!(session.shown(request, true));
    let first = session.frame().token.unwrap();
    assert!(!session.accept(first, false, || panic!("hidden")).unwrap());
    session.interrupt();
    assert!(!session
        .accept(first, true, || panic!("interrupted"))
        .unwrap());

    let retry = session.interrupt();
    assert!(session.shown(retry, true));
    let token = session.frame().token.unwrap();
    assert_ne!(token, first);
    assert!(!session.accept(first, true, || panic!("stale")).unwrap());
    assert!(session
        .accept(token, true, || anyhow::bail!("disk"))
        .is_err());
    assert!(session.pending);
    session.interrupt();
    let retry = session.interrupt();
    assert!(session.shown(retry, true));
    let last = session.frame().token.unwrap();
    assert!(session.accept(last, true, || Ok(())).unwrap());
    assert!(!session.accept(last, true, || panic!("duplicate")).unwrap());
    assert!(!session.pending);
    let later = session.interrupt();
    assert!(!session.shown(later, true));
    assert!(session.token.is_none());
}

#[test]
fn panel_intro_forwarded_background_is_not_an_ordinary_summon() {
    assert!(should_summon_again(&["gitwink".into()]));
    assert!(should_summon_again(&[
        "gitwink".into(),
        "--show-panel".into()
    ]));
    for flag in ["--background", "show", "--login", "--relaunch", "--unknown"] {
        assert!(!should_summon_again(&["gitwink".into(), flag.into()]));
    }
}
