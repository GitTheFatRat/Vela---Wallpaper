use std::io::Cursor;

use vela_core::config::{FitMode, HardwareTier};
use vela_core::error::VelaError;
use vela_core::ipc::{
    decode_frame, encode_frame, read_frame, write_frame, EngineState, IpcRequest, IpcResponse,
    PlaybackParams, MAX_IPC_FRAME_BYTES,
};

fn framed(payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_le_bytes().to_vec();
    out.extend_from_slice(payload);
    out
}

#[test]
fn sl_r03_frame_fuzz_zero_trunc_oversized_utf8_schema_and_concat() {
    // Empty stream and truncated 1..=3 byte headers.
    for short in [&[][..], &[1][..], &[1, 0][..], &[1, 0, 0][..]] {
        assert!(matches!(
            decode_frame::<IpcRequest>(short),
            Err(VelaError::IpcUnexpectedEof)
        ));
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut Cursor::new(short)),
            Err(VelaError::IpcUnexpectedEof)
        ));
    }

    // Zero-length frame (no JSON body).
    let zero = 0u32.to_le_bytes();
    assert!(matches!(
        decode_frame::<IpcRequest>(&zero),
        Err(VelaError::IpcJson { .. })
    ));
    assert!(matches!(
        read_frame::<_, IpcRequest>(&mut Cursor::new(&zero)),
        Err(VelaError::IpcJson { .. })
    ));

    // Truncated body (claims 20 bytes, provides 5 bytes).
    let mut trunc = 20u32.to_le_bytes().to_vec();
    trunc.extend_from_slice(b"{\"typ");
    assert!(matches!(
        decode_frame::<IpcRequest>(&trunc),
        Err(VelaError::IpcUnexpectedEof)
    ));
    assert!(matches!(
        read_frame::<_, IpcRequest>(&mut Cursor::new(&trunc)),
        Err(VelaError::IpcUnexpectedEof)
    ));

    // Oversized length headers (MAX+1, 2 MiB, 16 MiB, u32::MAX) reject without allocating.
    for bad_size in [
        MAX_IPC_FRAME_BYTES + 1,
        2 * 1024 * 1024,
        16 * 1024 * 1024,
        u32::MAX as usize,
    ] {
        let hdr = (bad_size as u32).to_le_bytes();
        assert!(matches!(
            decode_frame::<IpcRequest>(&hdr),
            Err(VelaError::IpcFrameTooLarge { .. })
        ));
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut Cursor::new(&hdr)),
            Err(VelaError::IpcFrameTooLarge { .. })
        ));
        assert!(matches!(
            decode_frame::<IpcResponse>(&hdr),
            Err(VelaError::IpcFrameTooLarge { .. })
        ));
    }

    // Split UTF-8, binary junk, wrong tag, wrong types, non-finite JSON tokens, missing fields.
    for payload in [
        &b"{\"type\":\"set_active_wallpaper\",\"data\":{\"entry_id\":\"\xC3"[..],
        &[0xFF, 0xFE, 0x00, 0x01][..],
        &b"{\"type\":\"unknown_cmd\"}"[..],
        &b"{\"type\":\"set_paused\",\"data\":\"yes\"}"[..],
        &b"{\"type\":\"set_master_volume\",\"data\":\"loud\"}"[..],
        &b"{\"type\":\"set_master_volume\",\"data\":NaN}"[..],
        &b"{\"type\":\"set_master_volume\",\"data\":Infinity}"[..],
        &b"{\"type\":\"set_active_wallpaper\",\"data\":{\"entry_id\":\"only-id\"}}"[..],
    ] {
        let frame = framed(payload);
        assert!(matches!(
            decode_frame::<IpcRequest>(&frame),
            Err(VelaError::IpcJson { .. })
        ));
        assert!(matches!(
            read_frame::<_, IpcRequest>(&mut Cursor::new(&frame)),
            Err(VelaError::IpcJson { .. })
        ));
    }

    // Client response fuzzing: unknown tag, missing fields, truncated JSON, invalid UTF-8.
    for payload in [
        &b"{\"type\":\"bogus_resp\"}"[..],
        &b"{\"type\":\"error\",\"data\":{\"code\":\"only\"}}"[..],
        &b"{\"type\":\"st"[..],
        &[0x80, 0x81, 0x82][..],
    ] {
        let frame = framed(payload);
        assert!(matches!(
            decode_frame::<IpcResponse>(&frame),
            Err(VelaError::IpcJson { .. })
        ));
        assert!(matches!(
            read_frame::<_, IpcResponse>(&mut Cursor::new(&frame)),
            Err(VelaError::IpcJson { .. })
        ));
    }

    // Optional/defaulted PlaybackParams inside SetActiveWallpaper.
    let omitted =
        br#"{"type":"set_active_wallpaper","data":{"entry_id":"a","source_path":"C:\\a.mp4"}}"#;
    assert_eq!(
        decode_frame::<IpcRequest>(&framed(omitted)).unwrap(),
        IpcRequest::SetActiveWallpaper {
            entry_id: "a".to_string(),
            source_path: r"C:\a.mp4".to_string(),
            params: None,
        }
    );
    let partial = br#"{"type":"set_active_wallpaper","data":{"entry_id":"a","source_path":"C:\\a.mp4","params":{"sharpness":0.75}}}"#;
    assert_eq!(
        decode_frame::<IpcRequest>(&framed(partial)).unwrap(),
        IpcRequest::SetActiveWallpaper {
            entry_id: "a".to_string(),
            source_path: r"C:\a.mp4".to_string(),
            params: Some(PlaybackParams {
                sharpness: 0.75,
                ..PlaybackParams::default()
            }),
        }
    );

    // Concatenated frames in one write: read_frame reads sequentially; decode_frame reads frame 1.
    let mut joined = Vec::new();
    write_frame(&mut joined, &IpcRequest::Ping).unwrap();
    write_frame(&mut joined, &IpcRequest::GetState).unwrap();
    assert_eq!(
        decode_frame::<IpcRequest>(&joined).unwrap(),
        IpcRequest::Ping
    );
    let mut cursor = Cursor::new(joined);
    assert_eq!(
        read_frame::<_, IpcRequest>(&mut cursor).unwrap(),
        IpcRequest::Ping
    );
    assert_eq!(
        read_frame::<_, IpcRequest>(&mut cursor).unwrap(),
        IpcRequest::GetState
    );
    assert!(matches!(
        read_frame::<_, IpcRequest>(&mut cursor),
        Err(VelaError::IpcUnexpectedEof)
    ));

    // Encoding oversized payload is rejected symmetrically.
    let huge = "x".repeat(MAX_IPC_FRAME_BYTES + 1);
    assert!(matches!(
        encode_frame(&huge),
        Err(VelaError::IpcFrameTooLarge { .. })
    ));
}

#[test]
fn sl_r03_playback_params_sanitizes_extremes_and_neg_zero() {
    let sanitized = PlaybackParams {
        speed: f32::NEG_INFINITY,
        brightness: -0.0,
        contrast: f32::NAN,
        saturation: 9.0,
        sharpness: -0.0,
        fit_mode: FitMode::Fit,
    }
    .sanitized();
    assert_eq!(sanitized.speed, 1.0);
    assert_eq!(sanitized.brightness.to_bits(), 0.0f32.to_bits());
    assert_eq!(sanitized.contrast, 1.0);
    assert_eq!(sanitized.saturation, 2.0);
    assert_eq!(sanitized.sharpness.to_bits(), 0.0f32.to_bits());
    assert_eq!(sanitized.fit_mode, FitMode::Fit);

    let state = EngineState {
        paused: false,
        muted: true,
        master_volume: 0.25,
        active_backend: "mf-zerocopy".to_string(),
        renderer_backend: "d3d11".to_string(),
        adapter_name: "Test Adapter".to_string(),
        source_video_fps: Some(100.0),
        effective_max_fps: Some(120),
        unlimited_fps: false,
        tier: HardwareTier::High,
        safe_mode: false,
        active_wallpapers: vec!["w1".to_string()],
        monitors: vec![r"\\.\DISPLAY1".to_string()],
    };
    let wire = encode_frame(&IpcResponse::State(state.clone())).unwrap();
    assert_eq!(
        decode_frame::<IpcResponse>(&wire).unwrap(),
        IpcResponse::State(state)
    );
}
