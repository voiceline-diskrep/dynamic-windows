//! Native Windows System Resources, Cleanup, Bluetooth Connection, and Screen Time Monitor.

use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;
use windows::core::{GUID, PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo, SetupDiGetClassDevsW,
    SetupDiGetDevicePropertyW, DIGCF_PRESENT, SP_DEVINFO_DATA,
};
use windows::Win32::Devices::Properties::{DEVPROPTYPE, DEVPROPKEY};
use windows::Win32::Foundation::{CloseHandle, BOOL, FILETIME, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, SelectObject, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
};
use windows::Win32::NetworkManagement::IpHelper::{GetIfTable, MIB_IFTABLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetTickCount, GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::Threading::{
    GetSystemTimes, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::Shell::{
    SHEmptyRecycleBinW, SHGetFileInfoW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND,
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, DrawIconEx, EnumChildWindows, GetClassLongPtrW, GetForegroundWindow,
    GetWindowTextW, GetWindowThreadProcessId, SendMessageTimeoutW, DI_NORMAL, GCLP_HICON,
    GCLP_HICONSM, HICON, ICON_BIG, ICON_SMALL, ICON_SMALL2, SMTO_ABORTIFHUNG, WM_GETICON,
};

const CREATE_NO_WINDOW: u32 = 0x08000000;

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

fn local_date_and_hour() -> (String, usize) {
    unsafe {
        let st = GetLocalTime();
        let key = format!("{:04}-{:02}-{:02}", st.wYear, st.wMonth, st.wDay);
        let hr = (st.wHour as usize).min(23);
        (key, hr)
    }
}

fn days_in_month(y: i32, m: i32) -> i32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn prev_date_key(date_key: &str) -> String {
    let parts: Vec<i32> = date_key
        .split('-')
        .filter_map(|p| p.parse::<i32>().ok())
        .collect();
    if parts.len() != 3 {
        return String::new();
    }
    let (mut y, mut m, mut d) = (parts[0], parts[1], parts[2]);
    if d > 1 {
        d -= 1;
    } else if m > 1 {
        m -= 1;
        d = days_in_month(y, m);
    } else {
        y -= 1;
        m = 12;
        d = 31;
    }
    format!("{:04}-{:02}-{:02}", y, m, d)
}

fn is_user_idle_60s() -> bool {
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut lii).as_bool() {
            let now_tick = GetTickCount();
            let idle_ms = now_tick.wrapping_sub(lii.dwTime);
            return idle_ms >= 60_000;
        }
    }
    false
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
    gpu_pct_x10: Arc<AtomicU32>,
    gpu_in_flight: Arc<AtomicBool>,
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
            gpu_pct_x10: Arc::new(AtomicU32::new(0)),
            gpu_in_flight: Arc::new(AtomicBool::new(false)),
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

        // 4. GPU (optional, async every 3s only when Resources view is active so 1s poll never stalls)
        self.latest.gpu_pct = (self.gpu_pct_x10.load(Ordering::Relaxed) as f64) / 10.0;
        if include_gpu {
            let due = self
                .last_gpu_at
                .map(|t| now.duration_since(t).as_secs() >= 3)
                .unwrap_or(true);
            if due && !self.gpu_in_flight.swap(true, Ordering::SeqCst) {
                self.last_gpu_at = Some(now);
                let out_val = self.gpu_pct_x10.clone();
                let in_flight = self.gpu_in_flight.clone();
                std::thread::spawn(move || {
                    if let Some(g) = Self::query_gpu_pct() {
                        out_val.store((g * 10.0).round() as u32, Ordering::Relaxed);
                    }
                    in_flight.store(false, Ordering::SeqCst);
                });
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
// Bluetooth Connection & Battery Detector (Native Win32 SetupAPI — Zero PowerShell)
// -----------------------------------------------------------------------------

const GUID_DEVCLASS_BLUETOOTH: GUID = GUID::from_u128(0xe0cbf06c_cd8b_4647_bb8a_263b43f0f974);
const DEVPKEY_BT_IS_CONNECTED: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x83da6326_97a6_4088_9453_a1923f573b29),
    pid: 15,
};
const DEVPKEY_BT_INSTANCE_ID: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x78c34fc8_104a_4aca_9ea4_524d52996e57),
    pid: 256,
};
const DEVPKEY_BT_FRIENDLY_NAME: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const DEVPKEY_BT_DEVICE_DESC: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 2,
};
const DEVPKEY_BT_BATTERY: DEVPROPKEY = DEVPROPKEY {
    fmtid: GUID::from_u128(0x104ea319_6ee2_4701_bd47_8ddbf425bbe5),
    pid: 2,
};

fn read_devprop_bytes(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
) -> Option<Vec<u8>> {
    unsafe {
        let mut prop_type = DEVPROPTYPE::default();
        let mut required: u32 = 0;
        let _ = SetupDiGetDevicePropertyW(
            dev_info,
            dev_data,
            key,
            &mut prop_type,
            None,
            Some(&mut required),
            0,
        );
        if required == 0 || required > 4096 {
            return None;
        }
        let mut buf = vec![0u8; required as usize];
        if SetupDiGetDevicePropertyW(
            dev_info,
            dev_data,
            key,
            &mut prop_type,
            Some(&mut buf),
            Some(&mut required),
            0,
        )
        .is_ok()
        {
            Some(buf)
        } else {
            None
        }
    }
}

fn read_devprop_string(
    dev_info: windows::Win32::Devices::DeviceAndDriverInstallation::HDEVINFO,
    dev_data: &SP_DEVINFO_DATA,
    key: &DEVPROPKEY,
) -> Option<String> {
    let bytes = read_devprop_bytes(dev_info, dev_data, key)?;
    if bytes.len() < 2 {
        return None;
    }
    let u16s: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&v| v != 0)
        .collect();
    let s = String::from_utf16_lossy(&u16s).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn clean_bt_name(raw: &str) -> String {
    let mut s = raw.trim();
    for suffix in [" Hands-Free", " Avrcp", " Stereo"] {
        if let Some(idx) = s.find(suffix) {
            s = s[..idx].trim();
        }
    }
    s.to_string()
}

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

    /// Polls connected Bluetooth audio/HID devices & battery levels natively via SetupAPI.
    /// Returns newly connected devices (empty on initial seed poll).
    pub fn poll_newly_connected(&mut self) -> Vec<Value> {
        let mut next_ids = HashSet::new();
        let mut newly = Vec::new();
        let mut seen_names = HashSet::new();

        unsafe {
            let Ok(dev_info) = SetupDiGetClassDevsW(
                Some(&GUID_DEVCLASS_BLUETOOTH),
                None,
                None,
                DIGCF_PRESENT,
            ) else {
                return newly;
            };

            let mut idx: u32 = 0;
            loop {
                let mut dev_data = SP_DEVINFO_DATA {
                    cbSize: std::mem::size_of::<SP_DEVINFO_DATA>() as u32,
                    ..Default::default()
                };
                if SetupDiEnumDeviceInfo(dev_info, idx, &mut dev_data).is_err() {
                    break;
                }
                idx += 1;

                let is_connected = read_devprop_bytes(dev_info, &dev_data, &DEVPKEY_BT_IS_CONNECTED)
                    .and_then(|b| b.first().copied())
                    .map(|v| v != 0)
                    .unwrap_or(false);
                if !is_connected {
                    continue;
                }

                let Some(inst_id) =
                    read_devprop_string(dev_info, &dev_data, &DEVPKEY_BT_INSTANCE_ID)
                else {
                    continue;
                };
                let upper = inst_id.to_uppercase();
                if !upper.starts_with("BTHENUM\\") && !upper.starts_with("BTHLE\\") {
                    continue;
                }

                let raw_name = read_devprop_string(dev_info, &dev_data, &DEVPKEY_BT_FRIENDLY_NAME)
                    .or_else(|| read_devprop_string(dev_info, &dev_data, &DEVPKEY_BT_DEVICE_DESC))
                    .unwrap_or_default();
                let name = clean_bt_name(&raw_name);
                if name.is_empty() {
                    continue;
                }

                next_ids.insert(inst_id.clone());
                if self.initialized
                    && !self.connected_ids.contains(&inst_id)
                    && seen_names.insert(name.clone())
                {
                    let batt = read_devprop_bytes(dev_info, &dev_data, &DEVPKEY_BT_BATTERY)
                        .and_then(|b| b.first().copied())
                        .filter(|&v| v <= 100);
                    newly.push(json!({
                        "name": name,
                        "battery": match batt {
                            Some(v) => Value::from(v),
                            None => Value::Null,
                        }
                    }));
                }
            }

            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }

        self.connected_ids = next_ids;
        self.initialized = true;
        newly
    }
}

// -----------------------------------------------------------------------------
// Screen Time Tracker (AFK-Aware, Friendly App Names, Categories & Hourly Chart)
// -----------------------------------------------------------------------------

pub fn friendly_app_name(raw_stem: &str) -> Option<String> {
    let trim = raw_stem.trim();
    if trim.is_empty() {
        return None;
    }
    let lower = trim.to_lowercase();
    match lower.as_str() {
        "dynamicwindows"
        | "lockapp"
        | "logonui"
        | "searchhost"
        | "searchapp"
        | "startmenuexperiencehost"
        | "shellexperiencehost"
        | "textinputhost"
        | "dwm"
        | "csrss"
        | "sihost"
        | "taskhostw"
        | "ApplicationFrameHost"
        | "applicationframehost" => return None,
        "code" | "code - insiders" => return Some("VS Code".into()),
        "cursor" => return Some("Cursor".into()),
        "antigravity" => return Some("Antigravity".into()),
        "devenv" => return Some("Visual Studio".into()),
        "idea64" => return Some("IntelliJ IDEA".into()),
        "pycharm64" => return Some("PyCharm".into()),
        "webstorm64" => return Some("WebStorm".into()),
        "windowsterminal" | "wt" | "powershell" | "pwsh" | "cmd" => return Some("Terminal".into()),
        "chrome" => return Some("Chrome".into()),
        "msedge" => return Some("Edge".into()),
        "brave" => return Some("Brave".into()),
        "firefox" => return Some("Firefox".into()),
        "opera" => return Some("Opera".into()),
        "arc" => return Some("Arc".into()),
        "vivaldi" => return Some("Vivaldi".into()),
        "zen" => return Some("Zen Browser".into()),
        "explorer" => return Some("File Explorer".into()),
        "discord" => return Some("Discord".into()),
        "whatsapp" | "whatsapp.root" | "whatsapp.native" => return Some("WhatsApp".into()),
        "telegram" => return Some("Telegram".into()),
        "slack" => return Some("Slack".into()),
        "teams" | "ms-teams" => return Some("Teams".into()),
        "zoom" => return Some("Zoom".into()),
        "spotify" => return Some("Spotify".into()),
        "itunes" | "applemusic" => return Some("Apple Music".into()),
        "vlc" => return Some("VLC".into()),
        "obs64" | "obs32" => return Some("OBS Studio".into()),
        "steam" | "steamwebhelper" => return Some("Steam".into()),
        "epicgameslauncher" => return Some("Epic Games".into()),
        "robloxplayerbeta" => return Some("Roblox".into()),
        "robloxstudiobeta" => return Some("Roblox Studio".into()),
        "javaw" => return Some("Minecraft / Java".into()),
        "valorant-win64-shipping" | "valorant" => return Some("Valorant".into()),
        "cs2" => return Some("Counter-Strike 2".into()),
        "winword" => return Some("Word".into()),
        "excel" => return Some("Excel".into()),
        "powerpnt" => return Some("PowerPoint".into()),
        "onenote" => return Some("OneNote".into()),
        "outlook" | "olk" => return Some("Outlook".into()),
        "notion" => return Some("Notion".into()),
        "obsidian" => return Some("Obsidian".into()),
        "figma" => return Some("Figma".into()),
        "photoshop" => return Some("Photoshop".into()),
        "premiere pro" | "adobe premiere pro" => return Some("Premiere Pro".into()),
        "blender" => return Some("Blender".into()),
        "snippingtool" | "screenclippinghost" => return Some("Snipping Tool".into()),
        "taskmgr" => return Some("Task Manager".into()),
        "systemsettings" => return Some("Settings".into()),
        "notepad" => return Some("Notepad".into()),
        _ => {}
    }

    // Capitalize first char cleanly if stem is all lowercase
    let mut chars = trim.chars();
    let Some(first) = chars.next() else {
        return None;
    };
    if trim.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_') {
        Some(format!("{}{}", first.to_uppercase(), chars.as_str().replace('_', " ")))
    } else {
        Some(trim.to_string())
    }
}

pub fn categorize_app(app_name: &str) -> &'static str {
    let l = app_name.to_lowercase();
    if l.contains("chrome")
        || l.contains("edge")
        || l.contains("brave")
        || l.contains("firefox")
        || l.contains("opera")
        || l.contains("arc")
        || l.contains("vivaldi")
        || l.contains("browser")
    {
        "Browsers"
    } else if l.contains("code")
        || l.contains("cursor")
        || l.contains("antigravity")
        || l.contains("studio")
        || l.contains("terminal")
        || l.contains("word")
        || l.contains("excel")
        || l.contains("powerpoint")
        || l.contains("onenote")
        || l.contains("outlook")
        || l.contains("notion")
        || l.contains("obsidian")
        || l.contains("figma")
        || l.contains("photoshop")
        || l.contains("blender")
        || l.contains("notepad")
        || l.contains("idea")
        || l.contains("pycharm")
    {
        "Productivity"
    } else if l.contains("discord")
        || l.contains("whatsapp")
        || l.contains("telegram")
        || l.contains("slack")
        || l.contains("teams")
        || l.contains("zoom")
    {
        "Social"
    } else if l.contains("spotify")
        || l.contains("music")
        || l.contains("vlc")
        || l.contains("steam")
        || l.contains("epic")
        || l.contains("roblox")
        || l.contains("valorant")
        || l.contains("counter-strike")
        || l.contains("minecraft")
    {
        "Entertainment"
    } else {
        "Other"
    }
}

fn pid_to_exe_and_stem(pid: u32) -> Option<(String, String)> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok =
            QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
                .is_ok();
        let _ = CloseHandle(h);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let stem = Path::new(&full)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())?;
        Some((full, stem))
    }
}

fn hicon_to_data_url(hicon: HICON) -> Option<String> {
    if hicon.is_invalid() {
        return None;
    }
    unsafe {
        let size: i32 = 32;
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size,
                biHeight: -size, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };
        if hbmp.is_invalid() || bits_ptr.is_null() {
            let _ = DeleteDC(hdc);
            return None;
        }

        let old = SelectObject(hdc, hbmp);
        let byte_len = (size * size * 4) as usize;
        std::ptr::write_bytes(bits_ptr as *mut u8, 0, byte_len);

        let drawn = DrawIconEx(hdc, 0, 0, hicon, size, size, 0, None, DI_NORMAL).is_ok();
        let mut rgba = vec![0u8; byte_len];
        let mut has_rgb = false;
        if drawn {
            let src = std::slice::from_raw_parts(bits_ptr as *const u8, byte_len);
            let mut has_alpha = false;
            for i in (0..byte_len).step_by(4) {
                let b = src[i];
                let g = src[i + 1];
                let r = src[i + 2];
                let a = src[i + 3];
                if a > 0 {
                    has_alpha = true;
                }
                if r > 0 || g > 0 || b > 0 {
                    has_rgb = true;
                }
                rgba[i] = r;
                rgba[i + 1] = g;
                rgba[i + 2] = b;
                rgba[i + 3] = a;
            }
            if !has_alpha && has_rgb {
                for i in (0..byte_len).step_by(4) {
                    if rgba[i] > 0 || rgba[i + 1] > 0 || rgba[i + 2] > 0 {
                        rgba[i + 3] = 255;
                    }
                }
            }
        }

        SelectObject(hdc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);

        if !drawn || !has_rgb {
            return None;
        }

        let mut png_bytes = Vec::with_capacity(2048);
        {
            let mut enc = png::Encoder::new(&mut png_bytes, size as u32, size as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header().ok()?;
            writer.write_image_data(&rgba).ok()?;
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
        Some(format!("data:image/png;base64,{}", b64))
    }
}

fn extract_exe_icon_data_url(file_path: &str) -> Option<String> {
    if file_path.is_empty() || !Path::new(file_path).exists() {
        return None;
    }
    let wide: Vec<u16> = std::ffi::OsStr::new(file_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let mut sfi = SHFILEINFOW::default();
        let res = SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut sfi),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        );
        if res == 0 || sfi.hIcon.is_invalid() {
            return None;
        }
        let data = hicon_to_data_url(sfi.hIcon);
        let _ = DestroyIcon(sfi.hIcon);
        data
    }
}

fn extract_hwnd_icon_data_url(hwnd: HWND) -> Option<String> {
    if hwnd.0.is_null() {
        return None;
    }
    unsafe {
        for kind in [ICON_BIG, ICON_SMALL2, ICON_SMALL] {
            let mut res: usize = 0;
            let ok = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                60,
                Some(&mut res),
            );
            if ok.0 != 0 && res != 0 {
                if let Some(url) = hicon_to_data_url(HICON(res as *mut _)) {
                    return Some(url);
                }
            }
        }
        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let h = GetClassLongPtrW(hwnd, idx);
            if h != 0 {
                if let Some(url) = hicon_to_data_url(HICON(h as *mut _)) {
                    return Some(url);
                }
            }
        }
    }
    None
}

fn extract_uwp_package_logo_data_url(exe_path: &str) -> Option<String> {
    let lower_path = exe_path.to_lowercase();
    if !lower_path.contains("windowsapps") {
        return None;
    }
    let mut cur = Path::new(exe_path).parent()?;
    for _ in 0..3 {
        for sub in ["Assets", "Images", "assets", "images"] {
            let dir = cur.join(sub);
            if !dir.is_dir() {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            let mut best: Option<(i32, PathBuf)> = None;
            for entry in entries.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
                if !ext.eq_ignore_ascii_case("png") {
                    continue;
                }
                let name = p
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                if name.contains("wide")
                    || name.contains("splash")
                    || name.contains("badge")
                    || name.contains("contrast-white")
                    || name.contains("contrast-black")
                {
                    continue;
                }
                let mut score = 0;
                if name.contains("square44x44logo") || name.contains("applist") {
                    score += 50;
                } else if name.contains("storelogo") || name.contains("square150x150") {
                    score += 35;
                } else if name.contains("logo") || name.contains("icon") {
                    score += 20;
                } else {
                    continue;
                }
                if name.contains("targetsize-48") || name.contains("targetsize-32") || name.contains("scale-200") {
                    score += 20;
                } else if name.contains("scale-100") || name.contains("targetsize-24") {
                    score += 10;
                }
                if name.contains("altform-unplated") {
                    score += 15;
                }
                if best.as_ref().map(|(bs, _)| score > *bs).unwrap_or(true) {
                    best = Some((score, p));
                }
            }
            if let Some((_, logo_path)) = best {
                if let Ok(bytes) = fs::read(&logo_path) {
                    if !bytes.is_empty() && bytes.len() <= 256 * 1024 {
                        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
                        return Some(format!("data:image/png;base64,{}", b64));
                    }
                }
            }
        }
        cur = match cur.parent() {
            Some(p) => p,
            None => break,
        };
    }
    None
}

fn find_running_exe_for_app(target_app: &str) -> Option<String> {
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return None;
        };
        let mut pe = PROCESSENTRY32W::default();
        pe.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found: Option<String> = None;
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                if let Some((exe, stem)) = pid_to_exe_and_stem(pe.th32ProcessID) {
                    if let Some(friendly) = friendly_app_name(&stem) {
                        if friendly.eq_ignore_ascii_case(target_app) {
                            found = Some(exe);
                            break;
                        }
                    }
                }
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
        found
    }
}

fn scan_shortcuts_dir(dir: &Path, target_lower: &str, depth: u8) -> Option<PathBuf> {
    if depth == 0 || !dir.is_dir() {
        return None;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return None;
    };
    let mut partial: Option<PathBuf> = None;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            if let Some(hit) = scan_shortcuts_dir(&p, target_lower, depth - 1) {
                return Some(hit);
            }
        } else if p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("lnk"))
            .unwrap_or(false)
        {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_lowercase();
            if stem == target_lower {
                return Some(p);
            }
            if partial.is_none()
                && (stem.contains(target_lower)
                    || (target_lower == "vs code" && stem.contains("visual studio code"))
                    || (target_lower == "chrome" && stem.contains("google chrome"))
                    || (target_lower == "edge" && stem.contains("microsoft edge")))
            {
                partial = Some(p);
            }
        }
    }
    partial
}

fn find_start_menu_shortcut_for_app(target_app: &str) -> Option<String> {
    let target_lower = target_app.trim().to_lowercase();
    if target_lower.len() < 2 {
        return None;
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        roots.push(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Ok(progdata) = std::env::var("ProgramData") {
        roots.push(PathBuf::from(progdata).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Ok(userprofile) = std::env::var("USERPROFILE") {
        roots.push(PathBuf::from(userprofile).join("Desktop"));
    }
    for root in roots {
        if let Some(p) = scan_shortcuts_dir(&root, &target_lower, 3) {
            return Some(p.to_string_lossy().to_string());
        }
    }
    None
}

fn resolve_icon_for_app(
    app_name: &str,
    exe_path: Option<&str>,
    hwnd: Option<HWND>,
) -> Option<String> {
    if let Some(p) = exe_path {
        if !p.is_empty() {
            if let Some(uwp) = extract_uwp_package_logo_data_url(p) {
                return Some(uwp);
            }
            if let Some(ico) = extract_exe_icon_data_url(p) {
                return Some(ico);
            }
        }
    }
    if let Some(h) = hwnd {
        if let Some(ico) = extract_hwnd_icon_data_url(h) {
            return Some(ico);
        }
    }
    if exe_path.map(|s| s.is_empty()).unwrap_or(true) {
        if let Some(running_exe) = find_running_exe_for_app(app_name) {
            if let Some(uwp) = extract_uwp_package_logo_data_url(&running_exe) {
                return Some(uwp);
            }
            if let Some(ico) = extract_exe_icon_data_url(&running_exe) {
                return Some(ico);
            }
        }
    }
    if let Some(lnk) = find_start_menu_shortcut_for_app(app_name) {
        if let Some(ico) = extract_exe_icon_data_url(&lnk) {
            return Some(ico);
        }
    }
    None
}

struct ChildPidSearch {
    host_pid: u32,
    found_pid: u32,
}

unsafe extern "system" fn enum_uwp_child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let st = &mut *(lparam.0 as *mut ChildPidSearch);
    let mut cpid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut cpid));
    if cpid != 0 && cpid != st.host_pid {
        st.found_pid = cpid;
        return BOOL(0);
    }
    BOOL(1)
}

pub struct ScreenTimeMonitor {
    file_path: PathBuf,
    date_key: String,
    app_seconds: HashMap<String, u64>,
    app_exe_paths: HashMap<String, String>,
    app_icons: HashMap<String, String>,
    app_icon_tried: HashSet<String>,
    hourly_seconds: [u64; 24],
    history: HashMap<String, (HashMap<String, u64>, [u64; 24])>,
    dirty_ticks: u32,
    backfill_done: bool,
}

impl ScreenTimeMonitor {
    fn parse_day_obj(v: &Value) -> (HashMap<String, u64>, [u64; 24]) {
        let mut apps = HashMap::new();
        let mut hourly = [0u64; 24];
        if let Some(obj) = v.get("apps").and_then(|a| a.as_object()) {
            for (k, val) in obj {
                if let Some(sec) = val.as_u64() {
                    if let Some(clean) = friendly_app_name(k) {
                        *apps.entry(clean).or_insert(0) += sec;
                    }
                }
            }
        }
        if let Some(arr) = v.get("hourly").and_then(|h| h.as_array()) {
            for (i, val) in arr.iter().enumerate().take(24) {
                if let Some(sec) = val.as_u64() {
                    hourly[i] = sec;
                }
            }
        }
        (apps, hourly)
    }

    pub fn new(data_dir: PathBuf) -> Self {
        let file_path = data_dir.join("screentime.json");
        let (today, _) = local_date_and_hour();
        let mut app_seconds = HashMap::new();
        let mut app_exe_paths = HashMap::new();
        let mut hourly_seconds = [0u64; 24];
        let mut history: HashMap<String, (HashMap<String, u64>, [u64; 24])> = HashMap::new();
        if let Ok(raw) = fs::read_to_string(&file_path) {
            if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                if let Some(hist_obj) = v.get("history").and_then(|h| h.as_object()) {
                    for (dk, dv) in hist_obj {
                        let parsed = Self::parse_day_obj(dv);
                        if !parsed.0.is_empty() {
                            history.insert(dk.clone(), parsed);
                        }
                    }
                }
                if let Some(paths) = v.get("exePaths").and_then(|p| p.as_object()) {
                    for (k, val) in paths {
                        if let Some(p) = val.as_str() {
                            if let Some(clean) = friendly_app_name(k) {
                                app_exe_paths.insert(clean, p.to_string());
                            }
                        }
                    }
                }
                let saved_date = v.get("date").and_then(|d| d.as_str()).unwrap_or("");
                let (parsed_apps, parsed_hourly) = Self::parse_day_obj(&v);
                if saved_date == today.as_str() {
                    app_seconds = parsed_apps;
                    hourly_seconds = parsed_hourly;
                } else if !saved_date.is_empty() && !parsed_apps.is_empty() {
                    history.insert(saved_date.to_string(), (parsed_apps, parsed_hourly));
                }
            }
        }
        Self {
            file_path,
            date_key: today,
            app_seconds,
            app_exe_paths,
            app_icons: HashMap::new(),
            app_icon_tried: HashSet::new(),
            hourly_seconds,
            history,
            dirty_ticks: 0,
            backfill_done: false,
        }
    }

    fn backfill_missing_icons(&mut self) {
        if self.backfill_done {
            return;
        }
        self.backfill_done = true;
        let mut combined: HashMap<String, u64> = self.app_seconds.clone();
        let ykey = prev_date_key(&self.date_key);
        if let Some((yapps, _)) = self.history.get(&ykey) {
            for (k, v) in yapps {
                *combined.entry(k.clone()).or_insert(0) += *v;
            }
        }
        let mut list: Vec<(String, u64)> = combined.into_iter().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1));
        for (app, _) in list.into_iter().take(12) {
            if self.app_icons.contains_key(&app) || self.app_icons.len() >= 32 {
                continue;
            }
            let saved_exe = self.app_exe_paths.get(&app).map(|s| s.as_str());
            if let Some(icon) = resolve_icon_for_app(&app, saved_exe, None) {
                self.app_icons.insert(app, icon);
            }
        }
    }

    fn foreground_app_info() -> Option<(String, String, HWND)> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let (mut exe_path, mut stem) = pid_to_exe_and_stem(pid)?;

            // Unwrap UWP ApplicationFrameHost to find the real underlying app (e.g. WhatsApp, Settings, Photos)
            if stem.eq_ignore_ascii_case("ApplicationFrameHost") {
                let mut search = ChildPidSearch {
                    host_pid: pid,
                    found_pid: 0,
                };
                let _ = EnumChildWindows(
                    hwnd,
                    Some(enum_uwp_child_proc),
                    LPARAM(&mut search as *mut _ as isize),
                );
                if search.found_pid != 0 {
                    if let Some((child_exe, child_stem)) = pid_to_exe_and_stem(search.found_pid) {
                        exe_path = child_exe;
                        stem = child_stem;
                    }
                }
                if stem.eq_ignore_ascii_case("ApplicationFrameHost") {
                    let mut wbuf = [0u16; 128];
                    let wlen = GetWindowTextW(hwnd, &mut wbuf);
                    if wlen > 0 {
                        let title = String::from_utf16_lossy(&wbuf[..wlen as usize]).trim().to_string();
                        if !title.is_empty() {
                            return Some((title, exe_path, hwnd));
                        }
                    }
                    return None;
                }
            }

            let name = friendly_app_name(&stem)?;
            Some((name, exe_path, hwnd))
        }
    }

    pub fn tick(&mut self, delta_secs: u64) {
        self.backfill_missing_icons();
        let (today, hour) = local_date_and_hour();
        if today != self.date_key {
            if !self.app_seconds.is_empty() {
                self.history.insert(
                    self.date_key.clone(),
                    (self.app_seconds.clone(), self.hourly_seconds),
                );
                // Retain only the 7 most recent days in history
                if self.history.len() > 7 {
                    let mut keys: Vec<String> = self.history.keys().cloned().collect();
                    keys.sort();
                    while keys.len() > 7 {
                        if let Some(oldest) = keys.first().cloned() {
                            self.history.remove(&oldest);
                            keys.remove(0);
                        }
                    }
                }
            }
            self.date_key = today;
            self.app_seconds.clear();
            self.hourly_seconds = [0u64; 24];
            self.save();
        }
        // Pause accumulation when user is AFK / idle >= 60s
        if is_user_idle_60s() {
            return;
        }
        let clamped = delta_secs.min(10);
        if let Some((app, exe_path, hwnd)) = Self::foreground_app_info() {
            *self.app_seconds.entry(app.clone()).or_insert(0) += clamped;
            if !exe_path.is_empty() {
                self.app_exe_paths
                    .entry(app.clone())
                    .or_insert_with(|| exe_path.clone());
            }
            if !self.app_icons.contains_key(&app)
                && !self.app_icon_tried.contains(&app)
                && self.app_icons.len() < 32
            {
                self.app_icon_tried.insert(app.clone());
                if let Some(icon) = resolve_icon_for_app(&app, Some(&exe_path), Some(hwnd)) {
                    self.app_icons.insert(app, icon);
                }
            }
            self.hourly_seconds[hour] = self.hourly_seconds[hour].saturating_add(clamped);
            self.dirty_ticks += 1;
            if self.dirty_ticks >= 15 {
                self.dirty_ticks = 0;
                self.save();
            }
        }
    }

    pub fn reset(&mut self) {
        self.app_seconds.clear();
        self.app_exe_paths.clear();
        self.app_icons.clear();
        self.app_icon_tried.clear();
        self.hourly_seconds = [0u64; 24];
        self.save();
    }

    pub fn save(&self) {
        let mut hist_map = serde_json::Map::new();
        for (dk, (apps, hourly)) in &self.history {
            hist_map.insert(
                dk.clone(),
                json!({
                    "apps": apps,
                    "hourly": hourly.to_vec()
                }),
            );
        }
        let _ = fs::write(
            &self.file_path,
            serde_json::to_string_pretty(&json!({
                "date": self.date_key,
                "apps": self.app_seconds,
                "exePaths": self.app_exe_paths,
                "hourly": self.hourly_seconds.to_vec(),
                "history": Value::Object(hist_map)
            }))
            .unwrap_or_default(),
        );
    }

    fn build_day_json(
        &self,
        date_key: &str,
        apps_map: &HashMap<String, u64>,
        hourly: &[u64; 24],
    ) -> Value {
        let mut list: Vec<(&String, &u64)> = apps_map.iter().collect();
        list.sort_by(|a, b| b.1.cmp(a.1));
        let total: u64 = apps_map.values().sum();

        let mut cat_totals: HashMap<&'static str, u64> = HashMap::new();
        for (name, sec) in apps_map {
            *cat_totals.entry(categorize_app(name)).or_insert(0) += *sec;
        }
        let mut cats: Vec<Value> = cat_totals
            .into_iter()
            .filter(|(_, s)| *s > 0)
            .map(|(cat, sec)| json!({ "name": cat, "seconds": sec }))
            .collect();
        cats.sort_by(|a, b| {
            let sb = b.get("seconds").and_then(|v| v.as_u64()).unwrap_or(0);
            let sa = a.get("seconds").and_then(|v| v.as_u64()).unwrap_or(0);
            sb.cmp(&sa)
        });

        let top: Vec<Value> = list
            .into_iter()
            .take(5)
            .map(|(name, sec)| {
                json!({
                    "name": name,
                    "seconds": *sec,
                    "category": categorize_app(name),
                    "icon": self.app_icons.get(name).cloned()
                })
            })
            .collect();

        json!({
            "date": date_key,
            "totalSeconds": total,
            "hourly": hourly.to_vec(),
            "categories": cats,
            "apps": top
        })
    }

    pub fn to_json(&self) -> Value {
        let mut today_val =
            self.build_day_json(&self.date_key, &self.app_seconds, &self.hourly_seconds);
        let ykey = prev_date_key(&self.date_key);
        let y_val = if let Some((yapps, yhourly)) = self.history.get(&ykey) {
            self.build_day_json(&ykey, yapps, yhourly)
        } else {
            self.build_day_json(&ykey, &HashMap::new(), &[0u64; 24])
        };
        if let Some(obj) = today_val.as_object_mut() {
            obj.insert("yesterday".to_string(), y_val);
        }
        today_val
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_friendly_names_and_categories() {
        assert_eq!(friendly_app_name("Code"), Some("VS Code".to_string()));
        assert_eq!(friendly_app_name("msedge"), Some("Edge".to_string()));
        assert_eq!(friendly_app_name("WhatsApp.Root"), Some("WhatsApp".to_string()));
        assert_eq!(friendly_app_name("LockApp"), None);
        assert_eq!(friendly_app_name("DynamicWindows"), None);
        assert_eq!(categorize_app("VS Code"), "Productivity");
        assert_eq!(categorize_app("Chrome"), "Browsers");
        assert_eq!(categorize_app("Discord"), "Social");
        assert_eq!(categorize_app("Spotify"), "Entertainment");
    }
}
