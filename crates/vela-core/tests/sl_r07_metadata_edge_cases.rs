use std::path::Path;

use vela_core::addons::{
    build_thumbnail_ffmpeg_args, parse_ffmpeg_fps_line, parse_ffprobe_video_meta,
    parse_fps_rational, parse_video_dimensions_from_stderr,
};
use vela_core::config::FitMode;
use vela_core::library::{format_entry_meta_line, LibraryEntry};
use vela_core::package::PackageKind;

#[test]
fn sl_r07_ffprobe_and_ffmpeg_parsers_reject_zero_neg_nan_huge_and_non_utf8() {
    assert_eq!(parse_fps_rational("0/0"), None);
    assert_eq!(parse_fps_rational("1/0"), None);
    assert_eq!(parse_fps_rational("NaN"), None);
    assert_eq!(parse_fps_rational("-30"), None);
    assert_eq!(parse_fps_rational("9999/1"), Some(480));
    assert_eq!(parse_fps_rational("60000/1001"), Some(60));

    let bad_meta = "width=0\nheight=0\nr_frame_rate=0/0\navg_frame_rate=NaN\n";
    assert_eq!(parse_ffprobe_video_meta(bad_meta), (None, None, None));

    let huge_meta = "width=99999\nheight=99999\nr_frame_rate=-24/1\n";
    assert_eq!(parse_ffprobe_video_meta(huge_meta), (None, None, None));

    let half_corrupt =
        String::from_utf8_lossy(b"\xFFwidth=1920\nheight=1080\nr_frame_rate=30000/1001\n");
    assert_eq!(
        parse_ffprobe_video_meta(&half_corrupt),
        (None, None, Some(30))
    );
    let lossy =
        String::from_utf8_lossy(b"\xFFjunk\nwidth=1920\nheight=1080\nr_frame_rate=30000/1001\n");
    assert_eq!(
        parse_ffprobe_video_meta(&lossy),
        (Some(1920), Some(1080), Some(30))
    );

    assert_eq!(
        parse_video_dimensions_from_stderr("Stream #0:0: Video: h264, 0x0, 0 fps"),
        None
    );
    assert_eq!(
        parse_video_dimensions_from_stderr("Stream #0:0: Video: h264, 1x1, 100000x100000"),
        None
    );
    assert_eq!(
        parse_video_dimensions_from_stderr(
            "Stream #0:0: Video: h264, yuv420p, 1920x1080 [SAR 1:1], 29.97 tbr"
        ),
        Some((1920, 1080))
    );
    assert_eq!(
        parse_ffmpeg_fps_line("Stream #0:0: Video: h264, yuv420p, 1920x1080, 29.97 tbr"),
        Some(30)
    );
    assert_eq!(
        parse_ffmpeg_fps_line("Stream #0:0: Video: h264, -24 fps, 0 fps"),
        None
    );

    let empty_meta = LibraryEntry {
        id: "e".to_string(),
        title: "t".to_string(),
        author: String::new(),
        kind: PackageKind::Video,
        source_path: Path::new("a.mp4").to_path_buf(),
        package_dir: None,
        preview_path: None,
        tags: Vec::new(),
        favorite: false,
        volume: 0.0,
        speed: 1.0,
        brightness: 0.0,
        contrast: 1.0,
        saturation: 1.0,
        sharpness: 0.0,
        fit_mode: FitMode::Fill,
        default_fps: 0,
        width: Some(0),
        height: Some(0),
        file_size_bytes: Some(0),
        catalog_id: None,
        missing: false,
    };
    assert_eq!(format_entry_meta_line(&empty_meta, "Video"), "Video");

    let long_stem = "n".repeat(110);
    let src = Path::new(r"C:\Hình nền [2026] & 100% 'Test'\clip.MP4");
    let dst_str = format!(r"C:\Cache 100% [2026] & '{long_stem}'.jpg");
    let args = build_thumbnail_ffmpeg_args(src, Path::new(&dst_str), 1, 640);
    assert!(args.iter().any(|a| a == "-nostdin"));
    assert!(args.iter().any(|a| a == "-y"));
    assert!(args.windows(2).any(|w| w[0] == "-update" && w[1] == "1"));
    assert!(args
        .last()
        .is_some_and(|s| s.contains("100%") && !s.contains("100%%")));
}
