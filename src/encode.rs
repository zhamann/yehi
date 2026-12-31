use crate::spec::{Audio, Comp};
use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Codec {
    H264,
    Hevc,
    Prores,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Quality {
    Draft,
    Standard,
    High,
}

#[derive(clap::Args)]
pub struct Output {
    /// Output file: .mp4, .mov or .mkv (`ProRes`: .mov or .mkv).
    #[arg(short, long)]
    pub out: PathBuf,
    #[arg(long, value_enum, default_value = "h264")]
    codec: Codec,
    /// auto, hardware, software, or an ffmpeg encoder name such as libx264.
    #[arg(long, default_value = "auto")]
    encoder: String,
    #[arg(long, value_enum, default_value = "standard")]
    quality: Quality,
    /// Target bitrate such as 12M, overriding --quality's.
    #[arg(long)]
    bitrate: Option<String>,
}

/// What a codec can be encoded with, best first, and the files it goes in.
struct Support {
    hardware: &'static [&'static str],
    software: &'static str,
    extensions: &'static [&'static str],
}

impl Codec {
    fn support(self) -> Support {
        let mpeg = &["mp4", "mov", "mkv", "m4v"];
        match self {
            Codec::H264 => Support {
                hardware: &["h264_videotoolbox", "h264_nvenc", "h264_qsv"],
                software: "libx264",
                extensions: mpeg,
            },
            Codec::Hevc => Support {
                hardware: &["hevc_videotoolbox", "hevc_nvenc", "hevc_qsv"],
                software: "libx265",
                extensions: mpeg,
            },
            Codec::Prores => {
                Support { hardware: &["prores_videotoolbox"], software: "prores_ks", extensions: &["mov", "mkv"] }
            }
        }
    }
}

/// The ffmpeg or ffprobe to run: `YEHI_FFMPEG` / `YEHI_FFPROBE` when set, else the one on the PATH.
pub fn tool(name: &str) -> String {
    std::env::var(env_var(name)).unwrap_or_else(|_| name.to_string())
}

fn env_var(name: &str) -> String {
    format!("YEHI_{}", name.to_ascii_uppercase())
}

/// What to say when ffmpeg or ffprobe can't be started.
pub fn missing(name: &str) -> String {
    let var = env_var(name);
    match std::env::var(&var) {
        Ok(v) => format!("{var} is set to `{v}`, which can't be run; point it at the {name} program, or unset it"),
        Err(_) => format!(
            "{name} isn't installed or isn't on the PATH. Install ffmpeg (macOS: brew install ffmpeg; Debian/Ubuntu: \
             apt install ffmpeg; Windows: winget install ffmpeg), or set YEHI_FFMPEG and YEHI_FFPROBE to its programs"
        ),
    }
}

/// Whether ffmpeg or ffprobe can be run here.
pub fn installed(name: &str) -> bool {
    Command::new(tool(name)).arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
}

/// A file name's extension in lowercase, or nothing.
pub fn extension(path: &Path) -> String {
    path.extension().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

fn works(encoder: &str) -> bool {
    Command::new(tool("ffmpeg"))
        .args("-v error -f lavfi -i color=s=256x256:d=0.1 -frames:v 2 -c:v".split(' '))
        .args([encoder, "-f", "null", "-"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The ffmpeg encoder to use for a codec: `auto`, `hardware`, `software`, or one by name.
pub fn pick(codec: Codec, preference: &str) -> Result<String> {
    let listed =
        Command::new(tool("ffmpeg")).args(["-hide_banner", "-encoders"]).output().with_context(|| missing("ffmpeg"))?;
    let listed = String::from_utf8_lossy(&listed.stdout);
    let listed = |encoder: &&str| listed.split_whitespace().any(|word| word == *encoder);
    let Support { hardware, software, .. } = codec.support();
    let hardware = || hardware.iter().copied().find(|encoder| listed(encoder) && works(encoder));
    let software = || Some(software).filter(listed);
    let found = match preference {
        "auto" => hardware().or_else(software),
        "hardware" => hardware(),
        "software" => software(),
        name => Some(name).filter(listed),
    };
    found.map(str::to_string).with_context(|| {
        format!("ffmpeg here can't encode {codec:?} with --encoder {preference}; `ffmpeg -encoders` lists what it has")
    })
}

impl Output {
    /// The file's extension suits the codec, and the bitrate is one ffmpeg reads.
    pub fn check(&self) -> Result<()> {
        let extensions = self.codec.support().extensions;
        if !extensions.contains(&extension(&self.out).as_str()) {
            let codec = format!("{:?}", self.codec).to_ascii_lowercase();
            bail!("-o {}: {codec} video goes in a file ending in .{}", self.out.display(), extensions.join(" or ."));
        }
        let Some(bitrate) = &self.bitrate else { return Ok(()) };
        let digits = bitrate.strip_suffix(['k', 'K', 'm', 'M', 'g', 'G']).unwrap_or(bitrate);
        let positive = digits.parse().is_ok_and(|x: f64| x > 0.0 && x.is_finite());
        if !positive || digits.starts_with('+') {
            bail!("--bitrate must be bits per second with an optional k, M or G, such as 12M or 800k, got `{bitrate}`");
        }
        Ok(())
    }

    pub fn pick(&self) -> Result<String> {
        pick(self.codec, &self.encoder)
    }

    fn video_args(&self, encoder: &str, comp: &Comp) -> String {
        let level = self.quality as usize;
        let bitrate = self.bitrate.clone().unwrap_or_else(|| {
            let bits = f64::from(comp.width) * f64::from(comp.height) * comp.fps * [0.05, 0.16, 0.3][level];
            format!("{}k", (bits / 1000.0).round() as u64)
        });
        let rate = |crf: [u32; 3]| match &self.bitrate {
            Some(bitrate) => format!("-b:v {bitrate}"),
            None => format!("-crf {}", crf[level]),
        };
        let preset = ["ultrafast", "veryfast", "medium"][level];
        let keyframes = format!("-g {}", (comp.fps * 2.0).round() as u32);
        match encoder {
            "prores_ks" => format!("-profile:v {}", ["1", "3", "3"][level]),
            "prores_videotoolbox" => format!("-profile:v {}", ["lt", "hq", "hq"][level]),
            "libx264" => format!("-preset {preset} {} {keyframes}", rate([28, 20, 17])),
            "libx265" => {
                let rate = rate([30, 23, 20]);
                format!("-preset {preset} {rate} -tag:v hvc1 -x265-params log-level=error {keyframes}")
            }
            _ if encoder.contains("nvenc") => {
                format!("-preset {} -b:v {bitrate} {keyframes}", ["p3", "p3", "p5"][level])
            }
            _ => {
                let speed = if encoder.contains("videotoolbox") { "-allow_sw 1 -prio_speed 1 " } else { "" };
                let tag = if encoder.starts_with("hevc") { "-tag:v hvc1 " } else { "" };
                format!("-b:v {bitrate} {speed}{tag}{keyframes}")
            }
        }
    }

    /// Start ffmpeg reading raw frames from stdin and mixing in `audio`, for a span of the timeline in seconds.
    pub fn encode(&self, encoder: &str, comp: &Comp, audio: &[Audio], span: Range<f64>) -> Result<Child> {
        let mut cmd = Command::new(tool("ffmpeg"));
        cmd.args("-y -hide_banner -loglevel error -nostdin -f rawvideo -pix_fmt yuv420p".split(' '));
        cmd.args("-color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709".split(' '));
        cmd.args(["-s", &format!("{}x{}", comp.width, comp.height), "-r", &comp.fps.to_string(), "-i", "pipe:0"]);
        for track in audio {
            if track.looped {
                cmd.args(["-stream_loop", "-1"]);
            }
            cmd.arg("-i").arg(&track.src);
        }
        if !audio.is_empty() {
            cmd.args(["-filter_complex", &audio_graph(audio, comp, &span), "-map", "0:v", "-map", "[aout]"]);
            let codec = if encoder.starts_with("prores") { "-c:a pcm_s16le" } else { "-c:a aac -b:a 192k" };
            cmd.args(codec.split(' '));
        }
        cmd.args(["-c:v", encoder]).args(self.video_args(encoder, comp).split(' '));
        cmd.args(["-t", &(span.end - span.start).to_string()]);
        if extension(&self.out) != "mkv" {
            cmd.args(["-movflags", "+faststart"]);
        }
        cmd.arg(&self.out).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        cmd.spawn().with_context(|| missing("ffmpeg"))
    }
}

fn audio_filters(index: usize, audio: &Audio, duration: f64) -> String {
    let dur = audio.duration.unwrap_or(duration - audio.start).max(0.0);
    let seconds_before_video = (-audio.start).max(0.0);
    let mut filters = vec![
        format!("[{}:a]atrim=start={}:duration={dur}", index + 1, audio.trim),
        "asetpts=PTS-STARTPTS".to_string(),
        "aresample=48000".to_string(),
        format!("volume={}", audio.volume),
    ];
    if audio.fade_in > 0.0 {
        filters.push(format!("afade=t=in:d={}", audio.fade_in));
    }
    if audio.fade_out > 0.0 {
        filters.push(format!("afade=t=out:st={}:d={}", (dur - audio.fade_out).max(0.0), audio.fade_out));
    }
    if seconds_before_video > 0.0 {
        filters.push(format!("atrim=start={seconds_before_video}"));
    }
    filters.push(format!("asetpts=N/SR/TB+{}/TB", audio.start.max(0.0)));
    filters.push("aresample=async=1:first_pts=0".to_string());
    format!("{}[a{index}];", filters.join(","))
}

fn audio_graph(audio: &[Audio], comp: &Comp, span: &Range<f64>) -> String {
    let tracks: Vec<String> = (0..).zip(audio).map(|(i, track)| audio_filters(i, track, comp.duration)).collect();
    let inputs: Vec<String> = (0..audio.len()).map(|i| format!("[a{i}]")).collect();
    let mix = format!(
        "amix=inputs={}:normalize=0:dropout_transition=0,apad=whole_dur={end},atrim=start={}:end={end},asetpts=N/SR/TB",
        audio.len(),
        span.start,
        end = span.end
    );
    let level = comp.loudness.map(|l| format!(",loudnorm=I={l}:TP=-1.5:LRA=11,aresample=48000")).unwrap_or_default();
    format!("{}{}{mix}{level}[aout]", tracks.concat(), inputs.concat())
}
