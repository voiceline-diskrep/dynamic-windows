//! CrowBrain Local Context Connector — stores AI session context locally in CrowBrainVault.

use serde_json::{json, Value};
use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn default_vault_path() -> PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| "C:\\".to_string());
    PathBuf::from(home).join("Documents").join("CrowBrainVault")
}

pub fn resolve_vault_path(configured: &str) -> PathBuf {
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        default_vault_path()
    } else {
        PathBuf::from(trimmed)
    }
}

fn probe_server_online(server_url: &str) -> bool {
    let trimmed = server_url
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    let host_port = trimmed.split('/').next().unwrap_or("127.0.0.1:3345");
    let normalized = if host_port.starts_with("localhost:") {
        host_port.replacen("localhost:", "127.0.0.1:", 1)
    } else {
        host_port.to_string()
    };
    let Ok(addr) = normalized.parse::<SocketAddr>() else {
        return false;
    };
    TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok()
}

fn count_md_files(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|ext| ext.eq_ignore_ascii_case("md"))
                .unwrap_or(false)
        })
        .count()
}

pub fn check_connection(configured_vault: &str, server_url: &str) -> Value {
    let vault = resolve_vault_path(configured_vault);
    let vault_exists = vault.exists() && vault.is_dir();
    let server_online = probe_server_online(server_url);
    let branch_count = if vault_exists {
        count_md_files(&vault.join("branches"))
    } else {
        0
    };
    let backup_count = if vault_exists {
        count_md_files(&vault.join("backups"))
    } else {
        0
    };
    let status = if vault_exists && server_online {
        "connected"
    } else if vault_exists {
        "vault_ready"
    } else if server_online {
        "server_only"
    } else {
        "offline"
    };

    json!({
        "status": status,
        "vaultExists": vault_exists,
        "serverOnline": server_online,
        "vaultPath": vault.to_string_lossy().to_string(),
        "serverUrl": server_url,
        "branchCount": branch_count,
        "backupCount": backup_count
    })
}

fn sanitize_slug(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' || ch == '_' || ch == ' ' {
            if !out.ends_with('-') {
                out.push('-');
            }
        }
        if out.len() >= 32 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "session".to_string()
    } else {
        trimmed
    }
}

pub fn save_context_snapshot(configured_vault: &str, payload: &Value) -> Result<Value, String> {
    let vault = resolve_vault_path(configured_vault);
    let backups_dir = vault.join("backups");
    fs::create_dir_all(&backups_dir)
        .map_err(|e| format!("Could not prepare CrowBrain backups folder: {}", e))?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let provider = payload
        .get("provider")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Google Antigravity");
    let project = payload
        .get("project")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("DynamicWindows");
    let status = payload
        .get("status")
        .and_then(|v| v.as_str())
        .unwrap_or("snapshot");
    let phase = payload
        .get("phase")
        .and_then(|v| v.as_str())
        .unwrap_or("Context snapshot");
    let task = payload
        .get("task")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let file = payload
        .get("file")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let summary = payload
        .get("summary")
        .and_then(|v| v.as_str())
        .unwrap_or(phase);

    let file_name = format!("dw-context-{}-{}.md", sanitize_slug(project), ts);
    let full_path = backups_dir.join(&file_name);

    let mut md = String::new();
    md.push_str("---\n");
    md.push_str("source: dynamic-windows\n");
    md.push_str(&format!("provider: \"{}\"\n", provider.replace('"', "'")));
    md.push_str(&format!("project: \"{}\"\n", project.replace('"', "'")));
    md.push_str(&format!("status: \"{}\"\n", status.replace('"', "'")));
    md.push_str(&format!("timestamp_unix: {}\n", ts));
    md.push_str("tags: [dynamic-windows, local-context]\n");
    md.push_str("---\n\n");
    md.push_str(&format!("# {} Context Snapshot\n\n", project));
    md.push_str(&format!("- Provider: {}\n", provider));
    md.push_str(&format!("- Status: {}\n", status));
    if !task.trim().is_empty() {
        md.push_str(&format!("- Task: {}\n", task.trim()));
    }
    if !file.trim().is_empty() {
        md.push_str(&format!("- Active File: {}\n", file.trim()));
    }
    md.push_str(&format!("\n## Summary\n\n{}\n", summary.trim()));

    fs::write(&full_path, md)
        .map_err(|e| format!("Failed writing CrowBrain snapshot: {}", e))?;

    Ok(json!({
        "saved": true,
        "fileName": file_name,
        "path": full_path.to_string_lossy().to_string(),
        "backupCount": count_md_files(&backups_dir)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_local_context_snapshot_and_reports_vault_ready() {
        let dir = std::env::temp_dir().join(format!(
            "dw_crowbrain_test_{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&dir);
        let dir_str = dir.to_string_lossy().to_string();

        let res = save_context_snapshot(
            &dir_str,
            &json!({
                "provider": "Google Antigravity",
                "project": "Island",
                "status": "done",
                "phase": "Implemented Polar licensing",
                "task": "v2.6.11 release"
            }),
        )
        .expect("snapshot write should succeed");
        assert_eq!(res["saved"], true);
        assert_eq!(res["backupCount"], 1);

        let st = check_connection(&dir_str, "http://127.0.0.1:1");
        assert_eq!(st["vaultExists"], true);
        assert_eq!(st["backupCount"], 1);
        assert_eq!(st["status"], "vault_ready");

        let _ = fs::remove_dir_all(&dir);
    }
}
