//! Flash failures must survive changes of controller on a warm session.
use super::*;

#[derive(Default)]
pub(super) struct Script {
    pub(super) unsupported: bool,
    pub(super) fail_preflight: bool,
    pub(super) fail_final_check: bool,
    pub(super) finished: Vec<bool>,
    pub(super) fail_reset: usize,
    pub(super) running: bool,
    pub(super) fail_status: bool,
    pub(super) fail_download: bool,
    pub(super) resets: usize,
    pub(super) writes: usize,
}

fn fixture() -> (Session, SharedMock) {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    let probe = SharedMock::new(mock);
    let session = Session::start(Box::new(probe.clone()), launch_options()).unwrap();
    (session, probe)
}

#[test]
fn preflight_and_drain_errors_do_not_replace_the_binding_or_poison_the_image() {
    let (mut session, probe) = guarded_fixture();
    let db = session.symbols().clone();
    let old = session.options().elf.clone();
    let malformed = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    for path in [old.with_extension("missing"), malformed] {
        assert!(session
            .reload_guarded(
                Some(path),
                |_| {},
                || panic!("admitted too early"),
                || panic!("drained too early"),
                |_| panic!("rebound too early"),
            )
            .is_err());
    }
    probe.2.lock().unwrap().unsupported = true;
    assert!(session.flash(|_| {}).is_err());
    probe.2.lock().unwrap().unsupported = false;
    let error = session
        .reload_guarded(
            None,
            |_| {},
            || Ok(()),
            || Err(ProbeError::Other("drain failed".into())),
            |_| Ok(()),
        )
        .unwrap_err();
    assert!(error.to_string().contains("drain failed"));
    assert_eq!(session.options().elf, old);
    assert!(Arc::ptr_eq(session.symbols(), &db));
    assert_eq!(probe.2.lock().unwrap().resets, 0);
    assert_eq!(probe.2.lock().unwrap().writes, 0);
}

#[test]
fn reset_status_and_still_running_fail_before_any_write() {
    for (script, reason) in [
        (
            Script {
                fail_reset: 1,
                ..Default::default()
            },
            "reset failure",
        ),
        (
            Script {
                fail_status: true,
                ..Default::default()
            },
            "status failure",
        ),
        (
            Script {
                running: true,
                ..Default::default()
            },
            "still running",
        ),
    ] {
        let (mut session, probe) = fixture();
        *probe.2.lock().unwrap() = script;
        let error = session.flash(|_| {}).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
        assert_eq!(probe.2.lock().unwrap().writes, 0);
        assert!(session.resume().is_err());
    }
}

#[test]
fn failed_verify_or_post_reset_blocks_disconnect_step_and_warm_go_until_retry() {
    for fail_download in [true, false] {
        let (mut session, probe) = guarded_fixture();
        *probe.2.lock().unwrap() = Script {
            fail_download,
            fail_reset: if fail_download { 0 } else { 2 },
            ..Default::default()
        };
        let db = session.symbols().clone();
        let old = session.options().elf.clone();
        let candidate = old
            .parent()
            .unwrap()
            .join(".")
            .join(old.file_name().unwrap());
        let err = session
            .reload_guarded(Some(candidate), |_| {}, || Ok(()), || Ok(()), |_| Ok(()))
            .unwrap_err();
        assert!(
            err.to_string().contains(if fail_download {
                "verify failure"
            } else {
                "reset failure"
            }),
            "{err}"
        );
        assert_eq!(probe.2.lock().unwrap().writes, 1);
        assert_eq!(probe.2.lock().unwrap().finished, [false]);
        assert!(Arc::ptr_eq(session.symbols(), &db));
        assert_eq!(session.options().elf.as_os_str(), old.as_os_str());
        session.end_debugging(false).unwrap();
        assert!(probe.0.lock().unwrap().is_halted().unwrap());
        let mut opts = launch_options();
        opts.connect.device = "STM32F103C8".to_owned();
        session.reconfigure(opts).unwrap();
        session.reset_halt().unwrap();
        assert!(session.resume().is_err());
        assert!(session.step(engine::step::StepKind::Into).is_err());
        assert!(probe.0.lock().unwrap().is_halted().unwrap());
        probe.2.lock().unwrap().fail_download = false;
        session.pin_reload_target().unwrap();
        session
            .reload_guarded(None, |_| {}, || Ok(()), || Ok(()), |_| Ok(()))
            .unwrap();
        assert_eq!(probe.2.lock().unwrap().writes, 2);
        session.resume().unwrap();
        assert!(!probe.0.lock().unwrap().is_halted().unwrap());
    }
}

#[test]
fn identity_preflight_is_read_only_and_late_failure_keeps_the_previous_image_binding() {
    let (mut session, probe) = guarded_fixture();
    let old = session.symbols().clone();
    probe.2.lock().unwrap().fail_preflight = true;
    assert!(session
        .reload_guarded(None, |_| {}, || Ok(()), || Ok(()), |_| Ok(()))
        .unwrap_err()
        .to_string()
        .contains("preflight identity"));
    assert_eq!(probe.2.lock().unwrap().resets, 0);
    assert!(probe.2.lock().unwrap().finished.is_empty());
    *probe.2.lock().unwrap() = Script {
        fail_final_check: true,
        ..Default::default()
    };
    assert!(session
        .reload_guarded(None, |_| {}, || Ok(()), || Ok(()), |_| Ok(()))
        .unwrap_err()
        .to_string()
        .contains("final identity"));
    assert!(Arc::ptr_eq(session.symbols(), &old));
    assert!(session.resume().is_err());
    assert!(session
        .recover_transport()
        .unwrap_err()
        .to_string()
        .contains("previous flash failed"));
    assert_eq!(probe.2.lock().unwrap().writes, 1);
    probe.2.lock().unwrap().fail_final_check = false;
    session
        .reload_guarded(None, |_| {}, || Ok(()), || Ok(()), |_| Ok(()))
        .unwrap();
    session.ensure_runnable().unwrap();
}

fn guarded_fixture() -> (Session, SharedMock) {
    let db = SymbolDb::load(Path::new(SYNC_ELF), &LoadOptions::default()).unwrap();
    let (mock, _, _) = setup_halted_at_outer(&db);
    {
        let mut m = mock.lock().unwrap();
        m.add_region(0xe004_2000, vec![0; 16]);
        m.add_region(0xe000_ed00, 0x411f_c271_u32.to_le_bytes().to_vec());
        m.add_region(0x1fff_f7e8, vec![0x23; 12]);
        for (addr, data) in db.flash_sections().unwrap() {
            m.add_region(addr, data.to_vec());
        }
    }
    let mut options = launch_options();
    options.connect.device = "STM32F103C8".to_owned();
    let probe = SharedMock::new(mock);
    let mut session = Session::start(Box::new(probe.clone()), options).unwrap();
    session.pin_reload_target().unwrap();
    (session, probe)
}

#[test]
fn guarded_reload_keeps_flash_blocked_from_drain_to_confirmed_rebind() {
    for fail_at in ["admit", "drain", "begin", "finish", "rebind", "none"] {
        let (mut session, probe) = guarded_fixture();
        *probe.2.lock().unwrap() = Script {
            fail_preflight: fail_at == "begin",
            fail_final_check: fail_at == "finish",
            ..Default::default()
        };
        let check = |stage: &str| {
            if fail_at == stage {
                Err(ProbeError::Other(stage.to_string()))
            } else {
                Ok(())
            }
        };
        let mut rebound = false;
        let result = session.reload_guarded(
            None,
            |_| {},
            || check("admit"),
            || check("drain"),
            |new| {
                assert!(
                    new.ensure_runnable().is_err(),
                    "gate opened before Watch rebind"
                );
                assert_eq!(*new.state(), RunState::Halted);
                rebound = true;
                check("rebind")
            },
        );
        assert_eq!(result.is_ok(), fail_at == "none", "{fail_at}: {result:?}");
        assert_eq!(rebound, matches!(fail_at, "rebind" | "none"));
        let runnable = matches!(fail_at, "admit" | "none");
        assert_eq!(session.ensure_runnable().is_ok(), runnable, "{fail_at}");
        if !runnable {
            assert!(session.resume().is_err());
            assert!(session.recover_transport().is_err());
        }
        let calls = probe.2.lock().unwrap();
        assert_eq!(
            calls.writes,
            usize::from(matches!(fail_at, "finish" | "rebind" | "none"))
        );
    }
}
