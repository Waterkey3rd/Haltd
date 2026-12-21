//! Probe management is independent of project configuration and daemon attach.
use crate::cli_error::CliError;
use clap::Subcommand;
use serde_json::json;
use server::probe_factory::{WifiReport, WifiSelector};

#[derive(Subcommand)]
pub(crate) enum XrdapCommand {
    /// Read local Wi-Fi diagnostics. No network discovery or credential changes.
    #[command(subcommand)]
    Wifi(WifiCommand),
}

#[derive(Subcommand)]
pub(crate) enum WifiCommand {
    /// Read capabilities and link state. An IP address does not prove authentication.
    Status {
        /// Exact usb:<serial> or serial:<port> (Espressif USB Serial/JTAG 303A:1001).
        #[arg(long)]
        selector: WifiSelector,
    },
}

pub(crate) fn run(command: XrdapCommand, json: bool) -> Result<(), CliError> {
    let XrdapCommand::Wifi(WifiCommand::Status { selector }) = command;
    println!("{}", render(&selector.status()?, json));
    Ok(())
}

fn render(report: &WifiReport, json: bool) -> String {
    if json {
        return json!({
            "serial": report.serial,
            "firmware": report.firmware,
            "vendorVersion": report.vendor_version,
            "controlPort": report.control_port,
            "wifiSupported": report.status.is_some(),
            "status": report.status.as_ref().map(|s| json!({
                "started": s.started,
                "connected": s.connected,
                "ip": s.ip,
                "rssiDbm": s.rssi_dbm,
                "authentication": "unknown",
                "resetReason": s.reset_reason,
                "resetText": s.reset_text,
                "nvsRebuilt": s.nvs_rebuilt,
            })),
        })
        .to_string();
    }

    let header = format!(
        "XR-DAP serial={:?} firmware={:?} vendorVersion={} controlPort={}",
        report.serial,
        report.firmware.as_deref().unwrap_or("unknown"),
        report.vendor_version,
        report.control_port,
    );
    let Some(s) = &report.status else {
        return format!("{header}\nWi-Fi not supported by this firmware");
    };
    let signal = match (s.ip, s.rssi_dbm) {
        (Some(ip), Some(rssi)) => format!(" IP={ip} RSSI={rssi} dBm"),
        _ => String::new(),
    };
    format!(
        "{header}\nWi-Fi started={} connected={}{signal} authentication=unknown\nreset={} ({}) nvsRebuilt={}",
        s.started, s.connected, s.reset_text, s.reset_reason, s.nvs_rebuilt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;
    use serde_json::Value;
    use server::probe_factory::WifiLink;

    #[test]
    fn only_explicit_local_status_is_registered() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["haltd", "probe", "xrdap", "wifi"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
        };
        for valid in ["usb:SN", "serial:/dev/ttyACM0", "serial:COM3"] {
            assert!(
                parse(&["status", "--selector", valid, "--json"])
                    .unwrap()
                    .json
            );
        }
        for invalid in [
            "auto", "SN", "usb:", "usb: sn", "serial:", "tcp:host", "mdns:SN",
        ] {
            assert!(parse(&["status", "--selector", invalid]).is_err());
        }
        for verb in ["set", "clear"] {
            assert!(parse(&[verb, "--selector", "usb:SN"]).is_err());
        }
        assert!(parse(&["status"]).is_err());
    }

    #[test]
    fn status_never_infers_authentication_or_port_reachability() {
        let mut report = WifiReport {
            serial: "SN".into(),
            firmware: None,
            vendor_version: 2,
            control_port: false,
            status: None,
        };
        let parse = |r: &WifiReport| serde_json::from_str::<Value>(&render(r, true)).unwrap();
        let unsupported = parse(&report);
        assert_eq!(unsupported["wifiSupported"], false);
        assert!(unsupported["status"].is_null());
        assert!(render(&report, false).contains("not supported"));

        report.status = Some(WifiLink {
            started: true,
            connected: true,
            ip: Some([192, 0, 2, 1].into()),
            rssi_dbm: Some(-51),
            reset_reason: 5,
            reset_text: "brownout",
            nvs_rebuilt: false,
        });
        let online = parse(&report);
        assert_eq!(online["wifiSupported"], true);
        let status = &online["status"];
        assert_eq!(status["authentication"], "unknown");
        assert_eq!(status["ip"], "192.0.2.1");
        assert_eq!(status["rssiDbm"], -51);
        assert!(status.get("ssid").is_none());
        assert!(status.get("reachable").is_none());
        let text = render(&report, false);
        assert!(text.contains("authentication=unknown"));
        assert!(text.contains("brownout (5)"));
    }
}
