//! Polar.sh License Manager with Windows DPAPI-sealed local cache and offline grace period.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{LocalFree, HLOCAL};
use windows::Win32::Security::Cryptography::{
    CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_VALUE_TYPE,
};

/// Default Polar.sh Customer Portal API base (override via DW_POLAR_API_BASE env var for sandbox).
pub const DEFAULT_POLAR_API_BASE: &str = "https://api.polar.sh";
/// Public Polar.sh Organization ID (override via DW_POLAR_ORG_ID env var).
pub const DEFAULT_POLAR_ORG_ID: &str = "6eb1ebf3-883a-4a33-b19a-f37848f699b8";
/// Public Polar.sh Checkout URL for Dynamic Windows Pro ($3.99 one-time).
pub const DEFAULT_POLAR_CHECKOUT_URL: &str = "https://buy.polar.sh/polar_cl_p7BMQ7eu4USOVzomFJ8CGQ35DTfjfelDwtjVT2qBOXt";
/// Offline grace period before requiring online re-validation (14 days in milliseconds).
const OFFLINE_GRACE_MS: u64 = 14 * 24 * 60 * 60 * 1000;
/// Compiled-in entropy salt bound to DPAPI sealing.
const DPAPI_ENTROPY: &[u8] = b"DW-PRO-LICENSE-SEAL-V1::8f9e2b7a";
/// One-way machine fingerprint hashes automatically granted Creator Pro access.
const CREATOR_MACHINE_HASHES: &[&str] = &["1405e6785816998f3f9854362972ded4"];

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SealedLicenseRecord {
    key: String,
    activation_id: String,
    machine_hash: String,
    status: String,
    last_verified_ms: u64,
    activated_at_ms: u64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn fnv1a_hex(input: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in input.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let mut hash2: u64 = 0x84222325cbf29ce4;
    for b in input.as_bytes().iter().rev() {
        hash2 ^= *b as u64;
        hash2 = hash2.wrapping_mul(0x100000001b3);
    }
    format!("{:016x}{:016x}", hash, hash2)
}

fn read_windows_machine_guid() -> String {
    let subkey: Vec<u16> = "SOFTWARE\\Microsoft\\Cryptography\0".encode_utf16().collect();
    let val_name: Vec<u16> = "MachineGuid\0".encode_utf16().collect();
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return String::new();
        }
        let mut buf = [0u16; 128];
        let mut cb = (buf.len() * 2) as u32;
        let mut ty = REG_VALUE_TYPE(0);
        let ok = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut ty),
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut cb),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok && cb >= 2 {
            let len = (cb as usize / 2).saturating_sub(1);
            return String::from_utf16_lossy(&buf[..len]).trim().to_string();
        }
    }
    String::new()
}

pub fn machine_fingerprint() -> String {
    let guid = read_windows_machine_guid();
    let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "WIN-PC".to_string());
    let user = std::env::var("USERNAME").unwrap_or_default();
    fnv1a_hex(&format!("dw-v1|{}|{}|{}", guid, host, user))
}

pub fn dpapi_protect(plain: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut in_blob = CRYPT_INTEGER_BLOB {
            cbData: plain.len() as u32,
            pbData: plain.as_ptr() as *mut u8,
        };
        let mut entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: DPAPI_ENTROPY.len() as u32,
            pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB::default();
        if CryptProtectData(
            &mut in_blob,
            PCWSTR::null(),
            Some(&mut entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .is_err()
        {
            return None;
        }
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let vec = slice.to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData as *mut _));
        Some(vec)
    }
}

pub fn dpapi_unprotect(cipher: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut in_blob = CRYPT_INTEGER_BLOB {
            cbData: cipher.len() as u32,
            pbData: cipher.as_ptr() as *mut u8,
        };
        let mut entropy_blob = CRYPT_INTEGER_BLOB {
            cbData: DPAPI_ENTROPY.len() as u32,
            pbData: DPAPI_ENTROPY.as_ptr() as *mut u8,
        };
        let mut out_blob = CRYPT_INTEGER_BLOB::default();
        if CryptUnprotectData(
            &mut in_blob,
            None,
            Some(&mut entropy_blob),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .is_err()
        {
            return None;
        }
        let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
        let vec = slice.to_vec();
        let _ = LocalFree(HLOCAL(out_blob.pbData as *mut _));
        Some(vec)
    }
}

pub fn mask_key(key: &str) -> String {
    let trimmed = key.trim();
    if trimmed.len() <= 8 {
        return "****".to_string();
    }
    let start = &trimmed[..4];
    let end = &trimmed[trimmed.len() - 4..];
    format!("{}••••{}", start, end)
}

pub struct LicenseManager {
    file_path: PathBuf,
    api_base: String,
    org_id: String,
    checkout_url: String,
    machine_hash: String,
    simulate_free: bool,
    record: Option<SealedLicenseRecord>,
}

impl LicenseManager {
    pub fn new() -> Self {
        Self::with_dir(crate::config::data_dir())
    }

    pub fn with_dir(dir: PathBuf) -> Self {
        let _ = fs::create_dir_all(&dir);
        let file_path = dir.join("license.dat");
        let api_base = std::env::var("DW_POLAR_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_POLAR_API_BASE.to_string());
        let org_id = std::env::var("DW_POLAR_ORG_ID")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_POLAR_ORG_ID.to_string());
        let checkout_url = std::env::var("DW_POLAR_CHECKOUT_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_POLAR_CHECKOUT_URL.to_string());
        let machine_hash = machine_fingerprint();
        let record = Self::load_sealed(&file_path, &machine_hash);
        Self {
            file_path,
            api_base,
            org_id,
            checkout_url,
            machine_hash,
            simulate_free: false,
            record,
        }
    }

    pub fn is_creator_machine(&self) -> bool {
        CREATOR_MACHINE_HASHES.contains(&self.machine_hash.as_str())
    }

    pub fn set_simulate_free(&mut self, sim: bool) {
        if self.is_creator_machine() {
            self.simulate_free = sim;
        }
    }

    fn load_sealed(path: &PathBuf, expected_machine: &str) -> Option<SealedLicenseRecord> {
        let raw = fs::read_to_string(path).ok()?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(raw.trim())
            .ok()?;
        let plain = dpapi_unprotect(&bytes)?;
        let rec: SealedLicenseRecord = serde_json::from_slice(&plain).ok()?;
        if rec.machine_hash != expected_machine {
            return None;
        }
        Some(rec)
    }

    fn save_sealed(&self) -> bool {
        let Some(ref rec) = self.record else {
            let _ = fs::remove_file(&self.file_path);
            return true;
        };
        let Ok(plain) = serde_json::to_vec(rec) else {
            return false;
        };
        let Some(cipher) = dpapi_protect(&plain) else {
            return false;
        };
        let b64 = base64::engine::general_purpose::STANDARD.encode(&cipher);
        if let Some(parent) = self.file_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(&self.file_path, b64).is_ok()
    }

    pub fn is_pro(&self) -> bool {
        if self.simulate_free {
            return false;
        }
        if self.is_creator_machine() {
            return true;
        }
        let Some(ref rec) = self.record else {
            return false;
        };
        if rec.status != "granted" || rec.machine_hash != self.machine_hash {
            return false;
        }
        now_ms().saturating_sub(rec.last_verified_ms) <= OFFLINE_GRACE_MS
    }

    pub fn checkout_url(&self) -> &str {
        &self.checkout_url
    }

    pub fn status_json(&self) -> Value {
        let creator = self.is_creator_machine();
        let pro = self.is_pro();
        let (masked, status, last_verified) = if creator && !self.simulate_free {
            ("CREATOR-PRO".to_string(), "creator".to_string(), now_ms())
        } else {
            match &self.record {
                Some(r) => (mask_key(&r.key), r.status.clone(), r.last_verified_ms),
                None => (String::new(), "free".to_string(), 0),
            }
        };
        json!({
            "isPro": pro,
            "isCreator": creator,
            "simulateFree": self.simulate_free,
            "status": if pro { status.as_str() } else { "free" },
            "keyMasked": masked,
            "lastVerifiedAt": last_verified,
            "checkoutUrl": self.checkout_url,
            "configured": !self.org_id.trim().is_empty() && self.org_id != "REPLACE_WITH_POLAR_ORG_ID"
        })
    }

    pub fn activate(&mut self, raw_key: &str) -> Result<Value, String> {
        let key = raw_key.trim().to_string();
        if key.len() < 6 {
            return Err("Enter a valid license key.".to_string());
        }
        if self.org_id.trim().is_empty() || self.org_id == "REPLACE_WITH_POLAR_ORG_ID" {
            return Err("Polar Organization ID is not configured yet.".to_string());
        }

        let host = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".to_string());
        let url = format!(
            "{}/v1/customer-portal/license-keys/activate",
            self.api_base.trim_end_matches('/')
        );
        let payload = json!({
            "key": key,
            "organization_id": self.org_id,
            "label": host,
            "conditions": {
                "machine_fingerprint": self.machine_hash
            },
            "meta": {
                "os": "windows",
                "version": crate::config::APP_VERSION
            }
        });

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(8))
            .timeout(Duration::from_secs(12))
            .build();

        let resp = agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_json(payload);

        match resp {
            Ok(r) => {
                let body: Value = r.into_json().map_err(|_| "Invalid response from Polar.".to_string())?;
                let activation_id = body
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let status = body
                    .get("license_key")
                    .and_then(|lk| lk.get("status"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("granted")
                    .to_string();
                if status != "granted" {
                    return Err(format!("License status is '{}'.", status));
                }
                let now = now_ms();
                self.record = Some(SealedLicenseRecord {
                    key,
                    activation_id,
                    machine_hash: self.machine_hash.clone(),
                    status: "granted".to_string(),
                    last_verified_ms: now,
                    activated_at_ms: now,
                });
                self.save_sealed();
                Ok(self.status_json())
            }
            Err(ureq::Error::Status(code, r)) => {
                let err_body = r.into_string().unwrap_or_default();
                let detail = serde_json::from_str::<Value>(&err_body)
                    .ok()
                    .and_then(|v| {
                        v.get("detail")
                            .and_then(|d| d.as_str())
                            .or_else(|| v.get("error").and_then(|d| d.as_str()))
                            .map(|s| s.to_string())
                    })
                    .unwrap_or_else(|| format!("Activation failed (HTTP {}).", code));
                Err(detail)
            }
            Err(_) => Err("Unable to reach Polar. Check your internet connection.".to_string()),
        }
    }

    pub fn validate_cached(&mut self) -> Result<bool, String> {
        let Some(rec) = self.record.clone() else {
            return Ok(false);
        };
        if self.org_id.trim().is_empty() || self.org_id == "REPLACE_WITH_POLAR_ORG_ID" {
            return Ok(self.is_pro());
        }
        let url = format!(
            "{}/v1/customer-portal/license-keys/validate",
            self.api_base.trim_end_matches('/')
        );
        let mut payload = json!({
            "key": rec.key,
            "organization_id": self.org_id,
            "conditions": {
                "machine_fingerprint": self.machine_hash
            }
        });
        if !rec.activation_id.is_empty() {
            if let Some(m) = payload.as_object_mut() {
                m.insert("activation_id".to_string(), json!(rec.activation_id));
            }
        }
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(6))
            .timeout(Duration::from_secs(10))
            .build();
        match agent
            .post(&url)
            .set("Content-Type", "application/json")
            .set("Accept", "application/json")
            .send_json(payload)
        {
            Ok(r) => {
                let body: Value = r.into_json().unwrap_or_else(|_| json!({}));
                let st = body
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("granted");
                if st == "granted" {
                    let mut updated = rec;
                    updated.status = "granted".to_string();
                    updated.last_verified_ms = now_ms();
                    self.record = Some(updated);
                    self.save_sealed();
                    Ok(true)
                } else {
                    self.record = None;
                    self.save_sealed();
                    Ok(false)
                }
            }
            Err(ureq::Error::Status(404 | 422, _)) => {
                // Explicitly revoked or deactivated on Polar
                self.record = None;
                self.save_sealed();
                Ok(false)
            }
            Err(_) => {
                // Offline: respect 14-day grace period
                Ok(self.is_pro())
            }
        }
    }

    pub fn deactivate(&mut self) -> Result<Value, String> {
        if let Some(rec) = self.record.clone() {
            if !self.org_id.trim().is_empty()
                && self.org_id != "REPLACE_WITH_POLAR_ORG_ID"
                && !rec.activation_id.is_empty()
            {
                let url = format!(
                    "{}/v1/customer-portal/license-keys/deactivate",
                    self.api_base.trim_end_matches('/')
                );
                let payload = json!({
                    "key": rec.key,
                    "organization_id": self.org_id,
                    "activation_id": rec.activation_id
                });
                let agent = ureq::AgentBuilder::new()
                    .timeout_connect(Duration::from_secs(6))
                    .timeout(Duration::from_secs(10))
                    .build();
                let _ = agent
                    .post(&url)
                    .set("Content-Type", "application/json")
                    .send_json(payload);
            }
        }
        self.record = None;
        self.save_sealed();
        Ok(self.status_json())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_and_grace_period() {
        let dir = std::env::temp_dir().join(format!("dw_lic_test_{}", now_ms()));
        let _ = fs::create_dir_all(&dir);
        let mut mgr = LicenseManager::with_dir(dir.clone());
        mgr.machine_hash = "test_non_creator_hash".to_string();
        assert!(!mgr.is_pro());

        mgr.record = Some(SealedLicenseRecord {
            key: "DW-TEST-1234-ABCD".to_string(),
            activation_id: "act_1".to_string(),
            machine_hash: mgr.machine_hash.clone(),
            status: "granted".to_string(),
            last_verified_ms: now_ms(),
            activated_at_ms: now_ms(),
        });
        assert!(mgr.save_sealed());
        assert!(mgr.is_pro());

        // Reload from DPAPI-sealed file on disk
        let mut mgr2 = LicenseManager::with_dir(dir.clone());
        mgr2.machine_hash = "test_non_creator_hash".to_string();
        mgr2.record = LicenseManager::load_sealed(&mgr2.file_path, &mgr2.machine_hash);
        assert!(mgr2.is_pro());
        assert_eq!(mgr2.status_json()["keyMasked"], "DW-T••••ABCD");

        // Expired offline grace period returns false
        let mut mgr3 = LicenseManager::with_dir(dir.clone());
        mgr3.machine_hash = "test_non_creator_hash".to_string();
        mgr3.record = LicenseManager::load_sealed(&mgr3.file_path, &mgr3.machine_hash);
        if let Some(ref mut rec) = mgr3.record {
            rec.last_verified_ms = now_ms().saturating_sub(OFFLINE_GRACE_MS + 60_000);
        }
        assert!(!mgr3.is_pro());

        let _ = fs::remove_dir_all(&dir);
    }
}
