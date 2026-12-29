# Yehi

Yehi turns one JSON file into an MP4 on the GPU, with no browser. The nine-second 1080x1920 video below is [43 lines of JSON](examples/hello.json) and one font file, and it renders in about 1.5 seconds on an Apple M4.

![A purple asterisk spins, three orange bars slide, and a green ball bounces above the words “Spin”, “Slide”, and “Bounce”](https://raw.githubusercontent.com/zhamann/yehi/main/docs/hello.webp)

It's an open-source command-line tool built for an AI agent or a script to drive. You describe the video as one JSON file (canvas, timeline, layers, keyframes, expressions). `yehi docs` prints the whole spec, `yehi check` names the field that's wrong and says what's allowed there, and `yehi sheet` puts twelve labeled frames on one image in about 0.2 seconds, so an agent can look at its work after every change.

![Twelve frames labeled with their timestamps, four each from Spin, Slide, and Bounce](https://raw.githubusercontent.com/zhamann/yehi/main/docs/hello.jpg)

That's `yehi sheet` on [examples/hello.json](examples/hello.json). The only other file it needs is [Inter Bold](examples/fonts/Inter-Bold.ttf).

It does one thing. There's no editor, no timeline UI, and no browser. A spec goes in, a video comes out, and every frame is a pure function of time. It's quick because frames are composited on the GPU, converted to YUV there, and handed to the fastest encoder the machine has.

## How fast

A real 64-second 1080x1920 social video (14 scenes of engraved plates, kinetic type, slot reveals, write-ons, camera shake, grain, vignette and a dozen shader passes, which isn't in this repo) on an Apple M4:

| | Time |
|---|---|
| `yehi video` (H.264) | 9 s |
| `yehi video --codec hevc` | 5.3 s |
| `yehi video --quality draft` | 3.4 s |
| `yehi sheet` (12 labeled frames) or `yehi still` | under 1 s |
| Linux container, no GPU (software Vulkan), draft | 53 s |

The same video took 115 s with the Python and numpy renderer yehi replaced. The compositor alone runs at about 600 frames a second at 1080x1920, and the rest of the time goes to the encoder. [examples/hello.json](examples/hello.json), 9 seconds, renders in about 1.5 s on the same machine.

## Install

Run it with npx, which downloads the prebuilt binary for the machine on first use (macOS 11 or later on Apple silicon or Intel, Linux x64 or arm64 with glibc 2.17 or later, Windows x64):

```bash
npx @zhamann/yehi video video.json -o out.mp4
```

Or install it once with `npm install -g @zhamann/yehi` (which puts `yehi` on the PATH), download a binary from the [releases](https://github.com/zhamann/yehi/releases), or build it from source with [Rust](https://rustup.rs) 1.90 or later (`cargo install yehi`).

yehi needs [ffmpeg](https://ffmpeg.org) on the PATH (`brew install ffmpeg`, `apt install ffmpeg`, `winget install ffmpeg`), or `YEHI_FFMPEG` and `YEHI_FFPROBE` set to its programs. On Linux without a GPU, also install a software Vulkan driver (`apt install mesa-vulkan-drivers` or `dnf install mesa-vulkan-drivers`). The Docker image includes both:

```bash
docker build -t yehi .
docker run --rm -v "$PWD:/work" yehi video video.json -o out.mp4
```

Without a GPU passed through, the image renders on the CPU through Mesa's software Vulkan driver (lavapipe). With an NVIDIA GPU (`--gpus all`) it uses the GPU and NVENC.

`yehi info` shows which GPU and encoders it will use.

## Use

```bash
yehi check video.json                 # validate and load everything
yehi sheet video.json -o sheet.jpg    # evenly spaced frames on one image, labeled with their times
yehi still video.json 1.5 4 -o stills/
yehi video video.json -o out.mp4      # --codec h264|hevc|prores, --quality draft|standard|high
yehi video video.json -o part.mp4 --start 10 --end 14
yehi docs                             # the full spec reference
```

A spec:

```json
{
  "width": 1080, "height": 1920, "fps": 30, "duration": 3, "background": "#14131a",
  "layers": [
    {"type": "shader", "effect": "linear_gradient", "params": {"color_a": "#1d1b2a", "color_b": "#3a3150"}},
    {"type": "text", "text": "EVERY FRAME", "font": "fonts/Inter-Bold.ttf", "font_size": 60,
     "color": "#f3ead8", "tracking": "0.18 + 0.5 * (1 - outExpo(t / 0.6))", "opacity": "clamp(t / 0.3, 0, 1)"},
    {"type": "rect", "size": [560, 170], "color": "#e8b27a", "position": [540, 1100], "start": 1,
     "reveal": {"progress": "outExpo(t / 0.3)", "angle": -90}},
    {"type": "shader", "effect": "grain", "params": {"amount": 0.035}}
  ]
}
```

Layers are images, videos, text, rects, ellipses, shaders, and groups. Animatable properties (position, scale, rotation, opacity, colors, sizes, clips and more) can be a number, a math expression of time (`"540 + 20 * sin(t * 3)"`), or keyframes with easing. Text is shaped with kerning and can animate its tracking or each glyph. Layers can be clipped, wiped on, masked, and blended, and groups make scenes and can be isolated into their own layer. Shader layers run your WGSL per pixel and can read what's beneath them, for gradients, grain, grades, and anything else procedural. Audio files and video soundtracks are mixed in the same pass, optionally normalized to a loudness target.

[docs/spec.md](docs/spec.md) is the complete reference (`yehi docs` prints it), and [examples/hello.json](examples/hello.json) shows how to animate shapes with expressions and slide between scenes with keyframes.

## For agents

The CLI is built to be driven by an agent:

- `yehi docs` prints the whole spec, so an agent can learn it from the tool itself.
- Errors name the field and say what's allowed: `layers[2].layers[0].opacity: unknown function 'easeOut'; available: ...`. Unknown fields are errors, so typos never silently render wrong.
- `yehi sheet` puts a dozen labeled frames on one image in well under a second, so checking the work is cheap enough to do every time.
- Frames are independent, so `--start`/`--end` render any part on its own.

[skills/yehi/SKILL.md](skills/yehi/SKILL.md) is a skill for Claude Code, Codex, and other agents that read skills. Install it with:

```bash
npx skills add zhamann/yehi
```

Then ask for a video in plain words, and the agent writes the spec, looks at the frames, and renders it.

## How it compares

[Remotion](https://www.remotion.dev) and [HyperFrames](https://github.com/heygen-com/hyperframes) also make videos from code, and both draw their frames in a browser. Yehi has its own GPU renderer, which is the main reason to choose it and the main reason not to.

| | Yehi | Remotion | HyperFrames |
|---|---|---|---|
| You write | JSON | React components | HTML, CSS, and JavaScript |
| Frames are drawn by | the GPU, through wgpu | headless Chrome | headless Chrome |
| Preview | labeled frames on one image, or stills | an editor in the browser | an editor in the browser |
| License | MIT | [source-available](https://github.com/remotion-dev/remotion/blob/main/LICENSE.md), paid for companies with more than 3 employees | Apache 2.0 |

Choose one of the others if your video is made of web components, needs CSS layout, or will be edited by a person in a timeline. Choose Yehi if an agent or a script writes the video and you want it rendered quickly with nothing but a binary and ffmpeg. It also works where you'd otherwise call a hosted JSON-to-video API, because the rendering happens on your own machine.

## How it works

- **Load once.** The spec is parsed and validated, then images and masks are decoded and mipmapped in parallel, text is shaped (swash) into a shared glyph atlas, and shader layers are compiled (naga checks them first, so a mistake is an error message, not a crash).
- **Each frame is a draw list.** Evaluating the layer tree at a time gives one buffer of instanced quads and a few ops, and consecutive quads with the same texture batch into one draw. Isolated groups and shaders that read their backdrop split the render pass only where they must.
- **The GPU does the pixels** ([wgpu](https://wgpu.rs): Metal, Vulkan, DX12), compositing premultiplied color in 16-bit float, then converting to dithered BT.709 YUV 4:2:0 in a compute shader so the CPU only copies 3 MB a frame.
- **Everything overlaps.** Four frames are in flight: while the GPU draws one, earlier ones are copied back and piped to ffmpeg on another thread, which encodes with VideoToolbox on macOS, NVENC on NVIDIA, or x264/x265 elsewhere.

Because a frame depends only on its time, a render can be split across processes or machines and the parts joined, with `--start`/`--end` as the building block.

## Contributing

Bug reports and pull requests are welcome, and [CONTRIBUTING.md](CONTRIBUTING.md) covers building, testing, and the project's rules. Report security issues privately, as [SECURITY.md](SECURITY.md) describes.

## The name

The name is the Hebrew "let there be" of Genesis 1:3, because you describe the video and there it is.

## Author

Built by [Zac Hamann](https://zhamann.com), with a [write-up](https://zhamann.com/projects/yehi/) of how it's built. Zac also makes [jethro](https://github.com/zhamann/jethro), which is cron for AI agents, [jericho](https://github.com/zhamann/jericho), which is a Mac menu bar to-do list that coding agents fill in, [goshen](https://github.com/zhamann/goshen), which deploys web apps to your own server, [beka](https://github.com/zhamann/beka), which keeps household finances for an AI agent, and [manna](https://github.com/zhamann/manna), a self-hosted recipe app.

## License

[MIT](LICENSE). The binaries also include Rust crates under their own permissive licenses, listed in the `THIRD-PARTY-LICENSES.txt` that ships with each one. The example uses Inter Bold under the [SIL Open Font License](examples/fonts/OFL.txt).
