use std::path::PathBuf;
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_yehi")).args(args).current_dir(env!("CARGO_MANIFEST_DIR")).output().unwrap()
}

fn yehi(args: &[&str]) -> String {
    let out = run(args);
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "yehi {args:?} failed:\n{text}");
    text
}

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("yehi-test-{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

#[test]
fn example_checks() {
    assert!(yehi(&["check", "examples/hello.json"]).contains("270 frames"));
}

#[test]
fn still_draws_the_frame() {
    let p = tmp("still.png");
    yehi(&["still", "examples/hello.json", "5", "-o", p.to_str().unwrap()]);
    let img = image::open(&p).unwrap().to_rgba8();
    assert_eq!(img.dimensions(), (1080, 1920));
    let bar = img.get_pixel(800, 790);
    assert!(bar[0] > 220 && bar[1] < 100 && bar[2] < 50, "expected the orange middle bar, got {bar:?}");
    let background = img.get_pixel(800, 590);
    assert!(background[0] > 240 && background[1] > 210 && background[2] > 180, "expected peach, got {background:?}");
}

#[test]
fn sheet_and_video() {
    let s = tmp("sheet.jpg");
    yehi(&["sheet", "examples/hello.json", "-o", s.to_str().unwrap(), "--count", "4"]);
    assert!(image::open(&s).is_ok());
    let v = tmp("part.mp4");
    let out = yehi(&[
        "video",
        "examples/hello.json",
        "-o",
        v.to_str().unwrap(),
        "--start",
        "1",
        "--end",
        "2",
        "--quality",
        "draft",
    ]);
    assert!(out.contains("30 frames"), "{out}");
    let probe = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-show_entries", "stream=nb_read_frames,width,height", "-of", "csv=p=0"])
        .arg(&v)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&probe.stdout).trim(), "1080,1920,30");
}

#[test]
fn video_frames_are_independent_of_order() {
    let dir = tmp("independent");
    std::fs::create_dir_all(&dir).unwrap();
    let luma_encodes_frame_number = "nullsrc=s=64x64:r=24:d=2,geq=lum='16+N*4':cb=128:cr=128";
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", luma_encodes_frame_number])
        .args(["-c:v", "libx264", "-qp", "0", "-g", "12", "-bf", "2", "-pix_fmt", "yuv420p"])
        .arg(dir.join("clip.mp4"))
        .status()
        .unwrap();
    assert!(made.success());
    let spec = dir.join("v.json");
    std::fs::write(
        &spec,
        r#"{"width": 64, "height": 64, "fps": 30, "duration": 2, "layers": [{"type": "video", "src": "clip.mp4", "size": [64, 64]}]}"#,
    )
    .unwrap();
    let times: Vec<String> = (0..60).map(|k| format!("{}", f64::from(k) / 30.0)).collect();
    let spec = spec.to_str().unwrap();
    let render = |out: &str, ts: &[&String]| {
        let mut args = vec!["still", spec];
        args.extend(ts.iter().map(|t| t.as_str()));
        let out = dir.join(out);
        args.extend(["-o", out.to_str().unwrap()]);
        yehi(&args);
    };
    render("forward", &times.iter().collect::<Vec<_>>());
    render("reverse", &times.iter().rev().collect::<Vec<_>>());
    for k in [7, 31, 0, 44, 13] {
        render(&format!("alone{k}"), &[&times[k]]);
    }
    let shade = |p: PathBuf| image::open(&p).unwrap().to_luma8().get_pixel(32, 32)[0];
    for (k, t) in times.iter().enumerate() {
        let name = format!("still_{t}.png");
        let fwd = shade(dir.join("forward").join(&name));
        assert_eq!(fwd, shade(dir.join("reverse").join(&name)), "frame {k} differs in reverse");
        if [7, 31, 0, 44, 13].contains(&k) {
            assert_eq!(fwd, shade(dir.join(format!("alone{k}")).join(&name)), "frame {k} differs alone");
        }
        let source_frame_from_limited_range_luma = (f64::from(fwd) * 219.0 / 255.0 / 4.0).round() as i64;
        assert_eq!(
            source_frame_from_limited_range_luma,
            (k as f64 / 30.0 * 24.0 + 1e-6).floor() as i64,
            "frame {k} shows the wrong source frame"
        );
    }
}

#[test]
fn bad_arguments_fail_cleanly() {
    for args in [
        &["video", "examples/hello.json", "-o", "x.webm"][..],
        &["video", "examples/hello.json", "-o", "x.mp4", "--codec", "prores"],
        &["video", "examples/hello.json", "-o", "x.mp4", "--bitrate", "banana"],
        &["video", "examples/hello.json", "-o", "x.mp4", "--start", "99"],
        &["video", "examples/hello.json", "-o", "x.mp4", "--start", "NaN"],
        &["still", "examples/hello.json", "99", "-o", "x.png"],
        &["sheet", "examples/hello.json", "-o", "x.jpg", "--count", "0"],
    ] {
        let out = run(args);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(if args[0] == "sheet" { 2 } else { 1 }), "{args:?}: {err}");
        assert!(!err.contains("panicked"), "{args:?}: {err}");
    }
}

#[test]
fn video_sound_stops_with_its_group() {
    let dir = tmp("sound");
    std::fs::create_dir_all(&dir).unwrap();
    let made = Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=64x64:r=30:d=2", "-f", "lavfi", "-i"])
        .args(["sine=f=440:d=2", "-shortest", "-c:v", "libx264", "-c:a", "aac"])
        .arg(dir.join("av.mp4"))
        .status()
        .unwrap();
    assert!(made.success());
    let spec = dir.join("g.json");
    std::fs::write(
        &spec,
        r#"{"width": 64, "height": 64, "fps": 30, "duration": 2, "layers": [{"type": "group", "start": 0.25, "duration": 0.5,
            "layers": [{"type": "video", "src": "av.mp4", "size": [64, 64], "start": -0.1}]}]}"#,
    )
    .unwrap();
    let out = dir.join("g.mp4");
    yehi(&["video", spec.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    let pcm = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&out)
        .args(["-map", "0:a", "-ac", "1", "-ar", "1000", "-f", "s16le", "-"])
        .output()
        .unwrap()
        .stdout;
    let samples: Vec<i16> = pcm.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
    let loud = |from: usize, to: usize| samples[from..to].iter().map(|s| s.unsigned_abs()).max().unwrap() > 500;
    assert!(!loud(0, 200), "sound before the group starts");
    assert!(loud(300, 700), "no sound while the group is on screen");
    assert!(!loud(800, 2000), "sound after the group ends");
}

fn render_spec(name: &str, spec: &str) -> image::RgbaImage {
    let (file, png) = (tmp(&format!("{name}.json")), tmp(&format!("{name}.png")));
    std::fs::write(&file, spec).unwrap();
    yehi(&["still", file.to_str().unwrap(), "0.5", "-o", png.to_str().unwrap()]);
    image::open(&png).unwrap().to_rgba8()
}

#[track_caller]
fn assert_color(img: &image::RgbaImage, (x, y): (u32, u32), want: [u8; 3]) {
    let got = img.get_pixel(x, y).0;
    assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 3), "at {x},{y}: expected {want:?}, got {got:?}");
}

#[test]
fn every_kind_of_layer_draws() {
    image::RgbaImage::from_fn(20, 10, |x, _| image::Rgba(if x < 10 { [255, 0, 0, 255] } else { [0, 0, 255, 255] }))
        .save(tmp("halves.png"))
        .unwrap();
    image::RgbaImage::from_fn(20, 20, |_, y| image::Rgba([255, 255, 255, if y < 10 { 255 } else { 0 }]))
        .save(tmp("top.png"))
        .unwrap();
    let img = render_spec(
        "kinds",
        r##"{"width": 200, "height": 100, "fps": 10, "duration": 1, "background": "#204060", "layers": [
            {"type": "image", "src": "halves.png", "size": [40, 40], "fit": "cover", "position": [20, 20]},
            {"type": "image", "src": "halves.png", "size": [40, 40], "fit": "contain", "position": [70, 20]},
            {"type": "rect", "size": [40, 40], "radius": 20, "color": "#ffffff", "position": [120, 20]},
            {"type": "ellipse", "size": [40, 20], "color": [1, "t", 0, 1], "position": [170, 20]},
            {"type": "rect", "size": [40, 40], "color": "#00ff00", "position": [20, 70], "mask": {"src": "top.png"}},
            {"type": "rect", "size": [40, 40], "position": [70, 70], "reveal": {"progress": 0.5}},
            {"type": "rect", "size": [40, 40], "position": [120, 70], "clip": [100, 50, 40, 20]},
            {"type": "shader", "size": [40, 40], "position": [170, 70], "params": {"red": "t"},
             "code": "return vec4f(red, backdrop(px).gb, 1.0);"}]}"##,
    );
    let background = [32, 64, 96];
    for (at, want) in [
        ((10, 20), [255, 0, 0]),
        ((30, 20), [0, 0, 255]),
        ((60, 20), [255, 0, 0]),
        ((60, 5), background),
        ((120, 20), [255; 3]),
        ((102, 2), background),
        ((170, 20), [255, 128, 0]),
        ((170, 5), background),
        ((20, 55), [0, 255, 0]),
        ((20, 85), background),
        ((55, 70), [255; 3]),
        ((85, 70), background),
        ((120, 55), [255; 3]),
        ((120, 85), background),
        ((170, 70), [128, 64, 96]),
    ] {
        assert_color(&img, at, want);
    }
}

#[test]
fn groups_and_blends_composite() {
    let img = render_spec(
        "groups",
        r##"{"width": 160, "height": 40, "fps": 10, "duration": 1, "background": "#808080", "layers": [
            {"type": "rect", "size": [40, 40], "color": "#804020", "position": [20, 20], "blend": "add"},
            {"type": "rect", "size": [40, 40], "color": "#804020", "position": [60, 20], "blend": "multiply"},
            {"type": "group", "opacity": 0.5, "size": [40, 40], "position": [100, 20], "layers": [
                {"type": "rect", "size": [40, 40], "color": "#000000"}, {"type": "rect", "size": [40, 40], "color": "#ffffff"}]},
            {"type": "group", "opacity": 0.5, "size": [40, 40], "position": [140, 20], "isolate": true, "layers": [
                {"type": "rect", "size": [40, 40], "color": "#ffffff"},
                {"type": "group", "start": 0.4, "layers": [
                    {"type": "rect", "size": [40, 40], "color": "#000000", "start": 0.2},
                    {"type": "rect", "size": [40, 40], "color": "#ff0000", "opacity": "t * 10"}]}]}]}"##,
    );
    assert_color(&img, (20, 20), [255, 192, 160]);
    assert_color(&img, (60, 20), [64, 32, 16]);
    assert_color(&img, (100, 20), [160; 3]);
    assert_color(&img, (140, 20), [192, 64, 64]);
}

#[test]
fn glyphs_animate_one_by_one() {
    let font = concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fonts/Inter-Bold.ttf");
    let img = render_spec(
        "glyphs",
        &format!(
            r#"{{"width": 200, "height": 100, "fps": 10, "duration": 1, "layers": [
                {{"type": "text", "text": "II", "font": "{font}", "font_size": 100, "tracking": 0.5, "box": "ink",
                 "glyphs": {{"opacity": "i == n - 1", "offset": ["0", "10 * i"]}}}}]}}"#
        ),
    );
    let lit = |xs: std::ops::Range<u32>, ys: std::ops::Range<u32>| {
        xs.flat_map(|x| ys.clone().map(move |y| (x, y))).filter(|&(x, y)| img.get_pixel(x, y)[0] > 200).count()
    };
    assert_eq!(lit(0..100, 0..100), 0, "the first glyph is transparent");
    assert!(lit(100..200, 60..95) > 100, "the second glyph is drawn");
    assert!(lit(100..200, 0..22) == 0, "and moved down");
}

#[test]
fn text_too_big_to_draw_is_refused() {
    let spec = tmp("big.json");
    std::fs::copy(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/fonts/Inter-Bold.ttf"), tmp("big.ttf")).unwrap();
    std::fs::write(
        &spec,
        r#"{"width": 64, "height": 64, "fps": 30, "duration": 1, "layers": [
            {"type": "text", "text": "W", "font": "big.ttf", "font_size": 1000, "oversample": 4}]}"#,
    )
    .unwrap();
    let out = run(&["check", spec.to_str().unwrap()]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(err.contains("layers[0]: the text is too big to draw"), "{err}");
}
