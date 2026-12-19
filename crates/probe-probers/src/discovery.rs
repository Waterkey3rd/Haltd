//! Keep the exact driver, USB interface and raw serial from the passive scan.
//! Never fall back to Lister::open, which would try unrelated drivers.
use probe_api::{
    ConnectCfg, ProbeDescriptor, ProbeError, ProbeInfo, ProbeKind, Result, TransportKind,
};
use probe_rs::probe::{
    blackmagic::BlackMagicProbeFactory,
    jlink::JLinkFactory,
    list::{Accessibility, Lister, ProbeListItem},
    sifliuart::SifliUartFactory,
    DebugProbeSelector,
};

use crate::ProbeRs;
use probe_rs::probe::{cmsisdap::CmsisDapFactory, stlink::StLinkFactory, DebugProbeInfo};

#[derive(Clone, Debug)]
pub struct Candidate {
    descriptor: ProbeDescriptor,
    info: DebugProbeInfo,
}

pub fn list() -> Vec<Candidate> {
    Lister::new()
        .list_all_with_access()
        .into_iter()
        .map(Candidate::from)
        .collect()
}

impl Candidate {
    pub fn descriptor(&self) -> &ProbeDescriptor {
        &self.descriptor
    }
    pub fn into_descriptor(self) -> ProbeDescriptor {
        self.descriptor
    }
    pub fn interface(&self) -> Option<u8> {
        self.info.interface
    }

    /// Check the driver and any pending target switch before releasing the
    /// prior session. No probe or target handle is acquired by preflight.
    pub fn prepare(
        self,
        switching_to: Option<&ConnectCfg>,
    ) -> Result<impl FnOnce() -> Result<ProbeRs>> {
        if self.descriptor.kind != ProbeKind::ProbeRs
            || !(self.info.is_probe_type::<StLinkFactory>()
                || (self.info.is_probe_type::<CmsisDapFactory>() && !self.info.is_hid_interface))
        {
            return Err(ProbeError::Unsupported(format!(
                "probe-rs driver for {}",
                self.info.identifier
            )));
        }
        if let Some(cfg) = switching_to {
            crate::resolve(cfg)?;
        }
        Ok(move || self.open())
    }

    fn open(self) -> Result<ProbeRs> {
        let d = self.descriptor;
        let probe = self
            .info
            .open()
            .map_err(|e| crate::error::open(&d.selector, e))?;
        // Neither CMSIS-DAP nor ST-Link exposes a second serial query on Probe.
        // The factory matched this selector (including serial) during open.
        let info = ProbeInfo {
            kind: d.kind,
            transport: d.transport,
            product: probe.get_name(),
            serial: d.serial,
            vid: d.vid,
            pid: d.pid,
            ..ProbeInfo::default()
        };
        Ok(ProbeRs::opened(probe, info))
    }
}

impl From<ProbeListItem> for Candidate {
    fn from(item: ProbeListItem) -> Self {
        let info = item.info;
        let (vid, pid) = (info.vendor_id, info.product_id);
        let kind = if (vid, pid) == (0x1d50, 0x6199)
            || info.identifier.to_ascii_uppercase().contains("XR-DAP")
        {
            ProbeKind::XrDap
        } else if info.is_probe_type::<JLinkFactory>() {
            ProbeKind::JLink
        } else {
            ProbeKind::ProbeRs
        };
        let transport = if info.is_probe_type::<BlackMagicProbeFactory>()
            || info.is_probe_type::<SifliUartFactory>()
        {
            TransportKind::Serial
        } else {
            TransportKind::Usb
        };
        let mut serial = info
            .serial_number
            .clone()
            .filter(|s| !s.trim().trim_matches('0').is_empty());
        if kind == ProbeKind::JLink {
            // SEGGER USB strings can be zero padded. The DLL takes a non-zero u32.
            serial = serial
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|&sn| sn != 0)
                .map(|sn| sn.to_string());
        }
        let selector = if kind == ProbeKind::XrDap {
            serial
                .as_ref()
                .map(|sn| format!("usb:{sn}"))
                .unwrap_or_default()
        } else if kind == ProbeKind::JLink {
            serial.clone().unwrap_or_default()
        } else {
            let id = format!("{vid:04x}:{pid:04x}");
            match &serial {
                Some(sn) => format!("{id}:{sn}"),
                None => id,
            }
        };
        let descriptor = ProbeDescriptor {
            kind,
            transport,
            product: info.identifier.clone(),
            selector,
            serial,
            vid: Some(vid),
            pid: Some(pid),
            busy: None,
            permission_denied: item.accessibility == Accessibility::PermissionDenied,
        };
        Self { descriptor, info }
    }
}

pub fn matches_selector(p: &ProbeDescriptor, raw: &str) -> bool {
    if p.kind == ProbeKind::JLink {
        return raw
            .parse::<u32>()
            .is_ok_and(|sn| p.selector == sn.to_string());
    }
    if p.kind == ProbeKind::XrDap && !raw.is_empty() && raw == p.selector {
        return true;
    }
    if p.serial.as_deref() == Some(raw) {
        return true;
    }
    raw.parse::<DebugProbeSelector>().is_ok_and(|id| {
        id.interface.is_none()
            && p.vid == Some(id.vendor_id)
            && p.pid == Some(id.product_id)
            && (id.serial_number.is_none() || id.serial_number == p.serial)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_preserves_driver_and_only_accepts_supported_interfaces() {
        let item = |driver: &'static dyn probe_rs::probe::ProbeFactory, hid| {
            Candidate::from(ProbeListItem::accessible(DebugProbeInfo::new(
                "fixture",
                0x1234,
                0x5678,
                Some("0123".into()),
                driver,
                Some(2),
                hid,
            )))
        };
        let cfg = ConnectCfg {
            device: "STM32F103C8".into(),
            ..Default::default()
        };
        let dap = item(&CmsisDapFactory, false);
        assert_eq!(dap.interface(), Some(2));
        assert_eq!(dap.descriptor().selector, "1234:5678:0123");
        assert!(dap.clone().prepare(Some(&cfg)).is_ok());
        assert!(item(&StLinkFactory, false).prepare(Some(&cfg)).is_ok());
        assert!(item(&CmsisDapFactory, true).prepare(None).is_err());
        assert!(item(&JLinkFactory, false).prepare(None).is_err());
        assert!(dap
            .prepare(Some(&ConnectCfg {
                device: "STM32".into(),
                ..cfg
            }))
            .is_err());
        let xr = Candidate::from(ProbeListItem::accessible(DebugProbeInfo::new(
            "CMSIS-DAP",
            0x1d50,
            0x6199,
            None,
            &CmsisDapFactory,
            None,
            false,
        )));
        assert!(xr.prepare(None).is_err());
    }
}
