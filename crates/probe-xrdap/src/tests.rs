use super::*;
use xrdap_sim::{Sim, SERIAL};

const RAM: u32 = 0x2000_0000;

fn config() -> ConnectCfg {
    ConnectCfg {
        device: "STM32F407VG".into(),
        ..ConnectCfg::default()
    }
}

fn simulated(sim: &Sim) -> Result<XrDap> {
    let probe = Probe::new(Box::new(sim.link()), Duration::from_millis(25));
    XrDap::identify(probe, TransportKind::Usb)
}

#[test]
fn read_only_radio_attach_and_reuse_require_same_peer() {
    let sim = Sim::new();
    sim.enable_radio_slots(0, 1, [true; 8]);
    let mut d = simulated(&sim).unwrap();
    assert_eq!(d.info().serial.as_deref(), Some(SERIAL));
    assert_eq!(
        d.capabilities().link_profile,
        LinkProfile::WirelessHighLatency
    );
    d.connect(&config()).unwrap();
    d.live_info().unwrap();
    sim.enable_radio_slots(7, 0xff, [true; 8]);
    assert!(d.live_info().is_err());
    assert!(sim
        .control_requests()
        .iter()
        .all(|req| req[0] == xrdap::raw::control::OP_RADIO_SETTINGS));
    d.disconnect().unwrap();
    sim.enable_radio_slots(7, 0, [false; 8]);
    assert!(simulated(&sim).is_err());
}

#[test]
fn simulated_attach_observes_then_can_halt_reset_and_release() {
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    assert_eq!(d.capabilities().link_profile, LinkProfile::WiredLowLatency);
    assert!(!d.capabilities().supports_native_rtt);
    assert!(d.capabilities().supports_hw_sampler);
    assert!(d.flash_backend().is_none());
    assert!(d.is_halted().is_err());
    let t = d.connect(&config()).unwrap();
    assert!(!t.halted);
    assert_eq!(t.cpuid, xrdap_sim::CPUID);
    assert!(d.step_instr().is_err());
    assert!(d.read_core_regs(&[Reg::PC], &mut [0]).is_err());
    assert!(matches!(
        d.connect(&config()),
        Err(ProbeError::ProbeBusy { .. })
    ));
    d.halt().unwrap();
    assert!(sim.is_halted());
    let before_resume = sim.requests().len();
    d.resume().unwrap();
    assert!(!sim.is_halted());
    // Resume must issue a single DHCSR write without polling for !Halted.
    assert_eq!(sim.requests().len(), before_resume + 1);
    assert!(d.reset(ResetKind::Pin, true).is_err());
    d.reset(ResetKind::Normal, true).unwrap();
    assert!(d.is_halted().unwrap());
    d.disconnect().unwrap();
    d.disconnect().unwrap();
    assert!(d.is_halted().is_err());
    assert_eq!(sim.requests().iter().filter(|r| r[0] == 3).count(), 1);
}

#[test]
fn model_clock_and_vendor_capabilities_are_not_assumed() {
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    for cfg in [
        ConnectCfg {
            speed_khz: 0,
            ..config()
        },
        ConnectCfg {
            interface: Interface::Jtag,
            ..config()
        },
        ConnectCfg {
            device: "STM32F103".into(),
            ..config()
        },
    ] {
        assert!(d.connect(&cfg).is_err());
    }
    assert!(!sim.requests().iter().any(|r| r[0] == 2));
    let cfg = ConnectCfg {
        device: "STM32F103C8".into(),
        ..config()
    };
    assert_eq!(validate(&cfg).unwrap(), CoreType::Armv7m);
    assert!(d.connect(&cfg).unwrap_err().to_string().contains("CPUID"));
    sim.set_features(1);
    assert!(simulated(&sim).is_err());
}

#[test]
fn paired_usb_batches_full_vendor_packets() {
    let sim = Sim::new();
    sim.enable_radio_slots(0, 1, [true; 8]);
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    let before = sim.requests().len();
    let mut data = [0; 32 * 4];
    d.write_mem(RAM, &[42; 32 * 4], AccessWidth::U32).unwrap();
    d.read_mem(RAM, &mut data, AccessWidth::U32).unwrap();
    assert_eq!(data, [42; 32 * 4]);
    let packets: Vec<_> = sim.requests()[before..]
        .iter()
        .map(|r| (r[0], r.len()))
        .collect();
    assert_eq!(packets, [(0x82, 482), (0x81, 354)]);
}

#[test]
fn failed_reset_setup_does_not_reconnect_swd() {
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    sim.fail_reads(cortex::DEMCR, 1);
    assert!(d.reset(ResetKind::Normal, true).is_err());
    assert_eq!(sim.requests().iter().filter(|r| r[0] == 2).count(), 1);
}

#[test]
fn ordered_transfers_cross_packets_and_surface_partial_failures() {
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    for (w, n) in [
        (AccessWidth::U8, 133),
        (AccessWidth::U16, 202),
        (AccessWidth::U32, 260),
        (AccessWidth::Auto, 517),
    ] {
        let bytes: Vec<_> = (0..n).map(|i| i as u8).collect();
        d.write_mem(RAM, &bytes, w).unwrap();
        assert_eq!(sim.peek(RAM, n), bytes);
        let mut read = vec![0; n];
        d.read_mem(RAM, &mut read, w).unwrap();
        assert_eq!(read, bytes);
    }
    let before = sim.requests().len();
    assert!(d.write_mem(RAM + 1, &[1, 2], AccessWidth::U16).is_err());
    assert!(d
        .read_mem(u32::MAX, &mut [0; 2], AccessWidth::Auto)
        .is_err());
    assert_eq!(sim.requests().len(), before);
    sim.fail_reads(RAM + 4, 1);
    let err = d.read_mem(RAM, &mut [0; 12], AccessWidth::U32).unwrap_err();
    assert!(matches!(err, ProbeError::Memory { addr, .. } if addr == RAM + 4));
    let msg = err.to_string();
    assert!(msg.contains("status 31") && msg.contains("ringing") && msg.contains("resistors"));
    assert!(!msg.contains("brownout"));
}

#[test]
fn swd_hint_applies_to_core_access_but_not_alignment_faults() {
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    sim.fail_reads(DHCSR, 1);
    let msg = d.is_halted().unwrap_err().to_string();
    assert!(msg.contains("SWDIO") && msg.contains("ringing"), "{msg}");
    let e = driver(xrdap::Error::Item {
        status: 0x2f,
        text: "unaligned".into(),
    });
    assert_eq!(e.to_string(), "XR-DAP: unaligned");
}

#[test]
fn lease_is_exclusive_until_owner_drops() {
    let path = std::env::temp_dir().join(format!("haltd-xrdap-test-{}.lock", std::process::id()));
    let first = reserve(&path).unwrap();
    assert!(matches!(reserve(&path), Err(ProbeError::ProbeBusy { .. })));
    drop(first);
    drop(reserve(&path).unwrap());
    std::fs::remove_file(path).unwrap();
}

// The stock simulator reports Host even before DAP_Connect. Model an idle
// AUTO bridge and its role transition without touching a real USB device.
struct Standby {
    link: xrdap_sim::Link,
    after_connect: RadioRole,
    connected: bool,
}

impl xrdap::raw::transport::Transport for Standby {
    fn send(&mut self, req: &[u8]) -> xrdap::Result<()> {
        if req == [2, 1] {
            self.connected = true;
        }
        self.link.send(req)
    }
    fn recv(&mut self, timeout: Duration) -> xrdap::Result<Vec<u8>> {
        self.link.recv(timeout)
    }
    fn describe(&self) -> String {
        self.link.describe()
    }
    fn control(&mut self, req: &[u8]) -> xrdap::Result<Option<Vec<u8>>> {
        let mut reply = self.link.control(req)?;
        if req == [xrdap::raw::control::OP_RADIO_SETTINGS] {
            reply.as_mut().unwrap()[6] = if self.connected {
                self.after_connect as u8
            } else {
                RadioRole::Remote as u8
            };
        }
        Ok(reply)
    }
}

#[test]
fn paired_auto_standby_must_become_host_before_reading_the_core() {
    for (after_connect, ok) in [(RadioRole::Host, true), (RadioRole::Remote, false)] {
        let sim = Sim::new();
        sim.enable_radio_slots(0, 1, [true; 8]);
        let link = Standby {
            link: sim.link(),
            after_connect,
            connected: false,
        };
        let mut driver = XrDap::identify(
            Probe::new(Box::new(link), Duration::from_millis(25)),
            TransportKind::Usb,
        )
        .unwrap();
        assert_eq!(driver.connect(&config()).is_ok(), ok);
        assert_eq!(
            sim.requests()
                .iter()
                .any(|req| req[0] == xrdap::raw::vendor::CMD_READ),
            ok
        );
    }
}

#[test]
fn paired_auto_standby_resolving_to_local_switches_to_wired_profile() {
    let sim = Sim::new();
    sim.enable_radio_slots(0, 1, [true; 8]);
    let link = Standby {
        link: sim.link(),
        after_connect: RadioRole::Local,
        connected: false,
    };
    let mut driver = XrDap::identify(
        Probe::new(Box::new(link), Duration::from_millis(25)),
        TransportKind::Usb,
    )
    .unwrap();
    assert_eq!(
        driver.capabilities().link_profile,
        LinkProfile::WirelessHighLatency
    );
    driver.connect(&config()).unwrap();
    assert_eq!(
        driver.capabilities().link_profile,
        LinkProfile::WiredLowLatency
    );
    assert!(driver.is_usb());
    assert!(!driver.paired_usb());
    // The simulator implements RAM and Flash but not the STM32F4 UID bank.
    // A local USB profile is not, by itself, permission to program.
    assert!(driver.target_uid.is_none());
    assert!(driver.flash_backend().is_none());
    // Subsequent live_info checks stay healthy in Local wired mode.
    driver.live_info().unwrap();
}

#[test]
fn swd_error_keeps_the_cause_and_reports_remote_reachability() {
    let sim = Sim::new();
    sim.enable_radio_slots(0, 1, [false; 8]);
    sim.set_remote_diag(Some(xrdap::DiagInfo::default()));
    let mut d = simulated(&sim).unwrap();
    let error = d.connect(&config()).unwrap_err().to_string();
    assert!(
        error.contains("DPIDR")
            && error.contains("remote replied")
            && error.contains("SWDIO")
            && error.contains("resistors"),
        "{error}"
    );
    sim.set_remote_timeout();
    let error = d.connect(&config()).unwrap_err().to_string();
    assert!(
        error.contains("DPIDR")
            && error.contains("remote diagnostic")
            && error.contains("Remote power")
            && !error.contains("ringing"),
        "{error}"
    );
}

#[test]
fn radio_backoff_requires_a_slow_reply_or_both_counters() {
    let mut stats = probe_api::SamplePollStats::default();
    let fast = Duration::from_micros(24_999);
    assert!(!sampling::radio_pressure(fast, &stats));
    assert!(sampling::radio_pressure(Duration::from_millis(25), &stats));
    stats.skipped = 1;
    assert!(!sampling::radio_pressure(fast, &stats));
    stats.dropped_frames = 1;
    assert!(sampling::radio_pressure(fast, &stats));
    stats.skipped = 0;
    assert!(!sampling::radio_pressure(fast, &stats));
}

#[test]
fn stream_keeps_debug_access_and_drains_tail_without_faking_failed_values() {
    use probe_api::{HardwareSampler, SampleBlock};
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    let blocks = [
        SampleBlock {
            addr: RAM,
            num_bytes: 4,
        },
        SampleBlock {
            addr: RAM + 4,
            num_bytes: 4,
        },
    ];
    assert!(d
        .start_sampling(
            &[SampleBlock {
                addr: RAM,
                num_bytes: 3
            }],
            1000
        )
        .is_err());
    sim.load(RAM, &42u32.to_le_bytes());
    sim.fail_reads(RAM + 4, 2);
    d.start_sampling(&blocks, 1000).unwrap();
    assert!(sim.is_sampling());
    let base = sim.requests().len();
    std::thread::sleep(Duration::from_millis(6));
    d.halt().unwrap();
    assert_eq!(d.read_u32(RAM).unwrap(), 42);
    d.resume().unwrap();
    assert!(sim.is_sampling());
    let mut lost = 0;
    let stats = d
        .poll_samples(&mut vec![], &mut |f| {
            assert_eq!(f.payload[..4], 42u32.to_le_bytes());
            if f.missing == [4] {
                lost += 1
            }
            assert!(f.host_unix_us.is_some());
        })
        .unwrap();
    assert_eq!(lost, 2);
    assert_eq!(stats.failed_values, 2);
    assert_eq!(
        d.poll_samples(&mut vec![], &mut |_| {})
            .unwrap()
            .failed_values,
        0
    );
    std::thread::sleep(Duration::from_millis(5));
    let mut tail = 0;
    d.stop_and_drain(&mut |_| tail += 1).unwrap();
    assert!(tail > 0 && !sim.is_sampling());
    assert!(!sim.requests()[base..]
        .iter()
        .any(|r| matches!(r[0], 5 | 6 | 0x83)));
}

#[test]
fn independent_reads_share_one_packet_and_keep_partial_faults() {
    use probe_api::ScatterRead;
    let sim = Sim::new();
    let mut d = simulated(&sim).unwrap();
    d.connect(&config()).unwrap();
    sim.load(RAM + 36, &42u32.to_le_bytes());
    sim.fail_reads(RAM, 1);
    let before = sim.requests().len();
    let mut a = [0; 4];
    let mut b = [0; 4];
    let mut batch = [
        ScatterRead::new(RAM, &mut a, AccessWidth::U32),
        ScatterRead::new(RAM + 36, &mut b, AccessWidth::U32),
    ];
    d.read_scatter(&mut batch).unwrap();
    assert!(batch[0].status.is_err() && batch[1].status.is_ok());
    assert_eq!(b, 42u32.to_le_bytes());
    assert_eq!(sim.requests().len(), before + 1);
}
