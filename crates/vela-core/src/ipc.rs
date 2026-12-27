use std::io::{Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::config::{FitMode, HardwareTier};
use crate::error::VelaError;

pub const DEFAULT_PIPE_NAME: &str = r"\\.\pipe\vela-engine";
pub const MAX_IPC_FRAME_BYTES: usize = 1024 * 1024; // 1 MiB guard against malformed OOM frames

/// Live per-wallpaper playback, color, sharpening, and framing parameters sent over IPC.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackParams {
    pub speed: f32,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub sharpness: f32,
    pub fit_mode: FitMode,
}

impl Default for PlaybackParams {
    fn default() -> Self {
        Self {
            speed: 1.0,
            brightness: 0.0,
            contrast: 1.0,
            saturation: 1.0,
            sharpness: 0.0,
            fit_mode: FitMode::Fill,
        }
    }
}

impl PlaybackParams {
    /// Clamps every numeric field and resets non-finite values (`NaN`/`inf`) to safe defaults.
    pub fn sanitized(self) -> Self {
        let clamp = |v: f32, lo: f32, hi: f32, def: f32| {
            let out = if v.is_finite() { v.clamp(lo, hi) } else { def };
            if out == 0.0 {
                0.0
            } else {
                out
            }
        };
        Self {
            speed: clamp(self.speed, 0.5, 2.0, 1.0),
            brightness: clamp(self.brightness, -0.5, 0.5, 0.0),
            contrast: clamp(self.contrast, 0.5, 1.5, 1.0),
            saturation: clamp(self.saturation, 0.0, 2.0, 1.0),
            sharpness: clamp(self.sharpness, 0.0, 1.0, 0.0),
            fit_mode: self.fit_mode,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetState,
    SetPaused(bool),
    NextWallpaper,
    SetActiveWallpaper {
        entry_id: String,
        source_path: String,
        #[serde(default)]
        params: Option<PlaybackParams>,
    },
    SetMuted(bool),
    ToggleMute,
    SetMasterVolume(f32),
    /// Legacy IPC shorthand alias of `UpdatePlaybackParams` (retained for external IPC clients).
    SetSharpness(f32),
    UpdatePlaybackParams(PlaybackParams),
    ApplyConfig,
    RestoreDefaultWallpaper,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EngineState {
    pub paused: bool,
    pub muted: bool,
    pub master_volume: f32,
    pub active_backend: String,
    #[serde(default)]
    pub renderer_backend: String,
    #[serde(default)]
    pub adapter_name: String,
    #[serde(default)]
    pub source_video_fps: Option<f64>,
    #[serde(default)]
    pub effective_max_fps: Option<u32>,
    #[serde(default)]
    pub unlimited_fps: bool,
    pub tier: HardwareTier,
    pub safe_mode: bool,
    pub active_wallpapers: Vec<String>,
    #[serde(default)]
    pub monitors: Vec<String>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            paused: false,
            muted: false,
            master_volume: 0.5,
            active_backend: String::new(),
            renderer_backend: String::new(),
            adapter_name: String::new(),
            source_video_fps: None,
            effective_max_fps: None,
            unlimited_fps: false,
            tier: HardwareTier::Medium,
            safe_mode: false,
            active_wallpapers: Vec::new(),
            monitors: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum IpcResponse {
    Pong,
    State(EngineState),
    Ack,
    Error { code: String, message: String },
}

/// Encodes a message into a `u32` little-endian length prefix followed by JSON UTF-8 bytes.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, VelaError> {
    let payload = serde_json::to_vec(value).map_err(|source| VelaError::IpcJson { source })?;
    if payload.len() > MAX_IPC_FRAME_BYTES {
        return Err(VelaError::IpcFrameTooLarge {
            size: payload.len(),
            limit: MAX_IPC_FRAME_BYTES,
        });
    }

    let len = payload.len() as u32;
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&len.to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes a single length-prefixed JSON frame from `bytes`.
pub fn decode_frame<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, VelaError> {
    if bytes.len() < 4 {
        return Err(VelaError::IpcUnexpectedEof);
    }
    let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(VelaError::IpcFrameTooLarge {
            size: len,
            limit: MAX_IPC_FRAME_BYTES,
        });
    }
    let end = 4usize.checked_add(len).ok_or(VelaError::IpcFrameTooLarge {
        size: len,
        limit: MAX_IPC_FRAME_BYTES,
    })?;
    if bytes.len() < end {
        return Err(VelaError::IpcUnexpectedEof);
    }
    serde_json::from_slice(&bytes[4..end]).map_err(|source| VelaError::IpcJson { source })
}

/// Writes one length-prefixed JSON frame into any `Write` stream.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), VelaError> {
    let frame = encode_frame(value)?;
    writer.write_all(&frame).map_err(|source| VelaError::Io {
        path: DEFAULT_PIPE_NAME.into(),
        source,
    })?;
    writer.flush().map_err(|source| VelaError::Io {
        path: DEFAULT_PIPE_NAME.into(),
        source,
    })?;
    Ok(())
}

/// Reads one length-prefixed JSON frame from any `Read` stream.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, VelaError> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            VelaError::IpcUnexpectedEof
        } else {
            VelaError::Io {
                path: DEFAULT_PIPE_NAME.into(),
                source: err,
            }
        }
    })?;

    let len = u32::from_le_bytes(len_buf) as usize;
    if len > MAX_IPC_FRAME_BYTES {
        return Err(VelaError::IpcFrameTooLarge {
            size: len,
            limit: MAX_IPC_FRAME_BYTES,
        });
    }

    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            VelaError::IpcUnexpectedEof
        } else {
            VelaError::Io {
                path: DEFAULT_PIPE_NAME.into(),
                source: err,
            }
        }
    })?;

    serde_json::from_slice(&payload).map_err(|source| VelaError::IpcJson { source })
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn round_trips_ipc_request_and_response_frames() {
        let requests = [
            IpcRequest::Ping,
            IpcRequest::GetState,
            IpcRequest::SetPaused(true),
            IpcRequest::NextWallpaper,
            IpcRequest::SetActiveWallpaper {
                entry_id: "rain-city".to_string(),
                source_path: r"C:\Wallpapers\rain.mp4".to_string(),
                params: None,
            },
            IpcRequest::SetMuted(false),
            IpcRequest::ToggleMute,
            IpcRequest::SetMasterVolume(0.75),
            IpcRequest::SetSharpness(0.4),
            IpcRequest::UpdatePlaybackParams(PlaybackParams {
                speed: 2.0,
                brightness: 0.5,
                contrast: 1.5,
                saturation: 2.0,
                sharpness: 1.0,
                fit_mode: FitMode::Fit,
            }),
            IpcRequest::ApplyConfig,
            IpcRequest::RestoreDefaultWallpaper,
            IpcRequest::Shutdown,
        ];
        for req in requests {
            let encoded = encode_frame(&req).unwrap();
            let decoded: IpcRequest = decode_frame(&encoded).unwrap();
            assert_eq!(decoded, req);
        }

        let resp = IpcResponse::State(EngineState {
            paused: true,
            muted: false,
            master_volume: 0.6,
            active_backend: "dx12".to_string(),
            renderer_backend: "dx12".to_string(),
            adapter_name: "Test GPU".to_string(),
            source_video_fps: Some(60.0),
            effective_max_fps: Some(80),
            unlimited_fps: false,
            tier: HardwareTier::High,
            safe_mode: false,
            active_wallpapers: vec!["rain-window".to_string()],
            monitors: vec![r"\\.\DISPLAY1".to_string()],
        });
        let mut buf = Vec::new();
        write_frame(&mut buf, &resp).unwrap();
        let read_back: IpcResponse = read_frame(&mut Cursor::new(buf)).unwrap();
        assert_eq!(read_back, resp);
    }

    #[test]
    fn rejects_invalid_json_and_truncated_frames() {
        let bad_json = b"{not-json";
        let mut frame = (bad_json.len() as u32).to_le_bytes().to_vec();
        frame.extend_from_slice(bad_json);
        assert!(matches!(
            decode_frame::<IpcRequest>(&frame),
            Err(VelaError::IpcJson { .. })
        ));

        assert!(matches!(
            decode_frame::<IpcRequest>(&[1, 2]),
            Err(VelaError::IpcUnexpectedEof)
        ));
    }

    #[test]
    fn rejects_oversized_frames() {
        let big_len = (MAX_IPC_FRAME_BYTES as u32) + 1;
        let header = big_len.to_le_bytes();
        assert!(matches!(
            decode_frame::<IpcRequest>(&header),
            Err(VelaError::IpcFrameTooLarge { .. })
        ));

        let big_payload = "x".repeat(MAX_IPC_FRAME_BYTES + 16);
        assert!(matches!(
            encode_frame(&big_payload),
            Err(VelaError::IpcFrameTooLarge { .. })
        ));
    }

    #[test]
    fn sanitizes_playback_params_including_non_finite_values() {
        let p = PlaybackParams {
            speed: f32::NAN,
            brightness: 5.0,
            contrast: f32::INFINITY,
            saturation: -1.0,
            sharpness: 2.0,
            fit_mode: FitMode::Center,
        }
        .sanitized();
        assert_eq!(p.speed, 1.0);
        assert_eq!(p.brightness, 0.5);
        assert_eq!(p.contrast, 1.0);
        assert_eq!(p.saturation, 0.0);
        assert_eq!(p.sharpness, 1.0);
        assert_eq!(p.fit_mode, FitMode::Center);
    }
}
