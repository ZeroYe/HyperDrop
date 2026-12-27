//! Native Windows Wi-Fi Direct GC (SoftAP client) joiner for inbound MiShare transfers.
//!
//! HyperOS (CN) phones insist on upgrading `pcmanager:miLyraShareTransfer` to `MEDIUM_P2P` (32):
//! the phone starts a regular 5 GHz WPA2-PSK SoftAP (`DIRECT-...`) and sends credentials in
//! `LinkUpgradeFrame::ServerAvailable`. On Windows PCs with a Wi-Fi adapter, this module joins
//! that SoftAP temporarily via native `wlanapi.dll` (with hidden `netsh wlan` fallback), runs the
//! secondary KCP link pinned to the `192.168.49.x` interface (never dropping wired Ethernet), and
//! removes the profile + restores the previous WLAN SSID once the direct link ends.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};

static P2P_ACTIVE_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Returns `true` while an inbound P2P SoftAP join, active direct transfer, or
/// WLAN profile restore is in progress so network-change handlers do not tear down sessions.
pub fn is_p2p_busy() -> bool {
    P2P_ACTIVE_COUNT.load(Ordering::Acquire) > 0
}

#[cfg(target_os = "windows")]
struct P2pBusyGuard;

#[cfg(target_os = "windows")]
impl P2pBusyGuard {
    fn enter() -> Self {
        P2P_ACTIVE_COUNT.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

#[cfg(target_os = "windows")]
impl Drop for P2pBusyGuard {
    fn drop(&mut self) {
        P2P_ACTIVE_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Clone, Debug)]
pub struct WlanAdapterInfo {
    pub interface_name: String,
    pub mac_address: String,
    pub connected_ssid: Option<String>,
}

fn line_marks_radio_off(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    lower.contains("hardware off")
        || lower.contains("software off")
        || lower == "off"
        || lower.contains("硬件 关")
        || lower.contains("软件 关")
        || lower.contains("硬件: 关")
        || lower.contains("软件: 关")
        || lower.contains("硬件：关")
        || lower.contains("软件：关")
        || lower == "关"
}

/// Parse `netsh wlan show interfaces` output (English or Simplified Chinese) across
/// one or more WLAN adapters, ignoring adapters with hardware/software radio turned off
/// and preferring a connected adapter when multiple usable adapters are present.
pub fn parse_wlan_interfaces(text: &str) -> Option<WlanAdapterInfo> {
    #[derive(Default)]
    struct AdapterDraft {
        iface: Option<String>,
        mac: Option<String>,
        connected: bool,
        ssid: Option<String>,
        radio_off: bool,
        in_radio_section: bool,
    }

    let mut drafts: Vec<AdapterDraft> = Vec::new();
    let mut current: Option<AdapterDraft> = None;

    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() {
            if let Some(d) = current.as_mut() {
                d.in_radio_section = false;
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if (key == "name" || key == "名称") && !val.is_empty() {
                if let Some(prev) = current.take() {
                    drafts.push(prev);
                }
                current = Some(AdapterDraft {
                    iface: Some(val.to_string()),
                    ..Default::default()
                });
                continue;
            }
            let Some(d) = current.as_mut() else {
                continue;
            };
            d.in_radio_section = false;
            if (key == "physical address" || key == "物理地址")
                && d.mac.is_none()
                && val.len() >= 17
            {
                d.mac = Some(val.to_ascii_lowercase());
            } else if key == "state" || key == "状态" {
                let lv = val.to_ascii_lowercase();
                if lv == "connected" || lv == "已连接" {
                    d.connected = true;
                }
            } else if key == "ssid" && !val.is_empty() && d.connected && d.ssid.is_none() {
                d.ssid = Some(val.to_string());
            } else if key == "radio status" || key == "无线电状态" {
                d.in_radio_section = true;
                if line_marks_radio_off(val) {
                    d.radio_off = true;
                }
            } else if key == "hardware" || key == "硬件" || key == "software" || key == "软件" {
                if line_marks_radio_off(val) {
                    d.radio_off = true;
                }
            }
        } else if let Some(d) = current.as_mut() {
            // `netsh wlan show interfaces` prints `Software On/Off` (`软件 开/关`) on a
            // continuation line without a colon directly beneath `Radio status`.
            if d.in_radio_section || line_marks_radio_off(line) {
                if line_marks_radio_off(line) {
                    d.radio_off = true;
                }
                d.in_radio_section = false;
            }
        }
    }
    if let Some(last) = current {
        drafts.push(last);
    }

    let mut fallback: Option<WlanAdapterInfo> = None;
    for d in drafts {
        if d.radio_off {
            continue;
        }
        let (Some(interface_name), Some(mac_address)) = (d.iface, d.mac) else {
            continue;
        };
        let info = WlanAdapterInfo {
            interface_name,
            mac_address,
            connected_ssid: d.ssid,
        };
        if d.connected {
            return Some(info);
        }
        if fallback.is_none() {
            fallback = Some(info);
        }
    }
    fallback
}

#[cfg(target_os = "windows")]
mod imp {
    use super::{WlanAdapterInfo, parse_wlan_interfaces};
    use crate::{
        Result,
        common::write_private_file_sync,
        protocol::messages::upgrade::{self, UpgradeOffer},
        session::{LinkKind, Session, SessionEvent, SessionState, UpgradePhysicalParams},
        transport::{lan::PhysicalIo, link::MEDIUM_P2P, net_bypass},
    };
    use anyhow::{Context, bail, ensure};
    use std::{
        net::{Ipv4Addr, SocketAddr},
        os::windows::process::CommandExt,
        path::PathBuf,
        process::Command,
        sync::{
            Arc, Mutex, OnceLock,
            atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        },
        time::{Duration, Instant},
    };
    use tokio::sync::broadcast;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const JOIN_TIMEOUT: Duration = Duration::from_secs(14);
    const P2P_WIRED_REUSE_GRACE: Duration = Duration::from_secs(15);
    const WLAN_PROFILE_USER: u32 = 2;
    const WLAN_INTF_OPCODE_CURRENT_CONNECTION: u32 = 7;
    const WLAN_INTERFACE_STATE_CONNECTED: u32 = 1;
    const WLAN_CONNECTION_MODE_PROFILE: u32 = 0;
    const DOT11_BSS_TYPE_INFRASTRUCTURE: u32 = 1;
    const WLAN_NOTIFICATION_SOURCE_NONE: u32 = 0;
    const WLAN_NOTIFICATION_SOURCE_ACM: u32 = 0x0000_0008;
    const WLAN_NOTIFICATION_ACM_SCAN_COMPLETE: u32 = 7;
    const WLAN_NOTIFICATION_ACM_SCAN_FAIL: u32 = 8;
    const WLAN_NOTIFICATION_ACM_CONNECTION_COMPLETE: u32 = 10;
    const WLAN_NOTIFICATION_ACM_CONNECTION_ATTEMPT_FAIL: u32 = 11;
    const WLAN_NOTIFICATION_ACM_DISCONNECTED: u32 = 21;

    #[repr(C)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WlanInterfaceInfo {
        guid: Guid,
        description: [u16; 256],
        state: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WlanInterfaceInfoList {
        num_items: u32,
        index: u32,
        items: [WlanInterfaceInfo; 1],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Dot11Ssid {
        ssid_length: u32,
        ssid: [u8; 32],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WlanNotificationData {
        notification_source: u32,
        notification_code: u32,
        interface_guid: Guid,
        data_size: u32,
        data: *mut core::ffi::c_void,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct WlanConnectionParameters {
        mode: u32,
        profile: *const u16,
        dot11_ssid: *const Dot11Ssid,
        desired_bssid_list: *const core::ffi::c_void,
        bss_type: u32,
        flags: u32,
    }

    #[link(name = "wlanapi")]
    unsafe extern "system" {
        fn WlanOpenHandle(
            client_version: u32,
            reserved: *mut core::ffi::c_void,
            negotiated_version: *mut u32,
            client_handle: *mut isize,
        ) -> u32;
        fn WlanCloseHandle(client_handle: isize, reserved: *mut core::ffi::c_void) -> u32;
        fn WlanEnumInterfaces(
            client_handle: isize,
            reserved: *mut core::ffi::c_void,
            interface_list: *mut *mut WlanInterfaceInfoList,
        ) -> u32;
        fn WlanFreeMemory(memory: *mut core::ffi::c_void);
        fn WlanSetProfile(
            client_handle: isize,
            interface_guid: *const Guid,
            flags: u32,
            profile_xml: *const u16,
            all_user_profile_security: *const u16,
            overwrite: i32,
            reserved: *mut core::ffi::c_void,
            reason_code: *mut u32,
        ) -> u32;
        fn WlanScan(
            client_handle: isize,
            interface_guid: *const Guid,
            dot11_ssid: *const Dot11Ssid,
            ie_data: *const core::ffi::c_void,
            reserved: *mut core::ffi::c_void,
        ) -> u32;
        fn WlanConnect(
            client_handle: isize,
            interface_guid: *const Guid,
            params: *const WlanConnectionParameters,
            reserved: *mut core::ffi::c_void,
        ) -> u32;
        fn WlanDisconnect(
            client_handle: isize,
            interface_guid: *const Guid,
            reserved: *mut core::ffi::c_void,
        ) -> u32;
        fn WlanDeleteProfile(
            client_handle: isize,
            interface_guid: *const Guid,
            profile_name: *const u16,
            reserved: *mut core::ffi::c_void,
        ) -> u32;
        fn WlanQueryInterface(
            client_handle: isize,
            interface_guid: *const Guid,
            op_code: u32,
            reserved: *mut core::ffi::c_void,
            data_size: *mut u32,
            data: *mut *mut u8,
            value_type: *mut u32,
        ) -> u32;
        fn WlanRegisterNotification(
            client_handle: isize,
            notif_source: u32,
            ignore_duplicate: i32,
            func_callback: Option<
                unsafe extern "system" fn(*mut WlanNotificationData, *mut core::ffi::c_void),
            >,
            callback_context: *mut core::ffi::c_void,
            reserved: *mut core::ffi::c_void,
            prev_notif_source: *mut u32,
        ) -> u32;
    }

    struct AcmNotifyState {
        target_guid: Guid,
        target_profile_utf16: Vec<u16>,
        connected: AtomicBool,
        scan_done: AtomicBool,
        connect_failed: AtomicBool,
        last_reason: AtomicU32,
    }

    struct WlanAcmGuard {
        handle: isize,
        // Held behind a raw pointer so `Drop` unregisters the callback synchronously
        // BEFORE freeing `Box<AcmNotifyState>` (prevents use-after-free).
        state_ptr: *mut AcmNotifyState,
    }

    impl WlanAcmGuard {
        fn is_connected(&self) -> bool {
            unsafe { (*self.state_ptr).connected.load(Ordering::Acquire) }
        }

        fn reset_connect_state(&self) {
            unsafe {
                (*self.state_ptr).connected.store(false, Ordering::Release);
                (*self.state_ptr)
                    .connect_failed
                    .store(false, Ordering::Release);
            }
        }

        fn reset_scan_done(&self) {
            unsafe { (*self.state_ptr).scan_done.store(false, Ordering::Release) };
        }

        fn is_scan_done(&self) -> bool {
            unsafe { (*self.state_ptr).scan_done.load(Ordering::Acquire) }
        }

        fn take_connect_failed(&self) -> Option<u32> {
            unsafe {
                if (*self.state_ptr)
                    .connect_failed
                    .swap(false, Ordering::AcqRel)
                {
                    Some((*self.state_ptr).last_reason.load(Ordering::Acquire))
                } else {
                    None
                }
            }
        }

        fn last_reason(&self) -> u32 {
            unsafe { (*self.state_ptr).last_reason.load(Ordering::Acquire) }
        }
    }

    impl Drop for WlanAcmGuard {
        fn drop(&mut self) {
            // Unregistering with `WLAN_NOTIFICATION_SOURCE_NONE` synchronously waits for any
            // in-flight callback to return before `Box::from_raw` reclaims `AcmNotifyState`.
            unsafe {
                let _ = WlanRegisterNotification(
                    self.handle,
                    WLAN_NOTIFICATION_SOURCE_NONE,
                    1,
                    None,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                );
                drop(Box::from_raw(self.state_ptr));
            }
        }
    }

    unsafe extern "system" fn wlan_acm_callback(
        data: *mut WlanNotificationData,
        context: *mut core::ffi::c_void,
    ) {
        if data.is_null() || context.is_null() {
            return;
        }
        let (notif, state) = unsafe { (&*data, &*(context as *const AcmNotifyState)) };
        if notif.notification_source != WLAN_NOTIFICATION_SOURCE_ACM
            || notif.interface_guid != state.target_guid
        {
            return;
        }
        if matches!(
            notif.notification_code,
            WLAN_NOTIFICATION_ACM_SCAN_COMPLETE | WLAN_NOTIFICATION_ACM_SCAN_FAIL
        ) {
            state.scan_done.store(true, Ordering::Release);
            return;
        }
        if !matches!(
            notif.notification_code,
            WLAN_NOTIFICATION_ACM_CONNECTION_COMPLETE
                | WLAN_NOTIFICATION_ACM_CONNECTION_ATTEMPT_FAIL
                | WLAN_NOTIFICATION_ACM_DISCONNECTED
        ) {
            return;
        }
        // `WLAN_CONNECTION_NOTIFICATION_DATA` layout:
        // offset 0: u32 wlanConnectionMode, offset 4: [u16; 256] strProfileName (512B),
        // offset 516: DOT11_SSID (36B), offset 552: u32 dot11BssType,
        // offset 556: i32 bSecurityEnabled, offset 560: u32 wlanReasonCode.
        if notif.data.is_null() || (notif.data_size as usize) < 516 {
            return;
        }
        let profile_matches = {
            let mut buf = [0u16; 256];
            unsafe {
                core::ptr::copy_nonoverlapping(
                    notif.data.cast::<u8>().add(4),
                    buf.as_mut_ptr().cast::<u8>(),
                    512,
                );
            }
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            buf[..len] == state.target_profile_utf16[..]
        };
        if !profile_matches {
            return;
        }
        let reason_code = if (notif.data_size as usize) >= 564 {
            unsafe { core::ptr::read_unaligned(notif.data.cast::<u8>().add(560).cast::<u32>()) }
        } else {
            0
        };
        match notif.notification_code {
            WLAN_NOTIFICATION_ACM_CONNECTION_COMPLETE => {
                if reason_code == 0 {
                    state.connected.store(true, Ordering::Release);
                    state.connect_failed.store(false, Ordering::Release);
                } else {
                    state.connected.store(false, Ordering::Release);
                    state.last_reason.store(reason_code, Ordering::Release);
                    state.connect_failed.store(true, Ordering::Release);
                }
            }
            WLAN_NOTIFICATION_ACM_DISCONNECTED => {
                state.connected.store(false, Ordering::Release);
            }
            WLAN_NOTIFICATION_ACM_CONNECTION_ATTEMPT_FAIL => {
                state.connected.store(false, Ordering::Release);
                if reason_code != 0 {
                    state.last_reason.store(reason_code, Ordering::Release);
                }
            }
            _ => {}
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn make_dot11_ssid(ssid: &str) -> Option<Dot11Ssid> {
        let bytes = ssid.as_bytes();
        if bytes.is_empty() || bytes.len() > 32 {
            return None;
        }
        let mut buf = [0u8; 32];
        buf[..bytes.len()].copy_from_slice(bytes);
        Some(Dot11Ssid {
            ssid_length: bytes.len() as u32,
            ssid: buf,
        })
    }

    struct WlanSession {
        handle: isize,
        guid: Guid,
    }

    impl WlanSession {
        fn open_primary() -> Option<Self> {
            let mut negotiated = 0u32;
            let mut handle = 0isize;
            let rc = unsafe { WlanOpenHandle(2, core::ptr::null_mut(), &mut negotiated, &mut handle) };
            if rc != 0 || handle == 0 {
                return None;
            }
            let mut list_ptr: *mut WlanInterfaceInfoList = core::ptr::null_mut();
            let rc = unsafe { WlanEnumInterfaces(handle, core::ptr::null_mut(), &mut list_ptr) };
            if rc != 0 || list_ptr.is_null() {
                unsafe {
                    let _ = WlanCloseHandle(handle, core::ptr::null_mut());
                }
                return None;
            }
            let guid = unsafe {
                let count = (*list_ptr).num_items as usize;
                let base = (*list_ptr).items.as_ptr();
                let mut chosen: Option<Guid> = None;
                for idx in 0..count {
                    let item = &*base.add(idx);
                    if item.state == WLAN_INTERFACE_STATE_CONNECTED {
                        chosen = Some(item.guid);
                        break;
                    }
                    if chosen.is_none() {
                        chosen = Some(item.guid);
                    }
                }
                WlanFreeMemory(list_ptr.cast());
                chosen
            };
            let Some(guid) = guid else {
                unsafe {
                    let _ = WlanCloseHandle(handle, core::ptr::null_mut());
                }
                return None;
            };
            Some(Self { handle, guid })
        }

        /// Open a handle targeting a previously captured adapter GUID so cleanup on
        /// multi-Wi-Fi hosts only ever touches the adapter that joined the P2P SoftAP.
        fn open_guid(guid: Guid) -> Option<Self> {
            let mut negotiated = 0u32;
            let mut handle = 0isize;
            let rc = unsafe { WlanOpenHandle(2, core::ptr::null_mut(), &mut negotiated, &mut handle) };
            if rc != 0 || handle == 0 {
                return None;
            }
            Some(Self { handle, guid })
        }

        /// Query the active WLAN profile name.
        /// - `Ok(Some(name))`: connected to `name`
        /// - `Ok(None)`: disconnected / associating (`ERROR_INVALID_STATE = 5023`)
        /// - `Err(rc)`: query denied or failed (e.g. `ERROR_ACCESS_DENIED = 5` on Win11 24H2)
        fn query_current_profile_name(&self) -> std::result::Result<Option<String>, u32> {
            const ERROR_INVALID_STATE: u32 = 5023;
            let mut size = 0u32;
            let mut data: *mut u8 = core::ptr::null_mut();
            let mut vtype = 0u32;
            let rc = unsafe {
                WlanQueryInterface(
                    self.handle,
                    &self.guid,
                    WLAN_INTF_OPCODE_CURRENT_CONNECTION,
                    core::ptr::null_mut(),
                    &mut size,
                    &mut data,
                    &mut vtype,
                )
            };
            if rc != 0 {
                if !data.is_null() {
                    unsafe { WlanFreeMemory(data.cast()) };
                }
                return if rc == ERROR_INVALID_STATE {
                    Ok(None)
                } else {
                    Err(rc)
                };
            }
            if data.is_null() || (size as usize) < 8 + 512 {
                if !data.is_null() {
                    unsafe { WlanFreeMemory(data.cast()) };
                }
                return Ok(None);
            }
            let name = unsafe {
                let is_state = u32::from_ne_bytes(*(data as *const [u8; 4]));
                let out = if is_state == WLAN_INTERFACE_STATE_CONNECTED {
                    let slice = core::slice::from_raw_parts(data.add(8) as *const u16, 256);
                    let s = utf16_z_to_string(slice);
                    (!s.is_empty()).then_some(s)
                } else {
                    None
                };
                WlanFreeMemory(data.cast());
                out
            };
            Ok(name)
        }

        fn current_profile_name(&self) -> Option<String> {
            self.query_current_profile_name().ok().flatten()
        }

        fn set_profile(&self, xml: &str) -> std::result::Result<(), (u32, u32)> {
            let wxml = wide(xml);
            let mut reason = 0u32;
            let rc = unsafe {
                WlanSetProfile(
                    self.handle,
                    &self.guid,
                    WLAN_PROFILE_USER,
                    wxml.as_ptr(),
                    core::ptr::null(),
                    1,
                    core::ptr::null_mut(),
                    &mut reason,
                )
            };
            if rc == 0 { Ok(()) } else { Err((rc, reason)) }
        }

        fn scan_ssid(&self, ssid: &str) -> u32 {
            let Some(dot11) = make_dot11_ssid(ssid) else {
                return 1;
            };
            unsafe {
                WlanScan(
                    self.handle,
                    &self.guid,
                    &dot11,
                    core::ptr::null(),
                    core::ptr::null_mut(),
                )
            }
        }

        fn register_acm_notifications(&self, target_profile: &str) -> Option<WlanAcmGuard> {
            let state_ptr = Box::into_raw(Box::new(AcmNotifyState {
                target_guid: self.guid,
                target_profile_utf16: target_profile.encode_utf16().collect(),
                connected: AtomicBool::new(false),
                scan_done: AtomicBool::new(false),
                connect_failed: AtomicBool::new(false),
                last_reason: AtomicU32::new(0),
            }));
            let mut prev_source = 0u32;
            let rc = unsafe {
                WlanRegisterNotification(
                    self.handle,
                    WLAN_NOTIFICATION_SOURCE_ACM,
                    1,
                    Some(wlan_acm_callback),
                    state_ptr.cast(),
                    core::ptr::null_mut(),
                    &mut prev_source,
                )
            };
            if rc == 0 {
                Some(WlanAcmGuard {
                    handle: self.handle,
                    state_ptr,
                })
            } else {
                unsafe {
                    drop(Box::from_raw(state_ptr));
                }
                None
            }
        }

        fn connect_profile(&self, name: &str) -> u32 {
            let wname = wide(name);
            let params = WlanConnectionParameters {
                mode: WLAN_CONNECTION_MODE_PROFILE,
                profile: wname.as_ptr(),
                dot11_ssid: core::ptr::null(),
                desired_bssid_list: core::ptr::null(),
                bss_type: DOT11_BSS_TYPE_INFRASTRUCTURE,
                flags: 0,
            };
            unsafe { WlanConnect(self.handle, &self.guid, &params, core::ptr::null_mut()) }
        }

        fn disconnect(&self) {
            unsafe {
                let _ = WlanDisconnect(self.handle, &self.guid, core::ptr::null_mut());
            }
        }

        fn delete_profile(&self, name: &str) {
            let wname = wide(name);
            unsafe {
                let _ = WlanDeleteProfile(
                    self.handle,
                    &self.guid,
                    wname.as_ptr(),
                    core::ptr::null_mut(),
                );
            }
        }
    }

    impl Drop for WlanSession {
        fn drop(&mut self) {
            unsafe {
                let _ = WlanCloseHandle(self.handle, core::ptr::null_mut());
            }
        }
    }

    #[cfg(test)]
    pub(super) fn check_wlan_struct_sizes() {
        assert_eq!(core::mem::size_of::<Guid>(), 16);
        assert_eq!(core::mem::size_of::<Dot11Ssid>(), 36);
        assert_eq!(core::mem::size_of::<WlanInterfaceInfo>(), 532);
        assert_eq!(core::mem::size_of::<WlanInterfaceInfoList>(), 540);
        assert_eq!(core::mem::size_of::<WlanNotificationData>(), 40);
        assert_eq!(core::mem::size_of::<WlanConnectionParameters>(), 40);
    }

    fn hidden_cmd(program: &str) -> Command {
        let mut cmd = Command::new(program);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    fn run_netsh(args: &[&str]) -> std::io::Result<std::process::Output> {
        hidden_cmd("netsh").args(args).output()
    }

    fn read_interfaces_utf8() -> Option<String> {
        let out = hidden_cmd("cmd")
            .args(["/c", "chcp 65001 >nul && netsh wlan show interfaces"])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn detect_windows_wlan() -> Option<WlanAdapterInfo> {
        let text = read_interfaces_utf8()?;
        parse_wlan_interfaces(&text)
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&apos;")
    }

    fn build_wpa2_profile_xml(ssid: &str, password: &str) -> String {
        let escaped_ssid = xml_escape(ssid);
        let escaped_pw = xml_escape(password);
        let hex_ssid = hex::encode_upper(ssid.as_bytes());
        format!(
            r#"<?xml version="1.0"?>
<WLANProfile xmlns="http://www.microsoft.com/networking/WLAN/profile/v1">
  <name>{escaped_ssid}</name>
  <SSIDConfig>
    <SSID>
      <hex>{hex_ssid}</hex>
      <name>{escaped_ssid}</name>
    </SSID>
    <nonBroadcast>true</nonBroadcast>
  </SSIDConfig>
  <connectionType>ESS</connectionType>
  <connectionMode>manual</connectionMode>
  <MSM>
    <security>
      <authEncryption>
        <authentication>WPA2PSK</authentication>
        <encryption>AES</encryption>
        <useOneX>false</useOneX>
      </authEncryption>
      <sharedKey>
        <keyType>passPhrase</keyType>
        <protected>false</protected>
        <keyMaterial>{escaped_pw}</keyMaterial>
      </sharedKey>
    </security>
  </MSM>
</WLANProfile>
"#
        )
    }

    struct P2pProfileGuard {
        iface: String,
        temp_ssid: String,
        prev_ssid: Option<String>,
        guid: Option<Guid>,
        cleaned: bool,
    }

    impl P2pProfileGuard {
        fn cleanup(&mut self) {
            if self.cleaned {
                return;
            }
            self.cleaned = true;
            let wlan = match self.guid {
                Some(guid) => WlanSession::open_guid(guid),
                None => WlanSession::open_primary(),
            };
            if let Some(wlan) = wlan {
                let current_state = wlan.query_current_profile_name();
                // Disconnect only when confirmed on our temporary P2P SSID (or if Win11
                // denied readback) so an expiring parked guard never disrupts a newer join.
                let still_on_temp = match &current_state {
                    Ok(Some(cur)) => cur == &self.temp_ssid,
                    Ok(None) => false,
                    Err(_) => true,
                };
                let confirmed_disconnected = matches!(current_state, Ok(None));
                if still_on_temp {
                    wlan.disconnect();
                }
                wlan.delete_profile(&self.temp_ssid);
                if (still_on_temp || confirmed_disconnected)
                    && let Some(ref prev) = self.prev_ssid
                {
                    tracing::info!(
                        "[p2p] restoring previous WLAN profile on interface={} (ssid={prev})",
                        self.iface
                    );
                    let _ = wlan.connect_profile(prev);
                } else {
                    tracing::info!(
                        "[p2p] removed temporary P2P WLAN profile on interface={}",
                        self.iface
                    );
                }
                return;
            }
            let _ = run_netsh(&[
                "wlan",
                "disconnect",
                &format!("interface={}", self.iface),
            ]);
            let _ = run_netsh(&[
                "wlan",
                "delete",
                "profile",
                &format!("name={}", self.temp_ssid),
                &format!("interface={}", self.iface),
            ]);
            if let Some(ref prev) = self.prev_ssid {
                tracing::info!(
                    "[p2p] restoring previous WLAN profile on interface={} (ssid={prev})",
                    self.iface
                );
                let _ = run_netsh(&[
                    "wlan",
                    "connect",
                    &format!("name={prev}"),
                    &format!("interface={}", self.iface),
                ]);
            } else {
                tracing::info!(
                    "[p2p] removed temporary P2P WLAN profile on interface={}",
                    self.iface
                );
            }
        }
    }

    impl Drop for P2pProfileGuard {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    struct ParkedP2pGuard {
        generation: u64,
        guard: P2pProfileGuard,
    }

    static PARKED_P2P_GUARD: OnceLock<Mutex<Option<ParkedP2pGuard>>> = OnceLock::new();
    static PARKED_P2P_GEN: AtomicU64 = AtomicU64::new(1);

    fn parked_p2p_slot() -> &'static Mutex<Option<ParkedP2pGuard>> {
        PARKED_P2P_GUARD.get_or_init(|| Mutex::new(None))
    }

    fn take_parked_p2p_guard() -> Option<P2pProfileGuard> {
        let mut slot = parked_p2p_slot().lock().unwrap_or_else(|e| e.into_inner());
        slot.take().map(|p| p.guard)
    }

    /// Clean up any parked wired-PC P2P SoftAP association immediately (called on daemon shutdown).
    pub fn flush_parked_p2p_guard() {
        if let Some(mut parked) = take_parked_p2p_guard() {
            let _busy = super::P2pBusyGuard::enter();
            tracing::info!("[p2p] flushing parked P2P profile on shutdown");
            parked.cleanup();
        }
    }

    /// Returns true when the host has an active non-WLAN wired LAN IPv4 adapter, meaning
    /// keeping the temporary Wi-Fi Direct SoftAP warm for 15s cannot disrupt Internet access.
    fn has_wired_lan_interface(wlan_iface: &str) -> bool {
        let Ok(ifaces) = if_addrs::get_if_addrs() else {
            return false;
        };
        let wlan_lower = wlan_iface.to_ascii_lowercase();
        for iface in ifaces {
            let std::net::IpAddr::V4(ip) = iface.ip() else {
                continue;
            };
            let oct = ip.octets();
            if ip.is_loopback()
                || ip.is_link_local()
                || !ip.is_private()
                || oct[..3] == [192, 168, 49]
            {
                continue;
            }
            let lower = iface.name.to_ascii_lowercase();
            if (!wlan_lower.is_empty() && lower == wlan_lower)
                || lower.contains("wi-fi")
                || lower.contains("wifi")
                || lower.contains("wlan")
                || lower.contains("wireless")
                || lower.contains("无线")
            {
                continue;
            }
            if net_bypass::is_tunnel_or_virtual_adapter_ip(ip) {
                continue;
            }
            return true;
        }
        false
    }

    fn park_p2p_guard_for_wired_reuse(guard: P2pProfileGuard) {
        let generation = PARKED_P2P_GEN.fetch_add(1, Ordering::AcqRel);
        let replaced = {
            let mut slot = parked_p2p_slot().lock().unwrap_or_else(|e| e.into_inner());
            slot.replace(ParkedP2pGuard { generation, guard })
        };
        if let Some(mut old) = replaced {
            tokio::task::spawn_blocking(move || {
                let _busy = super::P2pBusyGuard::enter();
                old.guard.cleanup();
            });
        }
        tracing::info!(
            "[p2p] wired LAN detected: keeping SoftAP profile warm for {}s reuse window (gen={generation})",
            P2P_WIRED_REUSE_GRACE.as_secs()
        );
        tokio::spawn(async move {
            tokio::time::sleep(P2P_WIRED_REUSE_GRACE).await;
            let expired = {
                let mut slot = parked_p2p_slot().lock().unwrap_or_else(|e| e.into_inner());
                if slot.as_ref().is_some_and(|p| p.generation == generation) {
                    slot.take().map(|p| p.guard)
                } else {
                    None
                }
            };
            if let Some(mut guard) = expired {
                let _ = tokio::task::spawn_blocking(move || {
                    let _busy = super::P2pBusyGuard::enter();
                    tracing::info!(
                        "[p2p] reuse grace expired (gen={generation}); releasing temporary SoftAP profile"
                    );
                    guard.cleanup();
                })
                .await;
            }
        });
    }

    fn find_p2p_local_ip(kcp_ip: Ipv4Addr, client_ip: Option<Ipv4Addr>) -> Option<Ipv4Addr> {
        let ifaces = if_addrs::get_if_addrs().ok()?;
        let prefix = kcp_ip.octets();
        if let Some(exact) = client_ip {
            for i in &ifaces {
                if let std::net::IpAddr::V4(v4) = i.ip()
                    && v4 == exact
                {
                    return Some(v4);
                }
            }
        }
        for i in &ifaces {
            if let std::net::IpAddr::V4(v4) = i.ip()
                && !v4.is_loopback()
                && !v4.is_unspecified()
                && v4.octets()[..3] == prefix[..3]
            {
                return Some(v4);
            }
        }
        None
    }

    fn probe_p2p_udp_ready(local_ip: Ipv4Addr, kcp_ip: Ipv4Addr, kcp_port: u16) -> bool {
        if net_bypass::interface_index_for_ipv4(local_ip).is_none() {
            return false;
        }
        let Ok(sock) = std::net::UdpSocket::bind((local_ip, 0)) else {
            return false;
        };
        net_bypass::pin_std_udp_to_local(&sock, local_ip);
        sock.connect(SocketAddr::from((kcp_ip, kcp_port))).is_ok()
    }

    fn join_softap_blocking(
        iface: &str,
        ssid: &str,
        password: &str,
        kcp_ip: Ipv4Addr,
        kcp_port: u16,
        client_ip: Option<Ipv4Addr>,
        deadline: Instant,
    ) -> Result<(Ipv4Addr, P2pProfileGuard)> {
        ensure!(!ssid.is_empty() && ssid.len() <= 32, "invalid P2P SSID length");
        ensure!(!password.is_empty(), "empty P2P passphrase");

        let xml = build_wpa2_profile_xml(ssid, password);

        // Fast native path via wlanapi.dll: zero subprocess spawns, WPA2 passphrase never touches disk!
        if let Some(wlan) = WlanSession::open_primary() {
            let prev_ssid = wlan.current_profile_name().filter(|s| s != ssid);
            match wlan.set_profile(&xml) {
                Ok(()) => {
                    let mut guard = P2pProfileGuard {
                        iface: iface.to_string(),
                        temp_ssid: ssid.to_string(),
                        prev_ssid,
                        guid: Some(wlan.guid),
                        cleaned: false,
                    };
                    let acm = wlan.register_acm_notifications(ssid);
                    let join_start = Instant::now();
                    let mut assoc_ms: Option<u128> = None;
                    let mut connected_issued = false;
                    let mut scanned_once = false;
                    let mut need_fallback_scan = false;
                    let mut connect_issued_at: Option<Instant> = None;
                    let mut connect_attempts: u32 = 0;
                    let mut connect_failures: u32 = 0;
                    let mut acm_fail_count: u32 = 0;
                    let mut last_acm_reason: u32 = 0;
                    let mut last_connect_try = Instant::now() - Duration::from_secs(5);
                    let mut last_profile_query = Instant::now() - Duration::from_secs(1);
                    let mut last_profile_match = false;
                    let mut quick_retry_at: Option<Instant> = None;
                    let mut fall_back_to_netsh = false;

                    let trigger_directed_scan = |max_wait: Duration| {
                        if let Some(ref acm_guard) = acm {
                            acm_guard.reset_scan_done();
                        }
                        if wlan.scan_ssid(ssid) == 0 {
                            let wait_until = (Instant::now() + max_wait).min(deadline);
                            while Instant::now() < wait_until {
                                if acm.as_ref().is_some_and(WlanAcmGuard::is_scan_done) {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(20));
                            }
                        }
                    };

                    while Instant::now() < deadline {
                        let acm_connected = acm.as_ref().is_some_and(WlanAcmGuard::is_connected);
                        if acm_connected {
                            assoc_ms.get_or_insert_with(|| join_start.elapsed().as_millis());
                        }
                        if !acm_connected
                            && let Some(ref acm_guard) = acm
                            && let Some(reason) = acm_guard.take_connect_failed()
                        {
                            acm_fail_count += 1;
                            last_acm_reason = reason;
                            // Transient ACM errors such as 0x2800b (CONNECT_CALL_FAIL) happen
                            // if the phone's SoftAP beacon is still spinning up. Retry quickly
                            // once, then run at most one non-overlapping directed scan.
                            tracing::debug!(
                                "[p2p] WlanConnect attempt #{connect_attempts} ended with ACM reason=0x{reason:x} for ssid={ssid}; scheduling retry"
                            );
                            if connect_attempts <= 1 {
                                quick_retry_at =
                                    Some(Instant::now() + Duration::from_millis(200));
                            } else if !scanned_once {
                                need_fallback_scan = true;
                                quick_retry_at = Some(Instant::now());
                            } else {
                                quick_retry_at =
                                    Some(Instant::now() + Duration::from_millis(800));
                            }
                        }
                        let ssid_ready = if !connected_issued {
                            false
                        } else if acm_connected {
                            true
                        } else {
                            if last_profile_query.elapsed() >= Duration::from_millis(100) {
                                last_profile_query = Instant::now();
                                last_profile_match = match wlan.query_current_profile_name() {
                                    Ok(Some(cur)) => cur == ssid,
                                    Ok(None) => false,
                                    Err(_) => connect_issued_at
                                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(250)),
                                };
                            }
                            last_profile_match
                        };
                        if ssid_ready
                            && let Some(local_ip) = find_p2p_local_ip(kcp_ip, client_ip)
                            && probe_p2p_udp_ready(local_ip, kcp_ip, kcp_port)
                        {
                            tracing::info!(
                                "[p2p] joined phone GO subnet via wlanapi interface={iface} local_ip={local_ip} peer_kcp={kcp_ip} elapsed_ms={} assoc_ms={assoc_ms:?} attempts={connect_attempts} acm_fails={acm_fail_count} last_acm=0x{last_acm_reason:x}",
                                join_start.elapsed().as_millis()
                            );
                            return Ok((local_ip, guard));
                        }
                        let retry_after = if acm_connected {
                            // Already associated at L2; wait for DHCP without interrupting via redundant WlanConnect.
                            Duration::from_secs(10)
                        } else if connected_issued {
                            Duration::from_millis(2500)
                        } else {
                            Duration::from_millis(0)
                        };
                        let quick_due = !acm_connected
                            && quick_retry_at.is_some_and(|t| Instant::now() >= t);
                        if !connected_issued || quick_due || last_connect_try.elapsed() >= retry_after
                        {
                            quick_retry_at = None;
                            // Do NOT call WlanScan before the initial WlanConnect: with
                            // `<nonBroadcast>true</nonBroadcast>` in the profile, wlansvc sends
                            // an immediate active probe without colliding with an app-initiated
                            // scan. Only fall back to a single full-wait directed scan if direct
                            // WlanConnect fails twice.
                            if need_fallback_scan && !scanned_once {
                                scanned_once = true;
                                need_fallback_scan = false;
                                trigger_directed_scan(Duration::from_millis(2500));
                            }
                            if let Some(ref acm_guard) = acm {
                                acm_guard.reset_connect_state();
                            }
                            last_profile_match = false;
                            connect_attempts += 1;
                            let rc = wlan.connect_profile(ssid);
                            last_connect_try = Instant::now();
                            if rc == 0 {
                                connected_issued = true;
                                connect_issued_at.get_or_insert_with(Instant::now);
                            } else {
                                connect_failures += 1;
                                tracing::warn!(
                                    "[p2p] WlanConnect failed (code={rc}, attempt={connect_failures}) for ssid={ssid}"
                                );
                                if !connected_issued && connect_failures >= 3 {
                                    fall_back_to_netsh = true;
                                    break;
                                }
                            }
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if !fall_back_to_netsh {
                        let last_acm = acm
                            .as_ref()
                            .map(WlanAcmGuard::last_reason)
                            .filter(|&r| r != 0);
                        guard.cleanup();
                        if let Some(reason) = last_acm {
                            bail!(
                                "timed out waiting for DHCP address in P2P subnet {kcp_ip}/24 on {iface} (last ACM reason=0x{reason:x}, attempts={connect_attempts}, acm_fails={acm_fail_count})"
                            );
                        }
                        bail!(
                            "timed out waiting for DHCP address in P2P subnet {kcp_ip}/24 on {iface} (attempts={connect_attempts})"
                        );
                    }
                    guard.cleanup();
                }
                Err((rc, reason)) => {
                    tracing::warn!(
                        "[p2p] WlanSetProfile failed (code={rc} reason={reason}); falling back to netsh"
                    );
                }
            }
        }

        // Fallback if wlanapi handle could not be opened or WlanConnect failed.
        let ssid_owned = ssid.to_string();
        let prev_handle = std::thread::spawn(move || {
            detect_windows_wlan()
                .and_then(|info| info.connected_ssid)
                .filter(|s| s != &ssid_owned)
        });

        let xml_path: PathBuf =
            std::env::temp_dir().join(format!("mi-p2p-{}.xml", uuid::Uuid::new_v4().simple()));
        write_private_file_sync(&xml_path, xml.as_bytes())
            .context("write temporary WLAN profile XML")?;

        let add_res = run_netsh(&[
            "wlan",
            "add",
            "profile",
            &format!("filename={}", xml_path.display()),
            &format!("interface={iface}"),
            "user=current",
        ]);
        let _ = std::fs::remove_file(&xml_path);
        let prev_ssid = prev_handle.join().ok().flatten();

        let add_out = add_res.context("invoke netsh wlan add profile")?;
        if !add_out.status.success() {
            bail!(
                "netsh wlan add profile failed: status={:?}",
                add_out.status.code()
            );
        }

        let mut guard = P2pProfileGuard {
            iface: iface.to_string(),
            temp_ssid: ssid.to_string(),
            prev_ssid,
            guid: None,
            cleaned: false,
        };

        let mut connected_issued = false;
        let mut connect_issued_at: Option<Instant> = None;
        let mut last_connect_try = Instant::now() - Duration::from_secs(5);
        while Instant::now() < deadline {
            if connected_issued
                && connect_issued_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(250))
                && let Some(local_ip) = find_p2p_local_ip(kcp_ip, client_ip)
                && probe_p2p_udp_ready(local_ip, kcp_ip, kcp_port)
            {
                tracing::info!(
                    "[p2p] joined phone GO subnet on interface={iface} local_ip={local_ip} peer_kcp={kcp_ip}"
                );
                return Ok((local_ip, guard));
            }
            let retry_after = if connected_issued {
                Duration::from_millis(1800)
            } else {
                Duration::from_millis(350)
            };
            if !connected_issued || last_connect_try.elapsed() >= retry_after {
                let conn = run_netsh(&[
                    "wlan",
                    "connect",
                    &format!("name={ssid}"),
                    &format!("interface={iface}"),
                ]);
                last_connect_try = Instant::now();
                if let Ok(out) = conn
                    && out.status.success()
                {
                    connected_issued = true;
                    connect_issued_at.get_or_insert_with(Instant::now);
                }
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        guard.cleanup();
        bail!("timed out waiting for DHCP address in P2P subnet {kcp_ip}/24 on {iface}");
    }

    async fn bind_and_connect_p2p_udp(
        local_ip: Ipv4Addr,
        peer: SocketAddr,
        deadline: Instant,
    ) -> std::io::Result<Arc<tokio::net::UdpSocket>> {
        let retry_until = (Instant::now() + Duration::from_millis(1500)).min(deadline);
        loop {
            match net_bypass::bind_udp_to_local(local_ip).await {
                Ok(sock) => match sock.connect(peer).await {
                    Ok(()) => return Ok(Arc::new(sock)),
                    Err(e)
                        if e.kind() == std::io::ErrorKind::AddrNotAvailable
                            && Instant::now() < retry_until =>
                    {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                    Err(e) => return Err(e),
                },
                Err(e)
                    if e.kind() == std::io::ErrorKind::AddrNotAvailable
                        && Instant::now() < retry_until =>
                {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    async fn handle_offer(
        session: &Session,
        full: u32,
        offer: UpgradeOffer,
        iface: String,
        own_mac: String,
        timeout: Duration,
    ) -> Result<()> {
        if !offer.medium.is_p2p() {
            return Ok(());
        }
        let busy_guard = super::P2pBusyGuard::enter();
        let deadline = Instant::now() + timeout;
        let ssid = offer.wifi.ssid.clone();
        let password = offer.wifi.password.clone();
        let kcp_ip = offer.wifi.kcp_ip;
        let kcp_port = offer.wifi.kcp_port;
        let client_ip = offer.wifi.client_ip;
        let server_id = offer.server_id.clone();

        tracing::info!(
            "[p2p] joining phone GO ssid={ssid} ch={} kcp={kcp_ip}:{kcp_port} via interface={iface}",
            offer.wifi.channel
        );

        let join_res = tokio::task::spawn_blocking(move || {
            if let Some(mut parked) = take_parked_p2p_guard() {
                if parked.temp_ssid == ssid
                    && parked.iface.eq_ignore_ascii_case(&iface)
                    && let Some(local_ip) = find_p2p_local_ip(kcp_ip, client_ip)
                    && probe_p2p_udp_ready(local_ip, kcp_ip, kcp_port)
                {
                    tracing::info!(
                        "[p2p] reused warm SoftAP association (0ms rejoin) interface={iface} local_ip={local_ip}"
                    );
                    return Ok((local_ip, parked));
                }
                // Different SSID or IP expired: release old parked profile before fresh join.
                parked.cleanup();
            }
            join_softap_blocking(
                &iface, &ssid, &password, kcp_ip, kcp_port, client_ip, deadline,
            )
        })
        .await
        .context("P2P join worker panicked")?;

        let (local_ip, mut guard) = match join_res {
            Ok(pair) => pair,
            Err(e) => {
                let _ = session.cancel_link_upgrade(full).await;
                return Err(e);
            }
        };

        let peer = SocketAddr::from((kcp_ip, kcp_port));
        let socket = match bind_and_connect_p2p_udp(local_ip, peer, deadline).await {
            Ok(sock) => sock,
            Err(e) => {
                let _ = session.cancel_link_upgrade(full).await;
                guard.cleanup();
                return Err(anyhow::Error::from(e).context("bind secondary P2P UDP socket"));
            }
        };
        let tunnel_port = socket.local_addr().ok().map(|a| a.port());
        let introduction = upgrade::introduction(
            session.account().short_id().as_bytes(),
            &server_id,
            &own_mac,
            offer.medium,
        );
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .max(Duration::from_secs(4));

        if let Err(e) = session
            .upgrade_physical(UpgradePhysicalParams {
                io: PhysicalIo {
                    socket,
                    peer,
                    incoming: None,
                },
                medium: MEDIUM_P2P,
                full,
                introduction,
                tunnel_port,
                local: local_ip,
                peer: kcp_ip,
                timeout: remaining,
            })
            .await
        {
            let _ = session.cancel_link_upgrade(full).await;
            guard.cleanup();
            return Err(e.context("attach secondary P2P physical link"));
        }

        tracing::info!(
            "[p2p] session={} secondary P2P link active: {local_ip} -> {kcp_ip}:{kcp_port}",
            session.log_id()
        );

        // Keep temporary WLAN association alive while secondary Direct link is active;
        // on wired-LAN PCs park it for 15s so consecutive transfers rejoin in 0ms, otherwise
        // immediately remove the profile and restore previous Wi-Fi.
        let sess_watch = session.clone();
        let mut events = session.events();
        tokio::spawn(async move {
            let mut saw_direct = sess_watch.link_kind() == Some(LinkKind::Direct);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(2)) => {
                        if sess_watch.is_closed() {
                            break;
                        }
                        let kind = sess_watch.link_kind();
                        if kind == Some(LinkKind::Direct) {
                            saw_direct = true;
                        } else if saw_direct {
                            break;
                        }
                    }
                    ev = events.recv() => match ev {
                        Ok(SessionEvent::State(SessionState::Active { kind })) => {
                            if kind == LinkKind::Direct {
                                saw_direct = true;
                            } else if saw_direct {
                                break;
                            }
                        }
                        Ok(SessionEvent::Disconnected(_))
                        | Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        _ => {}
                    }
                }
            }
            if !sess_watch.is_closed() && has_wired_lan_interface(&guard.iface) {
                park_p2p_guard_for_wired_reuse(guard);
            } else {
                let _ = tokio::task::spawn_blocking(move || guard.cleanup()).await;
            }
            drop(busy_guard);
        });

        Ok(())
    }

    pub fn spawn_inbound_p2p_handler(
        session: Session,
        wlan_iface: String,
        own_mac: String,
    ) -> tokio::task::JoinHandle<()> {
        let mut events = session.events();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(SessionEvent::LinkUpgrade {
                        full,
                        outgoing: false,
                        frame,
                        ..
                    }) => match UpgradeOffer::decode(&frame) {
                        Ok(Some(offer)) if offer.medium.is_p2p() => {
                            if let Err(err) = handle_offer(
                                &session,
                                full,
                                offer,
                                wlan_iface.clone(),
                                own_mac.clone(),
                                JOIN_TIMEOUT,
                            )
                            .await
                            {
                                tracing::warn!(
                                    "[p2p] session={} inbound P2P upgrade failed full={full}: {err:#}",
                                    session.log_id()
                                );
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            tracing::warn!(
                                "[p2p] session={} failed to decode LinkUpgrade offer full={full}: {err:#}",
                                session.log_id()
                            );
                            let _ = session.cancel_link_upgrade(full).await;
                        }
                    },
                    Ok(SessionEvent::Disconnected(_))
                    | Err(broadcast::error::RecvError::Closed) => break,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    _ => {}
                }
            }
        })
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    use super::WlanAdapterInfo;
    use crate::session::Session;

    pub fn detect_windows_wlan() -> Option<WlanAdapterInfo> {
        None
    }

    pub fn flush_parked_p2p_guard() {}

    pub fn spawn_inbound_p2p_handler(
        _session: Session,
        _wlan_iface: String,
        _own_mac: String,
    ) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async {})
    }
}

pub use imp::{detect_windows_wlan, flush_parked_p2p_guard, spawn_inbound_p2p_handler};

/// Helper for tests and diagnostics.
pub const DEFAULT_P2P_JOIN_TIMEOUT: Duration = Duration::from_secs(14);

#[cfg(test)]
mod tests {
    use super::parse_wlan_interfaces;

    #[test]
    fn parses_english_and_disconnected_wlan() {
        let sample = "\
There is 1 interface on the system:
    Name                   : WLAN
    Description            : Realtek 8852CE WiFi 6E PCI-E NIC
    Physical address       : 9C:C7:D3:86:DE:4A
    State                  : disconnected
    Radio status           : Hardware On
                             Software On
";
        let info = parse_wlan_interfaces(sample).unwrap();
        assert_eq!(info.interface_name, "WLAN");
        assert_eq!(info.mac_address, "9c:c7:d3:86:de:4a");
        assert_eq!(info.connected_ssid, None);
    }

    #[test]
    fn rejects_english_and_chinese_radio_software_off() {
        let en = "\
There is 1 interface on the system:
    Name                   : WLAN
    Physical address       : 9C:C7:D3:86:DE:4A
    State                  : disconnected
    Radio status           : Hardware On
                             Software Off
";
        assert!(parse_wlan_interfaces(en).is_none());

        let zh = "\
系统上有 1 个接口:
    名称                   : WLAN
    物理地址               : 9c:c7:d3:86:de:4a
    状态                   : 已断开连接
    无线电状态             : 硬件 开
                             软件 关
";
        assert!(parse_wlan_interfaces(zh).is_none());
    }

    #[test]
    fn multi_adapter_skips_radio_off_and_prefers_connected() {
        let sample = "\
There are 2 interfaces on the system:
    Name                   : WLAN 1
    Physical address       : aa:bb:cc:dd:ee:01
    State                  : disconnected
    Radio status           : Hardware Off
                             Software On

    Name                   : WLAN 2
    Physical address       : aa:bb:cc:dd:ee:02
    State                  : connected
    SSID                   : ZeroYe
    Radio status           : Hardware On
                             Software On
";
        let info = parse_wlan_interfaces(sample).unwrap();
        assert_eq!(info.interface_name, "WLAN 2");
        assert_eq!(info.mac_address, "aa:bb:cc:dd:ee:02");
        assert_eq!(info.connected_ssid.as_deref(), Some("ZeroYe"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn wlan_api_struct_layouts_match_windows_sdk() {
        super::imp::check_wlan_struct_sizes();
    }

    #[test]
    fn parses_connected_utf8_ssid() {
        let sample = "\
    名称                   : WLAN
    物理地址               : 9c:c7:d3:86:de:4a
    状态                   : 已连接
    SSID                   : 今川金
    无线电状态             : 硬件 开
                             软件 开
";
        let info = parse_wlan_interfaces(sample).unwrap();
        assert_eq!(info.interface_name, "WLAN");
        assert_eq!(info.connected_ssid.as_deref(), Some("今川金"));
    }
}
