//! User-mode Windows Core Audio `IPolicyConfig` Host Mute Manager (V5 M4).
//! - Automatically discovers `Steam Streaming Speakers` / `VB-Audio Virtual Cable` / `CABLE Input`.
//! - Switches Windows default audio output to the virtual sink during remote sessions so the
//!   local PC speakers stay silent while WASAPI loopback still captures crisp 48kHz stereo for iPad!
//! - Saves original default physical speaker ID to `%APPDATA%\LumaDesk\saved_audio_device.txt`
//!   so disconnect, Panic Hook, or sudden power loss ALWAYS restores physical audio on next boot.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{anyhow, Context, Result};
use tracing::{info, warn};
use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::{
    eCapture, eCommunications, eConsole, eMultimedia, eRender, EDataFlow, ERole,
    IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ,
};

// Undocumented-but-stable Windows 10/11 IPolicyConfig COM CLSID & IID
const CLSID_POLICY_CONFIG_CLIENT: GUID =
    GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const IID_IPOLICY_CONFIG: GUID = GUID::from_u128(0xf8679f50_850a_41cf_9c72_430f290290c8);

/// Minimal COM vtable layout for `IPolicyConfig` up to `SetDefaultEndpoint` (slot 13).
#[repr(C)]
struct IPolicyConfigVtbl {
    query_interface: usize,
    add_ref: usize,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    get_mix_format: usize,
    get_device_format: usize,
    reset_device_format: usize,
    set_device_format: usize,
    get_processing_period: usize,
    set_processing_period: usize,
    get_share_mode: usize,
    set_share_mode: usize,
    get_property_value: usize,
    set_property_value: usize,
    set_default_endpoint:
        unsafe extern "system" fn(*mut std::ffi::c_void, PCWSTR, ERole) -> HRESULT,
}

#[repr(C)]
struct IPolicyConfigRaw {
    vtbl: *const IPolicyConfigVtbl,
}

fn saved_audio_backup_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(|a| PathBuf::from(a).join("Strata"))
        .unwrap_or_else(|_| PathBuf::from("StrataData"));
    let _ = std::fs::create_dir_all(&base);
    base.join("saved_audio_device.txt")
}

fn saved_mic_backup_path() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(|a| PathBuf::from(a).join("Strata"))
        .unwrap_or_else(|_| PathBuf::from("StrataData"));
    let _ = std::fs::create_dir_all(&base);
    base.join("saved_mic_device.txt")
}

fn wide_null_to_string(pw: PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    unsafe {
        let mut len = 0usize;
        while *pw.0.add(len) != 0 && len < 1024 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pw.0, len))
    }
}

#[derive(Debug, Clone)]
pub struct AudioEndpointInfo {
    pub id: String,
    pub friendly_name: String,
    pub is_virtual_sink: bool,
}

pub fn enumerate_active_render_endpoints() -> Result<Vec<AudioEndpointInfo>> {
    enumerate_active_endpoints(eRender)
}

pub fn enumerate_active_capture_endpoints() -> Result<Vec<AudioEndpointInfo>> {
    enumerate_active_endpoints(eCapture)
}

fn enumerate_active_endpoints(flow: EDataFlow) -> Result<Vec<AudioEndpointInfo>> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("CoCreateInstance(MMDeviceEnumerator) failed")?;
        let collection = enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)?;
        let count = collection.GetCount()?;
        let mut out = Vec::new();
        for i in 0..count {
            let Ok(dev) = collection.Item(i) else { continue };
            let Ok(id_pw) = dev.GetId() else { continue };
            let id = wide_null_to_string(id_pw);
            CoTaskMemFree(Some(id_pw.0 as *const _));

            let friendly_name = dev
                .OpenPropertyStore(STGM_READ)
                .ok()
                .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName).ok())
                .and_then(|pv| {
                    let s = PropVariantToStringAlloc(&pv).ok()?;
                    let name = wide_null_to_string(s);
                    CoTaskMemFree(Some(s.0 as *const _));
                    Some(name)
                })
                .unwrap_or_else(|| "Audio Device".to_string());

            let lower = friendly_name.to_lowercase();
            let is_virtual_sink = is_virtual_endpoint_name(flow, &lower);

            out.push(AudioEndpointInfo {
                id,
                friendly_name,
                is_virtual_sink,
            });
        }
        Ok(out)
    }
}

fn is_virtual_endpoint_name(flow: EDataFlow, lower_name: &str) -> bool {
    let common = lower_name.contains("steam streaming speakers")
        || lower_name.contains("virtual desktop audio")
        || lower_name.contains("vb-audio virtual cable");
    if flow == eCapture {
        common
            || lower_name.contains("cable output")
            || lower_name.contains("voicemeeter output")
            || lower_name.contains("voicemeeter aux output")
            || lower_name.contains("steam streaming microphone")
            || lower_name.contains("strata virtual mic")
    } else {
        common
            || lower_name.contains("cable input")
            || lower_name.contains("voicemeeter input")
            || lower_name.contains("voicemeeter aux input")
    }
}

pub fn get_default_capture_endpoint_id() -> Result<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = enumerator
            .GetDefaultAudioEndpoint(eCapture, eCommunications)
            .or_else(|_| enumerator.GetDefaultAudioEndpoint(eCapture, eConsole))?;
        let id_pw = dev.GetId()?;
        let id = wide_null_to_string(id_pw);
        CoTaskMemFree(Some(id_pw.0 as *const _));
        Ok(id)
    }
}

pub fn get_default_render_endpoint_id() -> Result<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let id_pw = dev.GetId()?;
        let id = wide_null_to_string(id_pw);
        CoTaskMemFree(Some(id_pw.0 as *const _));
        Ok(id)
    }
}

pub fn set_default_render_endpoint(device_id: &str) -> Result<()> {
    set_default_endpoint(device_id)
}

pub fn set_default_capture_endpoint(device_id: &str) -> Result<()> {
    set_default_endpoint(device_id)
}

fn set_default_endpoint(device_id: &str) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mut raw_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        #[link(name = "ole32")]
        extern "system" {
            fn CoCreateInstance(
                rclsid: *const GUID,
                punk_outer: *mut std::ffi::c_void,
                dw_cls_context: u32,
                riid: *const GUID,
                ppv: *mut *mut std::ffi::c_void,
            ) -> HRESULT;
        }
        let rc = CoCreateInstance(
            &CLSID_POLICY_CONFIG_CLIENT,
            std::ptr::null_mut(),
            CLSCTX_ALL.0,
            &IID_IPOLICY_CONFIG,
            &mut raw_ptr,
        );
        if rc.is_err() || raw_ptr.is_null() {
            return Err(anyhow!("CoCreateInstance(IPolicyConfig) failed: {rc:?}"));
        }

        let wide: Vec<u16> = device_id.encode_utf16().chain(std::iter::once(0)).collect();
        let obj = raw_ptr as *mut IPolicyConfigRaw;
        let vtbl = (*obj).vtbl;
        let hr1 = ((*vtbl).set_default_endpoint)(raw_ptr, PCWSTR(wide.as_ptr()), eConsole);
        let hr2 = ((*vtbl).set_default_endpoint)(raw_ptr, PCWSTR(wide.as_ptr()), eMultimedia);
        let hr3 = ((*vtbl).set_default_endpoint)(raw_ptr, PCWSTR(wide.as_ptr()), eCommunications);
        ((*vtbl).release)(raw_ptr);

        if hr1.is_err() && hr2.is_err() && hr3.is_err() {
            return Err(anyhow!("IPolicyConfig::SetDefaultEndpoint failed: {hr1:?}"));
        }
        Ok(())
    }
}

static SAVED_ORIGINAL_ID: Mutex<Option<String>> = Mutex::new(None);
static SAVED_ORIGINAL_MIC_ID: Mutex<Option<String>> = Mutex::new(None);

fn is_host_mute_speaker_sink(ep: &AudioEndpointInfo) -> bool {
    if !ep.is_virtual_sink {
        return false;
    }
    let lower = ep.friendly_name.to_lowercase();
    let is_virtual_mic_cable = lower.contains("cable input")
        || lower.contains("vb-audio virtual cable")
        || lower.contains("voicemeeter")
        || lower.contains("virtual audio cable");
    !is_virtual_mic_cable
        && (lower.contains("steam streaming speakers") || lower.contains("virtual desktop audio"))
}

fn select_host_mute_render_target(endpoints: &[AudioEndpointInfo]) -> Option<&AudioEndpointInfo> {
    endpoints.iter().find(|e| is_host_mute_speaker_sink(e))
}

/// Enables Host Mute by routing Windows audio to a dedicated non-mic virtual speaker sink
/// (`Steam Streaming Speakers` / `Virtual Desktop Audio`), NEVER falling back to VB-Cable
/// (`CABLE Input`) so desktop audio is never piped into virtual microphone inputs.
pub fn enable_host_mute() -> Result<String> {
    let endpoints = enumerate_active_render_endpoints()?;
    let virtual_ep = select_host_mute_render_target(&endpoints).ok_or_else(|| {
        anyhow!("未检测到独立虚拟静音声卡（Steam Streaming Speakers / Virtual Desktop Audio）；为避免将桌面声音误送入 VB-Cable 虚拟麦克风，已禁止回退到 CABLE Input")
    })?;

    let current_id = get_default_render_endpoint_id()?;
    if current_id != virtual_ep.id {
        let mut g = SAVED_ORIGINAL_ID.lock().unwrap();
        let backup = saved_audio_backup_path();
        if g.is_none() && !backup.exists()
            && endpoints.iter().any(|ep| ep.id == current_id && !ep.is_virtual_sink)
        {
            std::fs::write(backup, &current_id).context("保存原始音频设备失败")?;
            *g = Some(current_id.clone());
        }
        set_default_render_endpoint(&virtual_ep.id)?;
        info!(
            "Host Mute active: routed default audio to '{}'",
            virtual_ep.friendly_name
        );
    }
    Ok(virtual_ep.friendly_name.clone())
}

/// Switches Windows default communications/console microphone to the paired virtual cable output
/// (e.g. `CABLE Output`) while persisting the original physical mic ID for guaranteed restore.
pub fn enable_virtual_mic_default(capture_device_id: &str) -> Result<()> {
    let current_id = get_default_capture_endpoint_id().ok();
    if current_id.as_deref() == Some(capture_device_id) {
        return Ok(());
    }
    if let Some(orig) = current_id {
        let mut g = SAVED_ORIGINAL_MIC_ID.lock().unwrap();
        if g.is_none() {
            *g = Some(orig.clone());
            let _ = std::fs::write(saved_mic_backup_path(), &orig);
        }
    }
    set_default_capture_endpoint(capture_device_id)?;
    info!("Switched default Windows communications microphone to virtual cable output");
    Ok(())
}

fn select_capture_restore_target<'a>(
    endpoints: &'a [AudioEndpointInfo],
    orig_id: &str,
) -> Option<&'a AudioEndpointInfo> {
    endpoints
        .iter()
        .find(|ep| ep.id == orig_id && !ep.is_virtual_sink)
        .or_else(|| endpoints.iter().find(|ep| !ep.is_virtual_sink))
}

/// Restores the user's original physical microphone (safe on mic-off, disconnect, or crash recovery).
pub fn restore_original_mic_endpoint() -> bool {
    let saved = {
        let mut g = SAVED_ORIGINAL_MIC_ID.lock().unwrap();
        g.take().or_else(|| {
            let p = saved_mic_backup_path();
            let content = std::fs::read_to_string(&p).ok()?;
            let trimmed = content.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        })
    };

    let Some(orig_id) = saved else { return true };
    let restore = || {
        let endpoints = enumerate_active_capture_endpoints()?;
        let endpoint = select_capture_restore_target(&endpoints, &orig_id)
            .context("没有可用的物理麦克风采集设备")?;
        set_default_capture_endpoint(&endpoint.id)
    };
    match restore() {
        Ok(()) => {
            info!("Restored original physical Windows microphone endpoint");
            let _ = std::fs::remove_file(saved_mic_backup_path());
            true
        }
        Err(e) => {
            warn!("Failed to restore original microphone endpoint: {e}");
            SAVED_ORIGINAL_MIC_ID.lock().unwrap().get_or_insert(orig_id);
            false
        }
    }
}

/// Restores the user's original physical speakers (safe to call on disconnect, Panic Hook, or startup).
pub fn restore_original_audio_endpoint() -> bool {
    let saved = {
        let mut g = SAVED_ORIGINAL_ID.lock().unwrap();
        g.take().or_else(|| {
            let p = saved_audio_backup_path();
            let content = std::fs::read_to_string(&p).ok()?;
            let trimmed = content.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        })
    };

    let Some(orig_id) = saved else { return true };
    match set_default_render_endpoint(&orig_id) {
        Ok(()) => {
            info!("Restored original physical Windows audio output endpoint");
            let _ = std::fs::remove_file(saved_audio_backup_path());
            true
        }
        Err(e) => {
            warn!("Failed to restore audio endpoint: {e}");
            SAVED_ORIGINAL_ID.lock().unwrap().get_or_insert(orig_id);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumerates_audio_endpoints_and_detects_virtual_sink() {
        let eps = enumerate_active_render_endpoints().unwrap();
        let def = get_default_render_endpoint_id().unwrap();
        println!("Default render endpoint ID: {def}");
        for ep in &eps {
            println!("  - {} (virtual={})", ep.friendly_name, ep.is_virtual_sink);
        }
        assert!(!eps.is_empty(), "expected at least one active audio output");
    }

    #[test]
    fn capture_restore_prefers_saved_physical_mic_and_skips_virtual_cables() {
        assert!(is_virtual_endpoint_name(
            eCapture,
            "cable output (vb-audio virtual cable)"
        ));
        assert!(is_virtual_endpoint_name(
            eCapture,
            "voicemeeter output (vb-audio voicemeeter vaio)"
        ));
        assert!(!is_virtual_endpoint_name(
            eCapture,
            "microphone (realtek(r) audio)"
        ));

        let captures = vec![
            AudioEndpointInfo {
                id: "cap-virtual".into(),
                friendly_name: "CABLE Output (VB-Audio Virtual Cable)".into(),
                is_virtual_sink: true,
            },
            AudioEndpointInfo {
                id: "cap-phys-1".into(),
                friendly_name: "Microphone (USB Condenser)".into(),
                is_virtual_sink: false,
            },
            AudioEndpointInfo {
                id: "cap-phys-2".into(),
                friendly_name: "Microphone Array (Realtek Audio)".into(),
                is_virtual_sink: false,
            },
        ];

        // Prefers exact original physical mic
        let exact = select_capture_restore_target(&captures, "cap-phys-2").unwrap();
        assert_eq!(exact.id, "cap-phys-2");

        // Falls back to first non-virtual physical mic if original disappeared
        let fallback = select_capture_restore_target(&captures, "cap-missing").unwrap();
        assert_eq!(fallback.id, "cap-phys-1");

        // Never falls back to virtual cable if no physical mic exists
        let only_virtual = vec![captures[0].clone()];
        assert!(select_capture_restore_target(&only_virtual, "cap-missing").is_none());

        // Host Mute must never fall back to VB-Cable CABLE Input (which pipes desktop audio into CABLE Output mic)
        let cable_only = vec![AudioEndpointInfo {
            id: "ren-cable".into(),
            friendly_name: "CABLE Input (VB-Audio Virtual Cable)".into(),
            is_virtual_sink: true,
        }];
        assert!(select_host_mute_render_target(&cable_only).is_none());

        let with_steam = vec![
            cable_only[0].clone(),
            AudioEndpointInfo {
                id: "ren-steam".into(),
                friendly_name: "Steam Streaming Speakers".into(),
                is_virtual_sink: true,
            },
        ];
        assert_eq!(
            select_host_mute_render_target(&with_steam).map(|e| e.id.as_str()),
            Some("ren-steam")
        );
    }
}
