use vela_core::config::FitMode;
use vela_core::ipc::{decode_frame, encode_frame, IpcRequest, PlaybackParams};

#[test]
fn qa_r4_playback_params_sanitizes_extreme_and_non_finite_values() {
    let extreme = PlaybackParams {
        speed: f32::NAN,
        brightness: f32::INFINITY,
        contrast: f32::NEG_INFINITY,
        saturation: 999.0,
        sharpness: -999.0,
        fit_mode: FitMode::Center,
    };
    let clean = extreme.sanitized();
    assert_eq!(clean.speed, 1.0);
    assert_eq!(clean.brightness, 0.0);
    assert_eq!(clean.contrast, 1.0);
    assert_eq!(clean.saturation, 2.0);
    assert_eq!(clean.sharpness, 0.0);
    assert_eq!(clean.fit_mode, FitMode::Center);

    for bad_speed in [0.0, -2.0, 100.0] {
        let p = PlaybackParams {
            speed: bad_speed,
            ..Default::default()
        }
        .sanitized();
        assert!((0.5..=2.0).contains(&p.speed));
    }

    // IPC round-trip preserves all sanitized playback fields.
    let req = IpcRequest::UpdatePlaybackParams(PlaybackParams {
        speed: 2.0,
        brightness: 0.5,
        contrast: 1.5,
        saturation: 2.0,
        sharpness: 1.0,
        fit_mode: FitMode::Fit,
    });
    let frame = encode_frame(&req).expect("encode");
    let decoded: IpcRequest = decode_frame(&frame).expect("decode");
    assert_eq!(decoded, req);

    // Raw JSON containing non-standard NaN token must be rejected cleanly.
    let nan_json = br#"{"type":"update_playback_params","data":{"speed":NaN}}"#;
    let mut bad_frame = (nan_json.len() as u32).to_le_bytes().to_vec();
    bad_frame.extend_from_slice(nan_json);
    assert!(decode_frame::<IpcRequest>(&bad_frame).is_err());
}
