//! Native Windows System Resources, Cleanup, Bluetooth Connection, and Screen Time Monitor.

use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::NetworkManagement::IpHelper::{GetIfTable, MIB_IFTABLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::Win32::UI::Shell::{
    SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const CREATE_NO_WINDOW: u32 = 0x08000000;

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn today_date_key() -> String {
    // Simple UTC/local day key using Windows local time approximation via chrono-free math
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86400;
    format!("day-{}", days)
}

#[derive(Clone, Debug)]
pub struct ResourceSnapshot {
    pub cpu_pct: f64,
    pub ram_pct: f64,
    pub ram_used_gb: f64,
    pub ram_total_gb: f64,
    pub gpu_pct: f64,
    pub net_down_kbps: f64,
    pub net_up_kbps: f64,
}

impl ResourceSnapshot {
    pub fn empty() -> Self {
        Self {
            cpu_pct: 0.0,
            ram_pct: 0.0,
            ram_used_gb: 0.0,
            ram_total_gb: 0.0,
            gpu_pct: 0.0,
            net_down_kbps: 0.0,
            net_up_kbps: 0.0,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "cpu": self.cpu_pct.round() as u32,
            "ramPct": self.ram_pct.round() as u32,
            "ramUsedGb": (self.ram_used_gb * 10.0).round() / 10.0,
            "ramTotalGb": (self.ram_total_gb * 10.0).round() / 10.0,
            "gpu": self.gpu_pct.round() as u32,
            "netDownKbps": (self.net_down_kbps * 10.0).round() / 10.0,
            "netUpKbps": (self.net_up_kbps * 10.0).round() / 10.0
        })
    }
}

pub struct SystemResourceMonitor {
    prev_idle: u64,
    prev_kernel: u64,
    prev_user: u64,
    prev_net_in: u64,
    prev_net_out: u64,
    prev_net_at: Option<Instant>,
    last_gpu_at: Option<Instant>,
    pub latest: ResourceSnapshot,
}

impl SystemResourceMonitor {
    pub fn new() -> Self {
        let mut m = Self {
            prev_idle: 0,
            prev_kernel: 0,
            prev_user: 0,
            prev_net_in: 0,
            prev_net_out: 0,
            prev_net_at: None,
            last_gpu_at: None,
            latest: ResourceSnapshot::empty(),
        };
        m.poll(false);
        m
    }

    fn read_net_totals() -> (u64, u64) {
        unsafe {
            let mut size: u32 = 0;
            let _ = GetIfTable(None, &mut size, false);
            if size == 0 || size > 4 * 1024 * 1024 {
                return (0, 0);
            }
            let mut buf = vec![0u8; size as usize];
            let ptr = buf.as_mut_ptr() as *mut MIB_IFTABLE;
            if GetIfTable(Some(ptr), &mut size, false) != 0 {
                return (0, 0);
            }
            let table = &*ptr;
            let count = table.dwNumEntries as usize;
            let rows = std::slice::from_raw_parts(table.table.as_ptr(), count);
            let mut total_in: u64 = 0;
            let mut total_out: u64 = 0;
            for row in rows {
                // Skip loopback (type 24)
                if row.dwType == 24 {
                    continue;
                }
                total_in = total_in.saturating_add(row.dwInOctets as u64);
                total_out = total_out.saturating_add(row.dwOutOctets as u64);
            }
            (total_in, total_out)
        }
    }

    fn query_gpu_pct() -> Option<f64> {
        let out = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                "(Get-Counter '\\GPU Engine(*engtype_3D)\\Utilization Percentage' -ErrorAction SilentlyContinue).CounterSamples | Measure-Object -Property CookedValue -Sum | Select-Object -ExpandProperty Sum",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
        s.parse::<f64>().ok().map(|v| v.clamp(0.0, 100.0))
    }

    pub fn poll(&mut self, include_gpu: bool) -> ResourceSnapshot {
        // 1. CPU via GetSystemTimes
        unsafe {
            let mut idle = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            if GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).is_ok() {
                let i = filetime_to_u64(idle);
                let k = filetime_to_u64(kernel);
                let u = filetime_to_u64(user);
                if self.prev_kernel > 0 || self.prev_user > 0 {
                    let di = i.saturating_sub(self.prev_idle);
                    let dk = k.saturating_sub(self.prev_kernel);
                    let du = u.saturating_sub(self.prev_user);
                    let total = dk.saturating_add(du);
                    if total > 0 {
                        let busy = total.saturating_sub(di);
                        self.latest.cpu_pct = ((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
                    }
                }
                self.prev_idle = i;
                self.prev_kernel = k;
                self.prev_user = u;
            }
        }

        // 2. RAM via GlobalMemoryStatusEx
        unsafe {
            let mut ms = MEMORYSTATUSEX::default();
            ms.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut ms).is_ok() && ms.ullTotalPhys > 0 {
                let total_gb = ms.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0);
                let avail_gb = ms.ullAvailPhys as f64 / (1024.0 * 1024.0 * 1024.0);
                self.latest.ram_total_gb = total_gb;
                self.latest.ram_used_gb = (total_gb - avail_gb).max(0.0);
                self.latest.ram_pct = (ms.dwMemoryLoad as f64).clamp(0.0, 100.0);
            }
        }

        // 3. Wi-Fi / Network Speed via GetIfTable delta
        let (nin, nout) = Self::read_net_totals();
        let now = Instant::now();
        if let Some(prev_at) = self.prev_net_at {
            let dt = now.duration_since(prev_at).as_secs_f64();
            if dt > 0.2 {
                let din = nin.saturating_sub(self.prev_net_in) as f64;
                let dout = nout.saturating_sub(self.prev_net_out) as f64;
                self.latest.net_down_kbps = (din / 1024.0) / dt;
                self.latest.net_up_kbps = (dout / 1024.0) / dt;
            }
        }
        self.prev_net_in = nin;
        self.prev_net_out = nout;
        self.prev_net_at = Some(now);

        // 4. GPU (optional, throttled to every 4s only when Resources view is active)
        if include_gpu {
            let due = self
                .last_gpu_at
                .map(|t| now.duration_since(t).as_secs() >= 4)
                .unwrap_or(true);
            if due {
                self.last_gpu_at = Some(now);
                if let Some(g) = Self::query_gpu_pct() {
                    self.latest.gpu_pct = g;
                }
            }
        }

        self.latest.clone()
    }
}

// -----------------------------------------------------------------------------
// System Cleanup Actions (Recycle Bin, Windows Temp, %TEMP%, RAM Working Sets)
// -----------------------------------------------------------------------------

fn clean_directory_contents(dir: &Path) -> (u64, u64) {
    let mut deleted: u64 = 0;
    let mut freed: u64 = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = fs::metadata(&p) {
            if meta.is_file() {
                let sz = meta.len();
                if fs::remove_file(&p).is_ok() {
                    deleted += 1;
                    freed = freed.saturating_add(sz);
                }
            } else if meta.is_dir() {
                let (d, f) = clean_directory_contents(&p);
                deleted += d;
                freed = freed.saturating_add(f);
                let _ = fs::remove_dir(&p);
            }
        }
    }
    (deleted, freed)
}

fn empty_recycle_bin() -> bool {
    unsafe {
        SHEmptyRecycleBinW(
            None,
            None,
            SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
        )
        .is_ok()
    }
}

fn trim_all_user_ram() -> u64 {
    let mut trimmed: u64 = 0;
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return 0;
        };
        let mut pe = PROCESSENTRY32W::default();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let pid = pe.th32ProcessID;
                if pid > 4 {
                    if let Ok(h) = OpenProcess(
                        PROCESS_SET_QUOTA | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        pid,
                    ) {
                        if !h.is_invalid() {
                            if K32EmptyWorkingSet(h).as_bool() {
                                trimmed += 1;
                            }
                            let _ = CloseHandle(h);
                        }
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    trimmed
}

pub fn run_cleanup_action(action: &str) -> Value {
    match action {
        "trash" => {
            let ok = empty_recycle_bin();
            json!({ "ok": ok, "action": "trash", "summary": if ok { "Recycle Bin emptied" } else { "Recycle Bin already empty" } })
        }
        "win_temp" => {
            let (d, f) = clean_directory_contents(Path::new("C:\\Windows\\Temp"));
            let mb = (f as f64) / (1024.0 * 1024.0);
            json!({ "ok": true, "action": "win_temp", "deleted": d, "freedMb": (mb * 10.0).round() / 10.0, "summary": format!("Removed {} items ({:.1} MB)", d, mb) })
        }
        "user_temp" => {
            let (d, f) = clean_directory_contents(&std::env::temp_dir());
            let mb = (f as f64) / (1024.0 * 1024.0);
            json!({ "ok": true, "action": "user_temp", "deleted": d, "freedMb": (mb * 10.0).round() / 10.0, "summary": format!("Removed {} items ({:.1} MB)", d, mb) })
        }
        "ram" => {
            let t = trim_all_user_ram();
            json!({ "ok": true, "action": "ram", "trimmed": t, "summary": format!("Trimmed {} processes", t) })
        }
        "optimize" => {
            let _ = empty_recycle_bin();
            let (d1, f1) = clean_directory_contents(Path::new("C:\\Windows\\Temp"));
            let (d2, f2) = clean_directory_contents(&std::env::temp_dir());
            let t = trim_all_user_ram();
            let total_d = d1 + d2;
            let total_mb = ((f1 + f2) as f64) / (1024.0 * 1024.0);
            json!({
                "ok": true,
                "action": "optimize",
                "deleted": total_d,
                "freedMb": (total_mb * 10.0).round() / 10.0,
                "trimmed": t,
                "summary": format!("Optimized: {} files ({:.1} MB) + {} procs", total_d, total_mb, t)
            })
        }
        _ => json!({ "ok": false, "summary": "Unknown action" }),
    }
}

// -----------------------------------------------------------------------------
// Bluetooth Connection & Battery Detector
// -----------------------------------------------------------------------------

pub struct BluetoothMonitor {
    initialized: bool,
    connected_ids: HashSet<String>,
}

impl BluetoothMonitor {
    pub fn new() -> Self {
        Self {
            initialized: false,
            connected_ids: HashSet::new(),
        }
    }

    /// Polls connected Bluetooth audio/HID devices & battery levels.
    /// Returns newly connected devices (empty on initial seed poll).
    pub fn poll_newly_connected(&mut self) -> Vec<Value> {
        let script = r#"
$ErrorActionPreference='SilentlyContinue'
$devs = Get-PnpDevice -Class Bluetooth -Status OK | Where-Object { $_.InstanceId -like 'BTHENUM\*' -or $_.InstanceId -like 'BTHLE\*' }
$out = @()
foreach ($d in $devs) {
  $conn = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName '{83DA6326-97A6-4088-9453-A1923F573B29} 15').Data
  if ($conn -eq $true) {
    $batt = (Get-PnpDeviceProperty -InstanceId $d.InstanceId -KeyName '{104EA319-6EE2-4701-BD47-8DDBF425BBE5} 2').Data
    $name = ($d.FriendlyName -replace '\s+(Hands-Free.*|Avrcp.*|Stereo.*)$','').Trim()
    if ($name) {
      $out += [PSCustomObject]@{ id = $d.InstanceId; name = $name; battery = if ($null -ne $batt) { [int]$batt } else { -1 } }
    }
  }
}
$out | ConvertTo-Json -Compress
"#;
        let Ok(out) = Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return Vec::new();
        };

        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if raw.is_empty() {
            self.connected_ids.clear();
            self.initialized = true;
            return Vec::new();
        }

        let parsed: Vec<Value> = match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Array(arr)) => arr,
            Ok(v @ Value::Object(_)) => vec![v],
            _ => Vec::new(),
        };

        let mut next_ids = HashSet::new();
        let mut newly = Vec::new();
        let mut seen_names = HashSet::new();

        for item in parsed {
            let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if id.is_empty() || name.is_empty() {
                continue;
            }
            next_ids.insert(id.clone());
            if self.initialized && !self.connected_ids.contains(&id) && seen_names.insert(name.clone()) {
                let batt = item.get("battery").and_then(|v| v.as_i64()).unwrap_or(-1);
                newly.push(json!({
                    "name": name,
                    "battery": if batt >= 0 && batt <= 100 { Value::from(batt) } else { Value::Null }
                }));
            }
        }

        self.connected_ids = next_ids;
        self.initialized = true;
        newly
    }
}

// -----------------------------------------------------------------------------
// Screen Time Tracker (Foreground App Usage, Daily Midnight Reset, Local JSON)
// -----------------------------------------------------------------------------

pub struct ScreenTimeMonitor {
    file_path: PathBuf,
    date_key: String,
    app_seconds: HashMap<String, u64>,
    dirty_ticks: u32,
}

impl ScreenTimeMonitor {
    pub fn new(data_dir: PathBuf) -> Self {
        let file_path = data_dir.join("screentime.json");
        let today = today_date_key();
        let mut app_seconds = HashMap::new();
        if let Ok(raw) = fs::read_to_string(&file_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if v.get("date").and_then(|d| d.as_str()) == Some(today.as_str()) {
                    if let Some(obj) = v.get("apps").and_then(|a| a.as_object()) {
                        for (k, val) in obj {
                            if let Some(sec) = val.as_u64() {
                                app_seconds.insert(k.clone(), sec);
                            }
                        }
                    }
                }
            }
        }
        Self {
            file_path,
            date_key: today,
            app_seconds,
            dirty_ticks: 0,
        }
    }

    fn foreground_app_name() -> Option<String> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 {
                return None;
            }
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(h);
            if !ok || len == 0 {
                return None;
            }
            let full = String::from_utf16_lossy(&buf[..len as usize]);
            let stem = Path::new(&full)
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())?;
            if stem.eq_ignore_ascii_case("DynamicWindows") || stem.eq_ignore_ascii_case("LockApp") {
                return None;
            }
            Some(stem)
        }
    }

    pub fn tick(&mut self, delta_secs: u64) {
        let today = today_date_key();
        if today != self.date_key {
            self.date_key = today;
            self.app_seconds.clear();
            self.save();
        }
        if let Some(app) = Self::foreground_app_name() {
            *self.app_seconds.entry(app).or_insert(0) += delta_secs;
            self.dirty_ticks += 1;
            if self.dirty_ticks >= 15 {
                self.dirty_ticks = 0;
                self.save();
            }
        }
    }

    pub fn reset(&mut self) {
        self.app_seconds.clear();
        self.save();
    }

    pub fn save(&self) {
        let _ = fs::write(
            &self.file_path,
            serde_json::to_string_pretty(&json!({
                "date": self.date_key,
                "apps": self.app_seconds
            }))
            .unwrap_or_default(),
        );
    }

    pub fn to_json(&self) -> Value {
        let mut list: Vec<(&String, &u64)> = self.app_seconds.iter().collect();
        list.sort_by(|a, b| b.1.cmp(a.1));
        let total: u64 = self.app_seconds.values().sum();
        let top: Vec<Value> = list
            .into_iter()
            .take(5)
            .map(|(name, sec)| json!({ "name": name, "seconds": *sec }))
            .collect();
        json!({
            "date": self.date_key,
            "totalSeconds": total,
            "apps": top
        })
    }
}
