//! Multi-vendor SVD resolution, remote URL planning, validation, and cached fetch.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{find_for_device_with_cache, normalize_device_name, parse, stm32_dfp_repo};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvdCandidateUrl {
    pub filename: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvdRepoSource {
    pub cache_key: String,
    pub api_url: String,
    pub raw_base_url: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SvdResolveResult {
    /// `"configured"`, `"cached"`, or `"missing"`.
    pub status: String,
    pub path: Option<String>,
    pub device: String,
    pub cache_dir: Option<String>,
    pub repos: Vec<SvdRepoSource>,
    pub direct_urls: Vec<SvdCandidateUrl>,
}

/// Official `cmsis-svd/cmsis-svd-data` vendor directory for `device` / `manufacturer`.
pub fn cmsis_svd_vendor(device: &str, manufacturer: Option<&str>) -> Option<&'static str> {
    let dev = normalize_device_name(device);
    let mfg = manufacturer.unwrap_or("").to_ascii_uppercase();
    if dev.starts_with("STM32") || mfg.contains("ST") {
        return Some("STMicro");
    }
    if dev.starts_with("NRF") || mfg.contains("NORDIC") {
        return Some("Nordic");
    }
    if dev.starts_with("LPC")
        || dev.starts_with("MIMX")
        || dev.starts_with("MK")
        || mfg.contains("NXP")
    {
        return Some("NXP");
    }
    if dev.starts_with("GD32") || mfg.contains("GIGA") {
        return Some("GigaDevice");
    }
    if dev.starts_with("RP2") || mfg.contains("RASPBERRY") {
        return Some("RaspberryPi");
    }
    if dev.starts_with("ATSAM")
        || dev.starts_with("SAM")
        || mfg.contains("MICROCHIP")
        || mfg.contains("ATMEL")
    {
        return Some("Microchip");
    }
    if dev.starts_with("TM4C") || dev.starts_with("MSP432") || mfg.contains("TEXAS") {
        return Some("TexasInstruments");
    }
    None
}

pub fn apply_mirror_prefix(raw_url: &str, mirror_prefix: Option<&str>) -> String {
    let prefix = mirror_prefix.unwrap_or("").trim().trim_end_matches('/');
    if prefix.is_empty() {
        raw_url.to_owned()
    } else {
        format!("{prefix}/{raw_url}")
    }
}

pub fn repo_sources_for_device(device: &str, manufacturer: Option<&str>) -> Vec<SvdRepoSource> {
    let mut repos = Vec::new();
    if let Some(dfp) = stm32_dfp_repo(device) {
        repos.push(SvdRepoSource {
            cache_key: format!("Open-CMSIS-Pack__{dfp}"),
            api_url: format!(
                "https://api.github.com/repos/Open-CMSIS-Pack/{dfp}/contents/CMSIS/SVD"
            ),
            raw_base_url: format!(
                "https://raw.githubusercontent.com/Open-CMSIS-Pack/{dfp}/main/CMSIS/SVD"
            ),
        });
    }
    if let Some(vendor) = cmsis_svd_vendor(device, manufacturer) {
        repos.push(SvdRepoSource {
            cache_key: format!("cmsis-svd__{vendor}"),
            api_url: format!(
                "https://api.github.com/repos/cmsis-svd/cmsis-svd-data/contents/data/{vendor}"
            ),
            raw_base_url: format!(
                "https://raw.githubusercontent.com/cmsis-svd/cmsis-svd-data/main/data/{vendor}"
            ),
        });
    }
    repos
}

pub fn direct_candidate_urls(
    device: &str,
    manufacturer: Option<&str>,
    mirror_prefix: Option<&str>,
) -> Vec<SvdCandidateUrl> {
    let dev = normalize_device_name(device);
    let mut stems = Vec::new();
    if dev.starts_with("STM32") {
        if dev.len() >= 9 {
            let p9 = &dev[..9];
            stems.push(p9.to_owned());
            stems.push(format!("{p9}xx"));
            if let (Some(p7), Some(last)) = (p9.get(..7), p9.chars().last()) {
                stems.push(format!("{p7}x{last}"));
            }
        }
        if dev.len() >= 7 {
            stems.push(format!("{}xx", &dev[..7]));
        }
    } else if dev.len() >= 4 {
        stems.push(dev.clone());
        let alpha_num: String = dev
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .chain(
                dev.chars()
                    .skip_while(|c| c.is_ascii_alphabetic())
                    .take_while(|c| c.is_ascii_digit()),
            )
            .collect();
        if !alpha_num.is_empty() && alpha_num != dev {
            stems.push(alpha_num.clone());
            stems.push(format!("{alpha_num}xx"));
        }
    }

    let mut out = Vec::new();
    if let Some(dfp) = stm32_dfp_repo(device) {
        for stem in &stems {
            let filename = format!("{stem}.svd");
            let raw = format!(
                "https://raw.githubusercontent.com/Open-CMSIS-Pack/{dfp}/main/CMSIS/SVD/{filename}"
            );
            out.push(SvdCandidateUrl {
                filename,
                url: apply_mirror_prefix(&raw, mirror_prefix),
            });
        }
    }
    if let Some(vendor) = cmsis_svd_vendor(device, manufacturer) {
        for stem in &stems {
            let filename = format!("{stem}.svd");
            let raw = format!(
                "https://raw.githubusercontent.com/cmsis-svd/cmsis-svd-data/main/data/{vendor}/{filename}"
            );
            out.push(SvdCandidateUrl {
                filename,
                url: apply_mirror_prefix(&raw, mirror_prefix),
            });
        }
    }
    out
}

pub fn is_valid_svd_xml(xml: &str) -> bool {
    let head_len = xml.len().min(1024);
    let head = xml[..head_len].trim_start().to_ascii_lowercase();
    if head.is_empty() || head.starts_with("<!doctype html") || head.starts_with("<html") {
        return false;
    }
    xml.contains("<device") && xml.contains("<peripherals>") && xml.contains("<name>")
}

pub fn resolve_svd(
    device: &str,
    configured_svd: Option<&Path>,
    manufacturer: Option<&str>,
    mirror_prefix: Option<&str>,
    cache_root: Option<&Path>,
) -> SvdResolveResult {
    let (status, path) = if let Some(cfg) = configured_svd.filter(|p| p.is_file()) {
        (
            "configured".to_owned(),
            Some(cfg.to_string_lossy().into_owned()),
        )
    } else if let Some(cached) = find_for_device_with_cache(device, cache_root) {
        (
            "cached".to_owned(),
            Some(cached.to_string_lossy().into_owned()),
        )
    } else {
        ("missing".to_owned(), None)
    };
    SvdResolveResult {
        status,
        path,
        device: device.to_owned(),
        cache_dir: cache_root.map(|r| r.join("svd").join("files").to_string_lossy().into_owned()),
        repos: repo_sources_for_device(device, manufacturer),
        direct_urls: direct_candidate_urls(device, manufacturer, mirror_prefix),
    }
}

/// Download and validate an official SVD via system `curl`, honoring mirror prefix & vendor map.
pub fn fetch_with_options(
    device: &str,
    manufacturer: Option<&str>,
    mirror_prefix: Option<&str>,
    force_refresh: bool,
    cache_root: &Path,
) -> Option<PathBuf> {
    if !force_refresh {
        if let Some(local) = find_for_device_with_cache(device, Some(cache_root)) {
            return Some(local);
        }
    }
    let files_dir = cache_root.join("svd").join("files");
    std::fs::create_dir_all(&files_dir).ok()?;
    for cand in direct_candidate_urls(device, manufacturer, mirror_prefix) {
        let output = std::process::Command::new("curl")
            .args([
                "-fsSL",
                "--connect-timeout",
                "4",
                "--max-time",
                "12",
                &cand.url,
            ])
            .output()
            .ok()?;
        if !output.status.success() {
            continue;
        }
        let Ok(xml) = String::from_utf8(output.stdout) else {
            continue;
        };
        if !is_valid_svd_xml(&xml) || parse(&xml).is_err() {
            continue;
        }
        let tmp = files_dir.join(format!("{}.part.{}", cand.filename, std::process::id()));
        let dest = files_dir.join(&cand.filename);
        if std::fs::write(&tmp, xml.as_bytes()).is_ok() && std::fs::rename(&tmp, &dest).is_ok() {
            return Some(dest);
        }
        let _ = std::fs::remove_file(&tmp);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_vendors_mirrors_and_validates_xml() {
        assert_eq!(cmsis_svd_vendor("STM32H723VG", None), Some("STMicro"));
        assert_eq!(
            cmsis_svd_vendor("nRF52840_xxAA", Some("Nordic")),
            Some("Nordic")
        );
        assert_eq!(cmsis_svd_vendor("RP2040", None), Some("RaspberryPi"));
        assert_eq!(cmsis_svd_vendor("GD32F303CC", None), Some("GigaDevice"));
        assert_eq!(
            apply_mirror_prefix(
                "https://raw.githubusercontent.com/a/b.svd",
                Some("https://mirror.example.com/")
            ),
            "https://mirror.example.com/https://raw.githubusercontent.com/a/b.svd"
        );
        let urls = direct_candidate_urls("STM32H723VG", None, None);
        assert!(urls.iter().any(|u| {
            u.filename == "STM32H723.svd"
                && u.url
                    == "https://raw.githubusercontent.com/Open-CMSIS-Pack/STM32H7xx_DFP/main/CMSIS/SVD/STM32H723.svd"
        }));
        assert!(!is_valid_svd_xml("<!DOCTYPE html><html>404</html>"));
        assert!(is_valid_svd_xml(
            "<device><name>STM32H723</name><peripherals></peripherals></device>"
        ));
    }

    #[test]
    fn resolve_svd_distinguishes_configured_cached_and_missing() {
        let tmp = std::env::temp_dir().join(format!("haltd-svd-res-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let files_dir = tmp.join("svd").join("files");
        std::fs::create_dir_all(&files_dir).unwrap();
        let cached = files_dir.join("STM32G474xx.svd");
        std::fs::write(
            &cached,
            "<device><name>G4</name><peripherals></peripherals></device>",
        )
        .unwrap();

        let hit = resolve_svd("STM32G474RE", None, None, None, Some(&tmp));
        assert_eq!(hit.status, "cached");
        assert_eq!(hit.path.as_deref(), Some(cached.to_string_lossy().as_ref()));

        let configured = tmp.join("custom.svd");
        std::fs::write(&configured, "<device/>").unwrap();
        let cfg_hit = resolve_svd("STM32G474RE", Some(&configured), None, None, Some(&tmp));
        assert_eq!(cfg_hit.status, "configured");

        let miss = resolve_svd("UNKNOWN_CHIP", None, None, None, Some(&tmp));
        assert_eq!(miss.status, "missing");
        assert!(miss.path.is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
