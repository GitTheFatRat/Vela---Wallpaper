use std::path::Path;

use vela_core::boost::{
    boost_overall_progress, build_ffmpeg_encode_args_with_filters, build_ffmpeg_extract_args,
    build_rife_plan_args, build_sharpen_filter, compute_boost_plan, estimate_boost_plan_disk_bytes,
    parse_ffmpeg_duration_secs, select_best_rife_model, BoostOutputResolution, BoostSharpen,
    BoostStage, FfmpegProgressState, TargetFpsMode,
};

#[test]
fn qa_r7_custom_fps_matrix_bounds_duration_and_warnings() {
    // Source 25fps matrix.
    for target in [26u32, 50, 60, 100, 120, 144, 240] {
        assert_eq!(
            TargetFpsMode::Custom(target).resolve_target_fps(25),
            Ok(target)
        );
    }
    for bad in [0u32, 25, 241, 999_999] {
        assert!(TargetFpsMode::Custom(bad).resolve_target_fps(25).is_err());
    }
    // Source 60fps rejects <= 60.
    assert!(TargetFpsMode::Custom(30).resolve_target_fps(60).is_err());
    assert!(TargetFpsMode::Custom(60).resolve_target_fps(60).is_err());
    assert!(TargetFpsMode::Fps60.resolve_target_fps(60).is_err());

    // Source 0fps or duration 0s / 3600s / 10800s must not div-by-zero or overflow.
    for dur in [0u64, 3600, 10_800] {
        let plan = compute_boost_plan(
            3840,
            2160,
            0,
            dur,
            TargetFpsMode::Custom(60),
            BoostOutputResolution::MatchDisplay,
            (1920, 1080),
            true,
            "rife-v4.6",
            false,
            None,
        )
        .expect("0fps clamped to 1");
        assert!(plan.rife_target_frames > 0);
        assert!(estimate_boost_plan_disk_bytes(&plan) > 0);
    }

    // 4K > 120fps on iGPU warns clearly; ratio > 4x warns clearly.
    let plan_4k = compute_boost_plan(
        3840,
        2160,
        25,
        10,
        TargetFpsMode::Custom(240),
        BoostOutputResolution::Source,
        (1920, 1080),
        true,
        "rife-v4.6",
        true,
        Some(1024),
    )
    .expect("plan 4k");
    assert!(plan_4k.use_uhd_flag);
    assert!(plan_4k.warnings.len() >= 2);
}

#[test]
fn qa_r7_model_selection_sharpen_args_and_progress_parser_fuzz() {
    let models = vec!["rife-v2.3".to_string(), "rife-v4.6".to_string()];
    assert_eq!(
        select_best_rife_model(&models),
        ("rife-v4.6".to_string(), true)
    );
    assert_eq!(
        select_best_rife_model(&["rife-v2.3".to_string()]),
        ("rife-v2.3".to_string(), false)
    );
    assert_eq!(build_sharpen_filter(BoostSharpen::Off, true), None);
    assert_eq!(
        build_sharpen_filter(BoostSharpen::Light, true),
        Some("cas=strength=0.3")
    );
    assert_eq!(
        build_sharpen_filter(BoostSharpen::Light, false),
        Some("unsharp=5:5:0.45:5:5:0.0")
    );
    assert_eq!(
        build_sharpen_filter(BoostSharpen::Medium, true),
        Some("cas=strength=0.55")
    );
    assert_eq!(
        build_sharpen_filter(BoostSharpen::Medium, false),
        Some("unsharp=5:5:0.8:5:5:0.0")
    );

    let ext_args = build_ffmpeg_extract_args(
        Path::new(r"C:\Hình nền\bình minh & 100% #1 'test'.mp4"),
        Path::new(r"C:\tmp\%08d.png"),
        (1920, 1080),
    );
    assert!(ext_args.contains(&"-nostdin".to_string()));
    assert!(ext_args.contains(&"-y".to_string()));

    let enc_args = build_ffmpeg_encode_args_with_filters(
        Path::new(r"C:\tmp\%08d.png"),
        Path::new(r"C:\tmp\out.mp4"),
        100,
        "libx264",
        BoostSharpen::Medium,
        false,
        Some(60),
    );
    assert!(enc_args.contains(&"-nostdin".to_string()));
    assert!(enc_args.contains(&"fps=60,unsharp=5:5:0.8:5:5:0.0".to_string()));

    // Fuzz `-progress pipe:1` parser: truncated lines, N/A, negative values, huge numbers.
    let mut st = FfmpegProgressState::default();
    for bad in [
        "",
        "garbage_no_equals",
        "frame=N/A",
        "frame=-5",
        "out_time_us=-577023",
        "out_time_us=999999999999999999999999999999",
        "speed=0.00x",
        "progress=continue",
    ] {
        st.apply_line(bad);
    }
    assert_eq!(st.fraction(0, 0.0), 0.0);
    assert_eq!(st.fraction(100, f64::NAN), 0.0);
    assert_eq!(
        parse_ffmpeg_duration_secs("Duration: N/A, start: 0.0"),
        None
    );
    assert_eq!(boost_overall_progress(BoostStage::Extract, f32::NAN), 0.0);
    assert_eq!(boost_overall_progress(BoostStage::Encode, 5.0), 1.0);
}

#[test]
fn qa_r7_bug_039_rife_args_always_passes_n_even_when_model_lacks_support() {
    let plan = compute_boost_plan(
        1920,
        1080,
        25,
        10,
        TargetFpsMode::Custom(60),
        BoostOutputResolution::MatchDisplay,
        (1920, 1080),
        false, // legacy model does NOT support arbitrary -n
        "rife-v2.3",
        false,
        None,
    )
    .expect("plan");
    let args = build_rife_plan_args(
        Path::new(r"C:\in"),
        Path::new(r"C:\out"),
        Path::new(r"C:\rife-v2.3"),
        &plan,
    );
    assert!(
        !args.contains(&"-n".to_string()),
        "expected legacy model (rife_supports_arbitrary_n=false) not to pass -n, got: {args:?}"
    );
}
