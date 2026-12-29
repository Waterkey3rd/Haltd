use super::*;
use probe_api::{ProbeKind, TransportKind};
use probe_rs::probe::{fake_probe::FakeProbe, DebugProbeError, ProbeCreationError};
use std::io::ErrorKind;

fn fake() -> ProbeRs {
    ProbeRs::opened(
        FakeProbe::with_mocked_core().into_probe(),
        ProbeInfo {
            kind: ProbeKind::ProbeRs,
            transport: TransportKind::Usb,
            serial: Some("fixture".into()),
            ..Default::default()
        },
    )
}

fn config() -> ConnectCfg {
    ConnectCfg {
        device: "nRF51822_xxAC".into(),
        speed_khz: 1000,
        interface: Interface::Swd,
        workspace: None,
    }
}

#[test]
fn fake_probe_owns_one_session_then_releases_it() {
    let mut probe = fake();
    assert!(matches!(probe.is_halted(), Err(ProbeError::NotConnected)));
    // FakeProbe hardcodes CPUID=0. Test the real attach path and the owned
    // session separately from the hardware identity gate (covered below).
    let State::Open(raw) = probe.state else {
        unreachable!()
    };
    let (session, info, regs) = attach(raw, &config()).unwrap();
    probe.state = State::Attached {
        session: Box::new(session),
        regs,
        connect: config(),
    };
    assert_eq!(info.speed_khz, 1000);
    assert_eq!(info.device, config().device);
    assert!(matches!(
        probe.connect(&config()),
        Err(ProbeError::ProbeBusy { .. })
    ));
    assert!(probe.breakpoint_hook().is_none());
    assert!(probe.hardware_sampler().is_none());
    assert!(probe.rtt().is_none());
    let caps = probe.capabilities();
    assert!(
        !caps.supports_flash_bp
            && !caps.supports_pin_reset
            && !caps.supports_hw_sampler
            && !caps.supports_native_rtt
    );
    for kind in [ResetKind::Core, ResetKind::Pin] {
        for halt in [false, true] {
            assert!(matches!(
                probe.reset(kind, halt),
                Err(ProbeError::Unsupported(_))
            ));
        }
    }
    probe.halt().unwrap();
    assert!(probe.is_halted().unwrap());
    assert!(matches!(
        probe.read_core_regs(&[Reg::Basepri], &mut [0]),
        Err(ProbeError::Unsupported(_))
    ));
    assert!(matches!(
        probe.write_core_reg(Reg::S(0), 0),
        Err(ProbeError::Unsupported(_))
    ));
    probe.step_instr().unwrap();
    assert!(probe.is_halted().unwrap());
    probe.resume().unwrap();
    assert!(!probe.is_halted().unwrap());
    probe.disconnect().unwrap();
    probe.disconnect().unwrap();
    assert!(matches!(
        probe.connect(&config()),
        Err(ProbeError::NotConnected)
    ));
    assert!(matches!(probe.halt(), Err(ProbeError::NotConnected)));
    assert!(matches!(
        probe.read_mem(0, &mut [0; 4], AccessWidth::U32),
        Err(ProbeError::NotConnected)
    ));
    assert!(matches!(
        probe
            .flash_backend()
            .unwrap()
            .download(std::path::Path::new("missing"), &|_| {}),
        Err(ProbeError::NotConnected)
    ));
}

#[test]
fn invalid_target_or_speed_consumes_and_drops_open_probe() {
    for cfg in [
        ConnectCfg {
            device: "STM32".into(),
            ..config()
        },
        ConnectCfg {
            device: "unknown-invalid".into(),
            ..config()
        },
        ConnectCfg {
            speed_khz: 0,
            ..config()
        },
    ] {
        let mut probe = fake();
        assert!(probe.connect(&cfg).is_err());
        assert!(matches!(probe.state, State::Released));
    }
}

#[test]
fn transport_and_operation_failures_are_distinct() {
    let io = |kind: ErrorKind| {
        error::open(
            "probe",
            DebugProbeError::ProbeCouldNotBeCreated(ProbeCreationError::Usb(kind.into())),
        )
    };
    assert!(matches!(
        io(ErrorKind::ResourceBusy),
        ProbeError::ProbeBusy { .. }
    ));
    assert!(matches!(
        io(ErrorKind::PermissionDenied),
        ProbeError::PermissionDenied { .. }
    ));
    assert!(matches!(
        io(ErrorKind::TimedOut),
        ProbeError::Timeout { .. }
    ));
    assert!(matches!(
        error::open("probe", ProbeCreationError::NotFound.into()),
        ProbeError::ProbeNotFound { .. }
    ));
    assert!(matches!(
        error::connect("attach", "chip", probe_rs::Error::Timeout),
        ProbeError::Timeout { .. }
    ));
    assert!(matches!(
        error::memory("read", 0x100, 8, probe_rs::Error::Other("fault".into())),
        ProbeError::Memory {
            addr: 0x100,
            len: 8,
            ..
        }
    ));
    assert!(
        matches!(error::flash("verify",probe_rs::Error::Other("mismatch".into())),ProbeError::FlashFailed{detail} if detail.contains("verify") && detail.contains("mismatch"))
    );
}

#[test]
fn hardware_identity_is_checked_independently_of_registry_metadata() {
    let mut probe = fake();
    assert!(matches!(
        probe.connect(&config()),
        Err(ProbeError::Unsupported(_))
    ));
    assert!(matches!(probe.state, State::Released));
    let mut info = TargetInfo {
        cpuid: 0x410f_c241,
        ..Default::default()
    };
    check_cpuid(CoreType::Armv7em, &info).unwrap();
    assert!(check_cpuid(CoreType::Armv6m, &info).is_err());
    info.cpuid = 0x410c_c200;
    check_cpuid(CoreType::Armv6m, &info).unwrap();
}
