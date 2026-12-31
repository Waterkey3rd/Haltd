//! Actor-only fixture extensions: flash verifier, delayed ACKs and actual HSS drain.
use std::path::{Path, PathBuf};

use probe_api::{
    DownloadStats, FlashBackend, HardwareSampler, Progress, SampleBlock, SampleCaps, SampleFrame,
    SamplePollStats,
};

use super::*;

impl Observed {
    pub(super) fn phase(&self, name: &'static str) {
        if self.reload {
            self.injection.lock().unwrap().phases.push(name);
        }
    }
}

impl FlashBackend for Observed {
    fn begin_transaction(&mut self, _: &Path) -> Result<()> {
        self.phase("begin");
        self.fail(Fault::Begin)
    }

    fn download(&mut self, path: &Path, progress: &dyn Fn(Progress)) -> Result<DownloadStats> {
        self.phase("program");
        let stats = self.record().download(path, progress)?;
        let db = SymbolDb::load(path, &LoadOptions::default()).unwrap();
        for (addr, bytes) in db.flash_sections().unwrap() {
            self.record().write_mem(addr, bytes, AccessWidth::Auto)?;
        }
        self.at(Point::Program);
        self.fail(Fault::Download)?;
        Ok(stats)
    }

    fn finish_transaction(&mut self, ok: bool) -> Result<()> {
        self.phase(if ok { "finish" } else { "abort" });
        self.at(Point::Finish);
        self.fail(Fault::Finish)
    }
}

impl HardwareSampler for Observed {
    fn sample_caps(&mut self) -> Result<SampleCaps> {
        self.phase("caps");
        self.fail(Fault::Bind)?;
        self.record().hardware_sampler().unwrap().sample_caps()
    }
    fn start_sampling(&mut self, blocks: &[SampleBlock], period: u32) -> Result<()> {
        self.phase("stream");
        self.injection.lock().unwrap().streams.push(blocks[0].addr);
        self.record()
            .hardware_sampler()
            .unwrap()
            .start_sampling(blocks, period)?;
        if blocks[0].addr != PID {
            self.at(Point::Rebind);
        }
        self.fail(Fault::Sampling)
    }
    fn poll_samples(
        &mut self,
        scratch: &mut Vec<u8>,
        emit: &mut dyn FnMut(SampleFrame<'_>),
    ) -> Result<SamplePollStats> {
        self.record()
            .hardware_sampler()
            .unwrap()
            .poll_samples(scratch, emit)
    }
    fn stop_sampling(&mut self) -> Result<()> {
        self.phase("drain");
        self.at(Point::Drain);
        self.record().hardware_sampler().unwrap().stop_sampling()?;
        self.fail(Fault::Drain)
    }
}

impl Rig {
    pub fn input_image(&self) -> PathBuf {
        self._tmp.path().join("step.elf")
    }

    pub fn reload_pair(plan: &[Point]) -> Option<(Self, PathBuf)> {
        let rig = Self::build(plan, "leaf", None, false, true, None)?;
        let image = rig._tmp.path().join("next.elf");
        let status = Command::new("arm-none-eabi-gcc")
            .args([
                "-mcpu=cortex-m3",
                "-mthumb",
                "-O2",
                "-gdwarf-5",
                "-nostdlib",
                "-Wl,-e,entry",
                "-Wl,-Ttext=0x08002000",
                "-fno-toplevel-reorder",
                "-Wl,-Tbss=0x20000200",
            ])
            .arg(rig._tmp.path().join("step.c"))
            .arg("-o")
            .arg(&image)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(rig.injection.lock().unwrap().streams, [PID]);
        Some((rig, image))
    }
}
