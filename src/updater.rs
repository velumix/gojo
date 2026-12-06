use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::cmp::Ordering as CmpOrdering;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::platform;

pub const DEFAULT_REPO: &str = "velumix/gojo";
pub const DEFAULT_API_BASE: &str = "https://api.github.com";

#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    pub name: String,
    #[serde(rename = "browser_download_url")]
    pub download_url: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub size: u64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Release {
    #[serde(default)]
    pub tag_name: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub name: String,
    #[allow(dead_code)]
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone)]
pub struct CheckResult {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub release: Release,
    pub selected_asset: Option<Asset>,
    pub asset_mode: String, // "binary" or "installer"
    pub checksum_asset: Option<Asset>,
}

#[derive(Debug, Clone)]
pub struct ApplyResult {
    pub previous_version: String,
    pub new_version: String,
    pub asset_name: String,
    pub mode: String,
    pub target_path: String,
    pub checksum_ok: bool,
}

pub struct UpdaterClient {
    pub repo: String,
    pub api_base: String,
    pub user_agent: String,
}

impl UpdaterClient {
    pub fn new(current_version: &str) -> Self {
        Self {
            repo: DEFAULT_REPO.into(),
            api_base: DEFAULT_API_BASE.into(),
            user_agent: format!("gojo/{}", normalize_version(current_version)),
        }
    }

    fn agent(timeout: Duration) -> ureq::Agent {
        let cfg = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build();
        cfg.into()
    }

    pub fn check(&self, current_version: &str) -> Result<CheckResult, String> {
        let url = format!(
            "{}/repos/{}/releases/latest",
            self.api_base.trim_end_matches('/'),
            self.repo
        );
        let agent = Self::agent(Duration::from_secs(15));
        let mut req = agent
            .get(&url)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", &self.user_agent);

        if let Ok(tok) = std::env::var("GITHUB_TOKEN") {
            let t = tok.trim();
            if !t.is_empty() {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
        }

        let mut resp = req
            .call()
            .map_err(|e| format!("check GitHub releases: {e}"))?;
        let status = resp.status().as_u16();
        if status == 404 {
            let norm = normalize_version(current_version);
            return Ok(CheckResult {
                current_version: norm.clone(),
                latest_version: norm,
                update_available: false,
                release: Release::default(),
                selected_asset: None,
                asset_mode: String::new(),
                checksum_asset: None,
            });
        }
        if status != 200 {
            let body = resp.body_mut().read_to_string().unwrap_or_default();
            return Err(format!("GitHub API returned HTTP {status}: {}", body.trim()));
        }

        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|e| format!("read GitHub release body: {e}"))?;
        let rel: Release =
            serde_json::from_str(&body).map_err(|e| format!("decode GitHub release: {e}"))?;

        let curr = normalize_version(current_version);
        let latest = normalize_version(&rel.tag_name);
        let (selected_asset, asset_mode, checksum_asset) = select_assets(&rel.assets);

        Ok(CheckResult {
            current_version: curr.clone(),
            latest_version: latest.clone(),
            update_available: !rel.draft
                && !rel.prerelease
                && compare_versions(&latest, &curr) == CmpOrdering::Greater,
            release: rel,
            selected_asset,
            asset_mode,
            checksum_asset,
        })
    }

    pub fn apply(&self, check: &CheckResult, target_exe: Option<&Path>) -> Result<ApplyResult, String> {
        let asset = check.selected_asset.as_ref().ok_or_else(|| {
            format!(
                "release {} has no Windows Gojo binary or installer asset",
                check.release.tag_name
            )
        })?;
        let target = match target_exe {
            Some(p) => p.to_path_buf(),
            None => std::env::current_exe().map_err(|e| format!("resolve current exe: {e}"))?,
        };

        let tmp_dir = std::env::temp_dir().join(format!(
            "gojo-update-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        ));
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("create temp dir: {e}"))?;
        let downloaded_path = tmp_dir.join(
            Path::new(&asset.name)
                .file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("gojo.exe")),
        );

        let dl_res = self.download_to_file(&asset.download_url, &downloaded_path);
        if let Err(e) = dl_res {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(format!("download {}: {e}", asset.name));
        }

        let mut checksum_ok = false;
        if let Some(cs_asset) = &check.checksum_asset {
            match self.fetch_expected_sha256(&cs_asset.download_url, &asset.name) {
                Ok(Some(expected)) => {
                    let actual = file_sha256(&downloaded_path)?;
                    if !actual.eq_ignore_ascii_case(&expected) {
                        let _ = fs::remove_dir_all(&tmp_dir);
                        return Err(format!(
                            "SHA-256 mismatch for {}: got {actual}, want {expected}",
                            asset.name
                        ));
                    }
                    checksum_ok = true;
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = fs::remove_dir_all(&tmp_dir);
                    return Err(format!("fetch checksum: {e}"));
                }
            }
        }

        if let Err(e) = verify_pe_header(&downloaded_path) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(format!("verify downloaded executable: {e}"));
        }

        let res = ApplyResult {
            previous_version: check.current_version.clone(),
            new_version: check.latest_version.clone(),
            asset_name: asset.name.clone(),
            mode: check.asset_mode.clone(),
            target_path: target.display().to_string(),
            checksum_ok,
        };

        match check.asset_mode.as_str() {
            "binary" => {
                let rep = replace_executable(&target, &downloaded_path);
                let _ = fs::remove_dir_all(&tmp_dir);
                rep?;
                Ok(res)
            }
            "installer" => {
                platform::hidden_command(&downloaded_path.display().to_string())
                    .args([
                        "/VERYSILENT",
                        "/SUPPRESSMSGBOXES",
                        "/NORESTART",
                        "/CLOSEAPPLICATIONS",
                    ])
                    .spawn()
                    .map_err(|e| format!("launch silent installer: {e}"))?;
                Ok(res)
            }
            other => {
                let _ = fs::remove_dir_all(&tmp_dir);
                Err(format!("unsupported update asset mode {other:?}"))
            }
        }
    }

    fn download_to_file(&self, url: &str, dst: &Path) -> Result<(), String> {
        let agent = Self::agent(Duration::from_secs(180));
        let mut req = agent.get(url).header("User-Agent", &self.user_agent);
        if let Ok(tok) = std::env::var("GITHUB_TOKEN") {
            let t = tok.trim();
            if !t.is_empty() {
                req = req.header("Authorization", &format!("Bearer {t}"));
            }
        }
        let mut resp = req.call().map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(format!("download returned HTTP {status}"));
        }
        let mut out = File::create(dst).map_err(|e| e.to_string())?;
        let mut reader = resp.body_mut().as_reader();
        io::copy(&mut reader, &mut out).map_err(|e| e.to_string())?;
        out.sync_all().map_err(|e| e.to_string())
    }

    fn fetch_expected_sha256(&self, url: &str, asset_name: &str) -> Result<Option<String>, String> {
        let agent = Self::agent(Duration::from_secs(20));
        let mut resp = agent
            .get(url)
            .header("User-Agent", &self.user_agent)
            .call()
            .map_err(|e| e.to_string())?;
        if resp.status().as_u16() != 200 {
            return Err(format!("checksum download returned HTTP {}", resp.status().as_u16()));
        }
        let text = resp.body_mut().read_to_string().map_err(|e| e.to_string())?;
        let want_lower = asset_name.to_ascii_lowercase();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() == 1 && fields[0].len() == 64 {
                return Ok(Some(fields[0].to_string()));
            }
            if fields.len() >= 2 && fields[0].len() == 64 {
                let file_field = fields[fields.len() - 1]
                    .trim_start_matches('*')
                    .to_ascii_lowercase();
                let base = Path::new(&file_field)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(file_field);
                if base == want_lower {
                    return Ok(Some(fields[0].to_string()));
                }
            }
        }
        Ok(None)
    }
}

pub fn cleanup_old_binary() {
    if let Ok(exe) = std::env::current_exe() {
        let s = exe.display().to_string();
        let _ = fs::remove_file(format!("{s}.old"));
        let _ = fs::remove_file(format!("{s}.new"));
    }
}

pub fn file_sha256(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

pub fn verify_pe_header(path: &Path) -> Result<(), String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut hdr = [0u8; 2];
    f.read_exact(&mut hdr)
        .map_err(|_| "downloaded file is truncated".to_string())?;
    if hdr != [b'M', b'Z'] {
        return Err("downloaded file is not a valid Windows executable (missing MZ header)".into());
    }
    Ok(())
}

pub fn replace_executable(target: &Path, downloaded: &Path) -> Result<(), String> {
    let base = target.display().to_string();
    let new_path = PathBuf::from(format!("{base}.new"));
    let old_path = PathBuf::from(format!("{base}.old"));

    fs::copy(downloaded, &new_path).map_err(|e| format!("stage updated binary: {e}"))?;
    let _ = fs::remove_file(&old_path);

    let had_orig = target.exists();
    if had_orig {
        if let Err(e) = fs::rename(target, &old_path) {
            let _ = fs::remove_file(&new_path);
            return Err(format!("move current binary aside: {e}"));
        }
    }
    if let Err(e) = fs::rename(&new_path, target) {
        if had_orig {
            let _ = fs::rename(&old_path, target);
        }
        let _ = fs::remove_file(&new_path);
        return Err(format!("install updated binary: {e}"));
    }
    Ok(())
}

fn select_assets(assets: &[Asset]) -> (Option<Asset>, String, Option<Asset>) {
    let mut binary_candidate: Option<Asset> = None;
    let mut installer_candidate: Option<Asset> = None;
    for a in assets {
        let lower = a.name.to_ascii_lowercase();
        if lower == "gojo-windows-amd64.exe"
            || lower == "gojo_windows_amd64.exe"
            || lower == "gojo.exe"
        {
            binary_candidate = Some(a.clone());
        } else if lower.ends_with(".exe") && lower.contains("setup") {
            installer_candidate = Some(a.clone());
        }
    }
    let (selected, mode) = if let Some(b) = binary_candidate {
        (Some(b), "binary".to_string())
    } else if let Some(i) = installer_candidate {
        (Some(i), "installer".to_string())
    } else {
        (None, String::new())
    };
    let checksum = selected.as_ref().and_then(|sel| {
        let sidecar = format!("{}.sha256", sel.name.to_ascii_lowercase());
        assets
            .iter()
            .find(|a| {
                let l = a.name.to_ascii_lowercase();
                l == sidecar || l == "checksums.txt" || l == "sha256sums.txt"
            })
            .cloned()
    });
    (selected, mode, checksum)
}

pub fn normalize_version(v: &str) -> String {
    v.trim()
        .trim_start_matches('v')
        .trim_start_matches('V')
        .to_string()
}

pub fn compare_versions(a: &str, b: &str) -> CmpOrdering {
    let a = normalize_version(a);
    let b = normalize_version(b);
    let (a_core, a_pre) = a.split_once('-').unwrap_or((&a, ""));
    let (b_core, b_pre) = b.split_once('-').unwrap_or((&b, ""));

    let a_nums: Vec<u64> = a_core
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();
    let b_nums: Vec<u64> = b_core
        .split('.')
        .map(|p| p.parse::<u64>().unwrap_or(0))
        .collect();

    let max_len = a_nums.len().max(b_nums.len());
    for i in 0..max_len {
        let av = a_nums.get(i).copied().unwrap_or(0);
        let bv = b_nums.get(i).copied().unwrap_or(0);
        match av.cmp(&bv) {
            CmpOrdering::Equal => continue,
            ord => return ord,
        }
    }
    match (a_pre.is_empty(), b_pre.is_empty()) {
        (true, false) => CmpOrdering::Greater,
        (false, true) => CmpOrdering::Less,
        _ => a_pre.cmp(b_pre),
    }
}

pub fn format_check(res: &CheckResult) -> String {
    if !res.update_available {
        return format!(
            "Gojo is up to date (v{}, latest on GitHub: v{})",
            res.current_version, res.latest_version
        );
    }
    let asset_info = match &res.selected_asset {
        Some(a) => format!("{} ({})", a.name, res.asset_mode),
        None => "no Windows asset attached".into(),
    };
    format!(
        "Update available: v{} -> v{} [{}]\nRelease: {}",
        res.current_version, res.latest_version, asset_info, res.release.html_url
    )
}

pub fn format_apply(res: &ApplyResult) -> String {
    let note = if res.mode == "installer" {
        "launched silent Windows installer"
    } else {
        "updated binary in place"
    };
    let cs = if res.checksum_ok {
        ", SHA-256 verified"
    } else {
        ""
    };
    format!(
        "Updated Gojo v{} -> v{} ({}, {}{}) at {}",
        res.previous_version, res.new_version, res.asset_name, note, cs, res.target_path
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison() {
        assert_eq!(compare_versions("v0.3.0", "0.2.0"), CmpOrdering::Greater);
        assert_eq!(compare_versions("0.2.0", "0.2.0"), CmpOrdering::Equal);
        assert_eq!(compare_versions("0.3.0", "0.3.0-rc1"), CmpOrdering::Greater);
        assert_eq!(compare_versions("0.2.9", "0.10.0"), CmpOrdering::Less);
    }

    #[test]
    fn pe_header_validation() {
        let dir = std::env::temp_dir().join(format!("gojo-pe-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let good = dir.join("good.exe");
        let bad = dir.join("bad.exe");
        fs::write(&good, b"MZ\x90\x00test").unwrap();
        fs::write(&bad, b"NOTPE").unwrap();
        assert!(verify_pe_header(&good).is_ok());
        assert!(verify_pe_header(&bad).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
