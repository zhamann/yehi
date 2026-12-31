use crate::encode::{missing, tool};
use crate::spec::Video;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, sync_channel};

const READ_AHEAD_SECONDS: f64 = 2.0;

pub struct Info {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    pub has_audio: bool,
    has_alpha: bool,
    start: f64,
    /// When each frame is shown, in order.
    times: Vec<f64>,
}

#[derive(Deserialize)]
struct Probe {
    #[serde(default)]
    streams: Vec<Stream>,
    #[serde(default)]
    format: Container,
}

#[derive(Default, Deserialize)]
struct Container {
    duration: Option<String>,
    start_time: Option<String>,
}

#[derive(Deserialize)]
struct Stream {
    codec_type: Option<String>,
    #[serde(default)]
    width: u32,
    #[serde(default)]
    height: u32,
    #[serde(default)]
    pix_fmt: String,
    avg_frame_rate: Option<String>,
    start_time: Option<String>,
}

impl Probe {
    fn has_audio(&self) -> bool {
        self.stream("audio").is_some()
    }

    fn stream(&self, kind: &str) -> Option<&Stream> {
        self.streams.iter().find(|stream| stream.codec_type.as_deref() == Some(kind))
    }
}

fn ffprobe(src: &Path, args: &[&str], format: &str) -> Result<Vec<u8>> {
    let out = Command::new(tool("ffprobe"))
        .args(["-v", "error"])
        .args(args)
        .args(["-of", format])
        .arg(src)
        .output()
        .with_context(|| missing("ffprobe"))?;
    if !out.status.success() {
        bail!("ffprobe can't read {}: {}", src.display(), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(out.stdout)
}

fn probe_streams(src: &Path, entries: &str) -> Result<Probe> {
    Ok(serde_json::from_slice(&ffprobe(src, &["-show_entries", entries], "json")?)?)
}

/// Whether a file holds an audio stream ffmpeg can read.
pub fn check_audio(src: &Path) -> Result<()> {
    if !probe_streams(src, "stream=codec_type")?.has_audio() {
        bail!("{} has no audio stream", src.display());
    }
    Ok(())
}

pub fn probe(src: &Path) -> Result<Info> {
    let entries = "stream=codec_type,width,height,pix_fmt,avg_frame_rate,start_time:format=duration,start_time";
    let probe = probe_streams(src, entries)?;
    let video = probe.stream("video").with_context(|| format!("{} has no video stream", src.display()))?;
    let seconds = |x: &Option<String>| x.as_deref().and_then(finite);
    let duration = seconds(&probe.format.duration).unwrap_or(0.0);
    let start = seconds(&probe.format.start_time).unwrap_or(0.0);
    let mut times = packet_times(src)?.unwrap_or_else(|| {
        let rate = video.avg_frame_rate.as_deref().and_then(|rate| rate.split_once('/'));
        let rate = rate.and_then(|(frames, seconds)| Some(finite(frames)? / finite(seconds)?));
        let rate = rate.filter(|rate| rate.is_finite() && *rate > 0.0).unwrap_or(30.0);
        let first = seconds(&video.start_time).unwrap_or(start);
        let count = ((duration - (first - start)) * rate).round().max(1.0) as usize;
        (0..count).map(|k| first + k as f64 / rate).collect()
    });
    times.sort_by(f64::total_cmp);
    times.dedup();
    Ok(Info {
        width: video.width,
        height: video.height,
        duration,
        has_audio: probe.has_audio(),
        has_alpha: ["yuva", "rgba", "argb", "bgra", "gbrap"].iter().any(|alpha| video.pix_fmt.contains(alpha)),
        start,
        times,
    })
}

fn finite(text: &str) -> Option<f64> {
    text.trim().parse().ok().filter(|x: &f64| x.is_finite())
}

/// When each video packet is shown, or None when some don't say. Packets marked `D` are discarded, never shown.
fn packet_times(src: &Path) -> Result<Option<Vec<f64>>> {
    let packets = ffprobe(src, &["-select_streams", "v:0", "-show_entries", "packet=pts_time,flags"], "csv=p=0")?;
    let packets = String::from_utf8_lossy(&packets);
    let shown = packets.lines().map(|line| line.split_once(',').unwrap_or((line, "")));
    let times: Option<Vec<f64>> =
        shown.filter(|(_, flags)| !flags.contains('D')).map(|(time, _)| finite(time)).collect();
    Ok(times.filter(|times| !times.is_empty()))
}

fn passthrough() -> &'static str {
    static FLAG: OnceLock<&str> = OnceLock::new();
    FLAG.get_or_init(|| {
        let new = Command::new(tool("ffmpeg"))
            .args(["-v", "error", "-f", "lavfi", "-i", "nullsrc=s=16x16:d=0.04", "-fps_mode", "passthrough"])
            .args(["-f", "null", "-"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if new { "-fps_mode" } else { "-vsync" }
    })
}

/// Reads a video layer's frames, each one the source frame on screen at its time.
pub struct Decoder {
    src: PathBuf,
    info: Info,
    size: (u32, u32),
    trim: f64,
    fps: f64,
    frames: i64,
    looped: bool,
    ffmpeg: Option<Ffmpeg>,
    shown: Option<usize>,
}

/// An ffmpeg decoding from some frame on, a few frames ahead.
struct Ffmpeg {
    child: Child,
    frames: Receiver<Vec<u8>>,
    next: usize,
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}

impl Decoder {
    pub fn new(video: &Video, info: Info, size: (u32, u32), fps: f64) -> Decoder {
        let trim = video.trim();
        let frames = (((info.duration - trim) * fps).floor() as i64).max(1);
        let src = video.src.clone();
        Decoder { src, info, size, trim, fps, frames, looped: video.looped(), ffmpeg: None, shown: None }
    }

    fn source_frame(&self, idx: i64) -> usize {
        let k = if self.looped { idx.rem_euclid(self.frames) } else { idx.clamp(0, self.frames - 1) };
        let at = self.info.start + self.trim + k as f64 / self.fps + 1e-6;
        self.info.times.partition_point(|&t| t <= at).saturating_sub(1)
    }

    fn start(&self, first: usize) -> Result<Ffmpeg> {
        let times = &self.info.times;
        let seek = if first == 0 { 0.0 } else { f64::midpoint(times[first - 1], times[first]) - self.info.start };
        let (w, h) = self.size;
        let premultiply = if self.info.has_alpha { ",premultiply=inplace=1" } else { "" };
        let mut child = Command::new(tool("ffmpeg"))
            .args(["-v", "error", "-nostdin", "-ss", &format!("{:.6}", seek.max(0.0)), "-i"])
            .arg(&self.src)
            .args(["-map", "0:v:0", "-an", "-vf", &format!("scale={w}:{h}:flags=bicubic{premultiply}")])
            .args([passthrough(), "passthrough", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| missing("ffmpeg"))?;
        let mut stdout = child.stdout.take().context("ffmpeg has no output")?;
        let (tx, frames) = sync_channel(6);
        let mut read = move || {
            let mut pixels = vec![0u8; (w * h * 4) as usize];
            stdout.read_exact(&mut pixels).ok().map(|()| pixels)
        };
        std::thread::spawn(move || while read().is_some_and(|pixels| tx.send(pixels).is_ok()) {});
        Ok(Ffmpeg { child, frames, next: first })
    }

    /// The pixels for layer frame `idx`, or None when they're the ones it gave last.
    pub fn frame(&mut self, idx: i64) -> Result<Option<Vec<u8>>> {
        let want = self.source_frame(idx);
        if self.shown == Some(want) {
            return Ok(None);
        }
        let times = &self.info.times;
        let near = |ffmpeg: &Ffmpeg| ffmpeg.next <= want && times[want] - times[ffmpeg.next] <= READ_AHEAD_SECONDS;
        let ffmpeg = match self.ffmpeg.take().filter(near) {
            Some(ffmpeg) => ffmpeg,
            None => self.start(want)?,
        };
        let ffmpeg = self.ffmpeg.insert(ffmpeg);
        let mut latest = None;
        while ffmpeg.next <= want
            && let Ok(pixels) = ffmpeg.frames.recv()
        {
            latest = Some(pixels);
            ffmpeg.next += 1;
        }
        self.shown = Some(want);
        Ok(latest)
    }
}
