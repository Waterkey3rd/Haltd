//! The stock simulator has no STM32 UID bank. Redirect just the three UID
//! reads into simulator RAM, leaving all other requests on the real Host path.
use super::*;
use probe_api::{HardwareSampler, SampleBlock};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use xrdap::raw::{transport::Transport, vendor::CMD_READ};
use xrdap_sim::{Sim, SERIAL};

const RAM: u32 = 0x2000_0000;
const UID: u32 = 0x1fff_7a10;

struct TestLink {
    inner: xrdap_sim::Link,
    transfers: Arc<AtomicUsize>,
}

impl Transport for TestLink {
    fn send(&mut self, req: &[u8]) -> xrdap::Result<()> {
        if self.transfers.load(Ordering::SeqCst) != usize::MAX && matches!(req.first(), Some(5 | 6))
        {
            self.transfers.fetch_add(1, Ordering::SeqCst);
            return Err(xrdap::Error::Io("injected TCP disconnect".into()));
        }
        let mut packet = req.to_vec();
        if packet.starts_with(&[CMD_READ, 3]) {
            for item in packet[2..].as_chunks_mut::<11>().0 {
                let addr = u32::from_le_bytes(item[4..8].try_into().unwrap());
                if (UID..UID + 12).contains(&addr) {
                    item[4..8].copy_from_slice(&(RAM + (addr - UID)).to_le_bytes());
                }
            }
        }
        self.inner.send(&packet)
    }
    fn recv(&mut self, timeout: Duration) -> xrdap::Result<Vec<u8>> {
        self.inner.recv(timeout)
    }
    fn describe(&self) -> String {
        "simulated UID bank".into()
    }
}

fn config() -> ConnectCfg {
    ConnectCfg {
        device: "STM32F407VG".into(),
        ..Default::default()
    }
}

fn device(sim: &Sim, pin: Option<&str>, uid: u8) -> (XrDap, Arc<AtomicUsize>) {
    sim.load(RAM, &[uid; 12]);
    let transfers = Arc::new(AtomicUsize::new(usize::MAX));
    let link = TestLink {
        inner: sim.link(),
        transfers: transfers.clone(),
    };
    let mut d = XrDap::identify_pipelined(link, TransportKind::Tcp, 4, None).unwrap();
    d.endpoint = Some(Endpoint::Tcp {
        host: "probe.local".into(),
        expected_serial: pin.map(str::to_owned),
    });
    d.connect(&config()).unwrap();
    (d, transfers)
}

#[test]
fn tcp_flash_needs_both_an_explicit_pin_and_a_valid_uid() {
    for (pin, uid, allowed) in [
        (None, 42, false),
        (Some("other"), 42, false),
        (Some(SERIAL), 0, false),
        (Some(SERIAL), 255, false),
        (Some(SERIAL), 42, true),
    ] {
        let sim = Sim::new();
        let (mut d, _) = device(&sim, pin, uid);
        assert_eq!(d.flash_backend().is_some(), allowed);
        assert_eq!(d.identity.is_some(), uid == 42);
        assert!(d.is_halted().is_ok());
    }
}

#[test]
fn preflight_and_final_check_reject_a_changed_serial_cpuid_or_uid() {
    for changed in ["serial", "CPUID", "UID"] {
        for after in [false, true] {
            let sim = Sim::new();
            let (mut d, _) = device(&sim, Some(SERIAL), 42);
            let snapshot = d.identity.as_mut().unwrap();
            match changed {
                "serial" => snapshot.serial = "other".into(),
                "CPUID" => snapshot.cpuid ^= 1, // same core type, different revision
                _ => sim.load(RAM, &[43; 12]),
            }
            let before = sim.requests().len();
            let error = if after {
                d.flash_state = State::Programmed;
                d.finish_transaction(true).unwrap_err()
            } else {
                d.verify_flash_identity(&config()).unwrap_err()
            };
            assert!(error.to_string().contains(changed), "{error}");
            let log = sim.requests();
            assert!(log[before..]
                .iter()
                .all(|r| r[0] == 0 || (changed != "serial" && r[0] == CMD_READ)));
            assert!(d.resume().is_err());
            assert!(d.halt().is_err());
            assert!(d.flash_backend().is_none());
            assert_eq!(sim.requests().len(), log.len());
        }
    }
}

#[test]
fn invalid_image_does_not_arm_the_gate_and_active_sampling_is_refused() {
    let sim = Sim::new();
    let (mut d, _) = device(&sim, Some(SERIAL), 42);
    assert!(d
        .begin_transaction(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("Cargo.toml")
                .as_path()
        )
        .is_err());
    d.flash_state.ensure_ready().unwrap();
    d.pipeline_depth = 4; // test multi-credit firmware on the single-credit simulator
    let blocks: Vec<_> = (0..32)
        .map(|i| SampleBlock {
            addr: RAM + 4 * i,
            num_bytes: 4,
        })
        .collect();
    d.start_sampling(&blocks, 160).unwrap();
    std::thread::sleep(Duration::from_millis(10));
    let first = d.poll_samples(&mut vec![], &mut |_| {}).unwrap();
    assert_eq!(first.pending_reads, 0);
    assert!(first.backlog > 0);
    let next = d.poll_samples(&mut vec![], &mut |_| {}).unwrap();
    assert_eq!(next.pending_reads, 3);
    // A normal debug access fences the wire replies but does not consume them.
    assert_eq!(d.read_u32(xrdap::cortex::CPUID).unwrap(), xrdap_sim::CPUID);
    assert_eq!(d.window.pending(), 3);
    assert!(matches!(
        d.verify_flash_identity(&config()),
        Err(ProbeError::ProbeBusy { .. })
    ));
    d.stop_and_drain(&mut |_| {}).unwrap();
    assert_eq!(d.window.pending(), 0);
    assert!(!sim.is_sampling());
    d.verify_flash_identity(&config()).unwrap();
}

#[test]
fn lost_tcp_transfer_is_not_retried_or_reopened_and_leaves_execution_blocked() {
    let sim = Sim::new();
    let (mut d, transfers) = device(&sim, Some(SERIAL), 42);
    transfers.store(0, Ordering::SeqCst);
    // A minimal ELF32 ARM executable with one four-byte flash segment.
    let mut elf = [0u8; 88];
    elf[..7].copy_from_slice(b"\x7fELF\x01\x01\x01");
    for (i, value) in [(16, 2u16), (18, 40), (40, 52), (42, 32), (44, 1)] {
        elf[i..i + 2].copy_from_slice(&value.to_le_bytes());
    }
    for (i, value) in [
        (20, 1u32),
        (28, 52),
        (52, 1),
        (56, 84),
        (60, 0x0800_0000),
        (64, 0x0800_0000),
        (68, 4),
        (72, 4),
    ] {
        elf[i..i + 4].copy_from_slice(&value.to_le_bytes());
    }
    let path = std::env::temp_dir().join(format!("haltd-xrdap-test-{}.elf", std::process::id()));
    std::fs::write(&path, elf).unwrap();
    let prepared = d.begin_transaction(&path);
    std::fs::remove_file(&path).unwrap();
    prepared.unwrap();
    assert!(d.resume().is_err());
    // Use the checked snapshot, not a second read of the file.
    assert!(d.download(&path, &|_| {}).is_err());
    d.finish_transaction(false).unwrap();
    assert_eq!(transfers.load(Ordering::SeqCst), 1);
    assert_eq!(sim.requests().iter().filter(|r| r[0] == 2).count(), 1);
    assert!(d.reconnect(&config()).is_err());
    assert!(d.resume().is_err());
    assert!(d.step_instr().is_err());
    assert!(matches!(
        d.start_sampling(&[], 1000),
        Err(ProbeError::FlashFailed { .. })
    ));
    assert!(matches!(d.flash_state, State::Failed));
}
