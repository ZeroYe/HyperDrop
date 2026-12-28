//! Shared authenticated loopback IPC protocol, manifest schema, and challenge-response
//! helpers used by the HyperDrop daemon host and isolated extension plugin processes.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use subtle::ConstantTimeEq;

/// Wire protocol version negotiated during `HelloInit` / `HelloChallenge`.
pub const PLUGIN_PROTOCOL_VERSION: u32 = 1;

/// Environment variable used to pass the ephemeral 256-bit launch secret to plugin processes
/// (never passed on the CLI command line).
pub const PLUGIN_TOKEN_ENV: &str = "HYPERDROP_PLUGIN_TOKEN";

/// Official plugin identifiers.
pub const MIRROR_PLUGIN_ID: &str = "mirror";
pub const CAMERA_PLUGIN_ID: &str = "camera";

/// Maximum NDJSON line size accepted over the plugin loopback IPC channel (4 MiB for app icons).
pub const MAX_PLUGIN_IPC_LINE_BYTES: usize = 4 * 1024 * 1024;

/// Compute the deterministic SHA-256 challenge response for plugin loopback authentication.
pub fn compute_auth_response(token: &str, nonce: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"hyperdrop-plugin-ipc-v1:");
    hasher.update(token.as_bytes());
    hasher.update(b":");
    hasher.update(nonce.as_bytes());
    hex::encode(hasher.finalize())
}

/// Constant-time verification of a plugin client's challenge response.
pub fn verify_auth_response(token: &str, nonce: &str, response: &str) -> bool {
    let expected = compute_auth_response(token, nonce);
    let actual = response.trim().to_ascii_lowercase();
    expected.len() == actual.len() && bool::from(expected.as_bytes().ct_eq(actual.as_bytes()))
}

/// On-disk manifest stored inside `%LOCALAPPDATA%\zeroye\hyperdrop\plugins\<id>\plugin.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub entry_exe: String,
    #[serde(default)]
    pub min_host_version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub asset_name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub installed_at_secs: u64,
}

/// Remote catalog published as `plugins-manifest.json` on the `plugins-v1` GitHub Release.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCatalogManifest {
    pub release_tag: String,
    #[serde(default)]
    pub plugins: Vec<PluginCatalogEntry>,
}

/// Single plugin entry advertised in the catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub summary: String,
    pub description: String,
    pub entry_exe: String,
    #[serde(default)]
    pub min_host_version: String,
    pub asset_name: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    #[serde(default = "default_true")]
    pub available: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDeviceInfo {
    pub ip: Ipv4Addr,
    pub port: u16,
    pub name: String,
    pub device_type: u32,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginPhoneApp {
    pub package: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorScreenInfo {
    pub screen_id: u32,
    pub session_id: u64,
    pub width: u32,
    pub height: u32,
    pub real_width: u32,
    pub real_height: u32,
    pub landscape: bool,
    pub app_name: String,
    pub supports_volume: bool,
    pub volume_value: i32,
}

/// Messages sent from an isolated plugin process to the HyperDrop daemon host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginClientMsg {
    HelloInit {
        protocol_version: u32,
        plugin_id: String,
        plugin_version: String,
    },
    HelloAuth {
        response: String,
    },
    ListDevices,
    StartMirror {
        peer_ip: Ipv4Addr,
        peer_port: u16,
        #[serde(default)]
        package: Option<String>,
    },
    StopMirror {
        session_handle: u64,
    },
    ListRecentApps {
        peer_ip: Ipv4Addr,
        peer_port: u16,
    },
    Mouse {
        session_handle: u64,
        action: u32,
        x: i32,
        y: i32,
        state: u32,
        scroll_delta: i32,
    },
    Key {
        session_handle: u64,
        code: u32,
        down: bool,
        meta: u32,
    },
    CommitText {
        session_handle: u64,
        text: String,
    },
    SetVolume {
        session_handle: u64,
        basis_points: u32,
    },
    ResizeApp {
        session_handle: u64,
        width: u32,
        height: u32,
    },
}

/// Messages sent from the HyperDrop daemon host to an authenticated plugin process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginHostMsg {
    HelloChallenge {
        protocol_version: u32,
        host_version: String,
        nonce: String,
    },
    HelloOk {
        devices: Vec<PluginDeviceInfo>,
        is_dark: bool,
        accent_rgb: u32,
    },
    HelloRejected {
        reason: String,
    },
    DevicesUpdated {
        devices: Vec<PluginDeviceInfo>,
    },
    MirrorReady {
        session_handle: u64,
        peer_name: String,
        config: MirrorScreenInfo,
        local_ip: Ipv4Addr,
        peer_ip: Ipv4Addr,
        rtsp_port: u16,
    },
    MirrorConfigChanged {
        session_handle: u64,
        config: MirrorScreenInfo,
    },
    MirrorClosed {
        session_handle: u64,
        reason: String,
    },
    MirrorError {
        session_handle: Option<u64>,
        message: String,
    },
    RecentApps {
        peer_ip: Ipv4Addr,
        peer_port: u16,
        apps: Vec<PluginPhoneApp>,
    },
    HostShutdown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn challenge_response_auth_verifies_valid_and_rejects_tampered() {
        let token = "9f86d081884c7d659a2feaa0c55ad015";
        let nonce = "a1b2c3d4e5f6";
        let resp = compute_auth_response(token, nonce);
        assert_eq!(resp.len(), 64);
        assert!(verify_auth_response(token, nonce, &resp));
        assert!(verify_auth_response(token, nonce, &resp.to_uppercase()));
        assert!(!verify_auth_response("wrong-token", nonce, &resp));
        assert!(!verify_auth_response(token, "wrong-nonce", &resp));
        assert!(!verify_auth_response(token, nonce, "short"));
    }

    #[test]
    fn plugin_ipc_messages_roundtrip_json() {
        let req = PluginClientMsg::StartMirror {
            peer_ip: Ipv4Addr::new(192, 168, 1, 24),
            peer_port: 51888,
            package: Some("com.tencent.mm".into()),
        };
        let encoded = serde_json::to_string(&req).unwrap();
        let decoded: PluginClientMsg = serde_json::from_str(&encoded).unwrap();
        assert_eq!(req, decoded);

        let reply = PluginHostMsg::MirrorReady {
            session_handle: 7,
            peer_name: "Xiaomi 17 Pro".into(),
            config: MirrorScreenInfo {
                screen_id: 0,
                session_id: 42,
                width: 1080,
                height: 2400,
                real_width: 1080,
                real_height: 2400,
                landscape: false,
                app_name: "桌面".into(),
                supports_volume: true,
                volume_value: 5000,
            },
            local_ip: Ipv4Addr::new(192, 168, 1, 10),
            peer_ip: Ipv4Addr::new(192, 168, 1, 24),
            rtsp_port: 7236,
        };
        let encoded = serde_json::to_string(&reply).unwrap();
        let decoded: PluginHostMsg = serde_json::from_str(&encoded).unwrap();
        assert_eq!(reply, decoded);
    }
}
