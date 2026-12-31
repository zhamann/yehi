mod anim;
mod effects;
mod encode;
mod expr;
mod gpu;
mod render;
mod scene;
mod sheet;
mod spec;
mod text;
mod video;

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};
use encode::{Codec, Output};
use gpu::Gpu;
use scene::Scene;
use spec::Comp;
use std::ops::Range;
use std::panic::resume_unwind;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "yehi",
    version,
    about = "Fast GPU video rendering from a JSON spec. Run `yehi docs` for the spec format."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(clap::Args)]
struct VideoArgs {
    spec: PathBuf,
    #[command(flatten)]
    output: Output,
    /// Leave out the audio.
    #[arg(long)]
    no_audio: bool,
    /// Render from this time in seconds (a preview of part of the video, or one chunk of a split render).
    #[arg(long)]
    start: Option<f64>,
    /// Render up to this time in seconds.
    #[arg(long)]
    end: Option<f64>,
    /// Render without encoding, to measure rendering alone.
    #[arg(long, hide = true)]
    benchmark: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Render the video.
    Video(VideoArgs),
    /// Render still frames at times in seconds, as PNG (or JPEG with a .jpg out).
    Still {
        spec: PathBuf,
        /// Times in seconds.
        #[arg(required = true, num_args = 1..)]
        times: Vec<f64>,
        /// A directory (one still_<time>.png per time), or a file name when there is one time.
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Render a contact sheet: evenly spaced frames in one image, each labeled with its time.
    Sheet {
        spec: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// How many frames.
        #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(u32).range(1..=400))]
        count: u32,
        /// Exact times in seconds instead of evenly spaced ones.
        #[arg(long, num_args = 1.., value_delimiter = ',')]
        times: Option<Vec<f64>>,
        /// Width of each frame in the sheet.
        #[arg(long, default_value_t = 270, value_parser = clap::value_parser!(u32).range(16..=3840))]
        width: u32,
    },
    /// Validate a spec and load everything it uses, without rendering.
    Check { spec: PathBuf },
    /// Print the spec reference.
    Docs,
    /// Show the GPU and encoders this machine would use.
    Info,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Docs => {
            print!("{}", include_str!("../docs/spec.md"));
            Ok(())
        }
        Cmd::Info => info(),
        Cmd::Check { spec } => check(&spec),
        Cmd::Video(args) => video(args),
        Cmd::Still { spec, times, out } => stills(&spec, &times, &out),
        Cmd::Sheet { spec, out, count, times, width } => contact_sheet(&spec, &out, count, times, width),
    }
}

fn info() -> Result<()> {
    let g = Gpu::new()?;
    println!("GPU: {} ({:?}, {:?})", g.info.name, g.info.backend, g.info.device_type);
    for c in [Codec::H264, Codec::Hevc, Codec::Prores] {
        println!("{c:?} encoder: {}", encode::pick(c, "auto").unwrap_or_else(|e| format!("none ({e})")));
    }
    Ok(())
}

fn check(spec: &Path) -> Result<()> {
    let t0 = Instant::now();
    let comp = spec::load(spec)?;
    check_audio(&comp)?;
    let gpu = Gpu::new()?;
    let mut scene = Scene::load(&comp, gpu)?;
    let mut draws = 0;
    for f in [0, comp.frames / 2, comp.frames - 1] {
        draws = draws.max(scene.frame(f)?.instances.len());
    }
    println!(
        "ok: {}x{} at {} fps, {:.2}s ({} frames), {} top-level layers, up to {draws} quads a frame; loaded in {:.2}s",
        comp.width,
        comp.height,
        comp.fps,
        comp.duration,
        comp.frames,
        comp.layers.len(),
        t0.elapsed().as_secs_f64()
    );
    if comp.width % 8 != 0 {
        eprintln!(
            "warning: width {} isn't a multiple of 8, so `yehi video` will refuse it (stills and sheets work)",
            comp.width
        );
    }
    Ok(())
}

fn frame_range(comp: &Comp, start: Option<f64>, end: Option<f64>) -> Result<Range<u32>> {
    let start = start.unwrap_or(0.0);
    if !(0.0..comp.duration).contains(&start) {
        bail!("--start must be from 0 to before the video's end at {}s, got {start}", comp.duration);
    }
    if let Some(end) = end.filter(|end| !(0.0..=comp.duration + 1e-9).contains(end)) {
        bail!("--end must be from 0 to the video's {}s, got {end}", comp.duration);
    }
    let last = end.map_or(comp.frames, |end| ((end * comp.fps).round() as u32).min(comp.frames));
    let frames = comp.frame_at(start)?..last;
    if frames.is_empty() {
        bail!("--end must come at least a frame after --start");
    }
    Ok(frames)
}

fn video(args: VideoArgs) -> Result<()> {
    let VideoArgs { spec, output, no_audio, start, end, benchmark } = args;
    let started = Instant::now();
    output.check()?;
    let comp = spec::load(&spec)?;
    if comp.width % 8 != 0 {
        bail!("width must be a multiple of 8 for video output (got {})", comp.width);
    }
    let frames = frame_range(&comp, start, end)?;
    let encoder = if benchmark { "no encoder (--benchmark)".to_string() } else { output.pick()? };
    let mut scene = Scene::load(&comp, Gpu::new()?)?;
    let audio = if no_audio { vec![] } else { [&comp.audio[..], &scene.video_audio].concat() };
    make_parent(&output.out)?;
    let loaded = started.elapsed().as_secs_f64();

    let started = Instant::now();
    let count = frames.len() as f64;
    if benchmark {
        render::video(&mut scene, frames, std::io::sink())?;
    } else {
        let span = f64::from(frames.start) / comp.fps..f64::from(frames.end) / comp.fps;
        let mut ffmpeg = output.encode(&encoder, &comp, &audio, span)?;
        let input = ffmpeg.stdin.take().ok_or_else(|| anyhow!("ffmpeg has no input"))?;
        let ffmpeg = std::thread::spawn(|| ffmpeg.wait_with_output());
        let rendered = render::video(&mut scene, frames, input);
        let ffmpeg = ffmpeg.join().unwrap_or_else(|panic| resume_unwind(panic))?;
        if !ffmpeg.status.success() {
            bail!("ffmpeg failed ({}): {}", ffmpeg.status, String::from_utf8_lossy(&ffmpeg.stderr).trim());
        }
        rendered?;
    }
    let seconds = started.elapsed().as_secs_f64();
    let gpu = &scene.gpu.info;
    println!(
        "{}: {count} frames ({:.2}s of video) in {seconds:.2}s ({:.0} fps), plus {loaded:.2}s loading, \
         with {encoder} on {} ({:?})",
        output.out.display(),
        count / comp.fps,
        count / seconds,
        gpu.name,
        gpu.backend
    );
    Ok(())
}

fn stills(spec: &Path, times: &[f64], out: &Path) -> Result<()> {
    let comp = spec::load(spec)?;
    let mut scene = Scene::load(&comp, Gpu::new()?)?;
    let frames = times.iter().map(|&time| comp.frame_at(time)).collect::<Result<Vec<_>>>()?;
    let single = times.len() == 1 && out.extension().is_some();
    for (time, frame) in times.iter().zip(frames) {
        let path = if single { out.to_path_buf() } else { out.join(format!("still_{time}.png")) };
        save(render::still(&mut scene, frame)?, &path)?;
        println!("{}", path.display());
    }
    Ok(())
}

fn contact_sheet(spec: &Path, out: &Path, count: u32, times: Option<Vec<f64>>, width: u32) -> Result<()> {
    let comp = spec::load(spec)?;
    let mut scene = Scene::load(&comp, Gpu::new()?)?;
    let middle = |i: u32| (f64::from(i) + 0.5) * comp.duration / f64::from(count);
    let times = times.unwrap_or_else(|| (0..count).map(middle).collect());
    let frames = times.iter().map(|&time| Ok((time, comp.frame_at(time)?))).collect::<Result<Vec<_>>>()?;
    let images = frames.into_iter().map(|(time, frame)| Ok((time, render::still(&mut scene, frame)?)));
    save(sheet::compose(&images.collect::<Result<Vec<_>>>()?, width), out)?;
    let times: Vec<String> = times.iter().map(|time| format!("{time:.2}")).collect();
    println!("{}: frames at {}s", out.display(), times.join(", "));
    Ok(())
}

/// Every audio file holds sound ffmpeg can read. Skipped, with a warning, when ffprobe isn't installed.
fn check_audio(comp: &Comp) -> Result<()> {
    if comp.audio.is_empty() {
        return Ok(());
    }
    if !encode::installed("ffprobe") {
        eprintln!("warning: ffprobe isn't installed, so the audio files weren't checked");
        return Ok(());
    }
    let error = |(i, audio): (usize, &spec::Audio)| {
        video::check_audio(&audio.src).err().map(|e| format!("audio[{i}].src: {e:#}"))
    };
    let errors: Vec<String> = comp.audio.iter().enumerate().filter_map(error).collect();
    if !errors.is_empty() {
        bail!("{}", errors.join("\n"));
    }
    Ok(())
}

fn make_parent(path: &Path) -> Result<()> {
    Ok(path.parent().map_or(Ok(()), std::fs::create_dir_all)?)
}

fn save(image: image::RgbaImage, path: &Path) -> Result<()> {
    use image::codecs::{jpeg::JpegEncoder, png};
    let mut file = Vec::new();
    if ["jpg", "jpeg"].contains(&encode::extension(path).as_str()) {
        let opaque = image::DynamicImage::ImageRgba8(image).to_rgb8();
        opaque.write_with_encoder(JpegEncoder::new_with_quality(&mut file, 90))?;
    } else {
        let (compression, filter) = (png::CompressionType::Fast, png::FilterType::Adaptive);
        image.write_with_encoder(png::PngEncoder::new_with_quality(&mut file, compression, filter))?;
    }
    make_parent(path)?;
    Ok(std::fs::write(path, file)?)
}
