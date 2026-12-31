use crate::gpu::{Converter, Gpu, PixelFormat};
use crate::scene::{Frame, Scene};
use anyhow::{Context, Result};
use image::RgbaImage;
use std::collections::VecDeque;
use std::io::Write;
use std::ops::Range;
use std::panic::resume_unwind;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};

const IN_FLIGHT: usize = 4;

/// A frame the GPU is drawing into a buffer the CPU can read.
struct Drawing {
    buffer: wgpu::Buffer,
    submission: Option<wgpu::SubmissionIndex>,
}

impl Drawing {
    fn start(scene: &mut Scene, frame: u32, converter: &Converter, buffer: wgpu::Buffer) -> Result<Drawing> {
        let Frame { instances, ops } = scene.frame(frame)?;
        let gpu = &mut scene.gpu;
        gpu.write_instances(&instances);
        let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        gpu.record(&mut enc, &scene.main, scene.comp.background, &ops);
        gpu.convert(&mut enc, converter, frame, &buffer);
        let submission = gpu.queue.submit([enc.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        Ok(Drawing { buffer, submission })
    }

    /// Wait for the frame, copy its pixels out, and give the buffer back for another.
    fn finish(self, gpu: &Gpu, pixels: &mut [u8]) -> Result<wgpu::Buffer> {
        gpu.device.poll(wgpu::PollType::Wait { submission_index: self.submission, timeout: None })?;
        pixels.copy_from_slice(&self.buffer.get_mapped_range(..)?);
        self.buffer.unmap();
        Ok(self.buffer)
    }
}

/// Draw one frame as an image.
pub fn still(scene: &mut Scene, frame: u32) -> Result<RgbaImage> {
    let converter = scene.gpu.converter(&scene.main, PixelFormat::Rgba)?;
    let mut image = RgbaImage::new(scene.comp.width, scene.comp.height);
    let buffer = converter.readback(&scene.gpu);
    Drawing::start(scene, frame, &converter, buffer)?.finish(&scene.gpu, &mut image)?;
    Ok(image)
}

/// Write frames as raw video, keeping several in flight so the GPU, the copy back and the encoder all work at once.
pub fn video(scene: &mut Scene, frames: Range<u32>, mut encoder: impl Write + Send) -> Result<()> {
    let (drawn, to_write) = sync_channel::<Vec<u8>>(IN_FLIGHT);
    let (written, to_reuse) = sync_channel(IN_FLIGHT + 2);
    std::thread::scope(|threads| {
        let writer = threads.spawn(move || -> std::io::Result<()> {
            to_write.into_iter().try_for_each(|pixels| {
                encoder.write_all(&pixels)?;
                written.try_send(pixels).ok();
                Ok(())
            })
        });
        let drew = draw(scene, frames, drawn, &to_reuse);
        writer.join().unwrap_or_else(|panic| resume_unwind(panic)).context("the encoder stopped reading frames")?;
        drew
    })
}

fn draw(scene: &mut Scene, frames: Range<u32>, drawn: SyncSender<Vec<u8>>, spares: &Receiver<Vec<u8>>) -> Result<()> {
    let converter = scene.gpu.converter(&scene.main, PixelFormat::Yuv420)?;
    let finish = move |drawing: Drawing, gpu: &Gpu| {
        let mut pixels = spares.try_recv().unwrap_or_else(|_| vec![0; drawing.buffer.size() as usize]);
        let buffer = drawing.finish(gpu, &mut pixels)?;
        drawn.send(pixels)?;
        anyhow::Ok(buffer)
    };
    let mut drawings = VecDeque::new();
    for frame in frames {
        let oldest = if drawings.len() == IN_FLIGHT { drawings.pop_front() } else { None };
        let buffer = match oldest {
            Some(drawing) => finish(drawing, &scene.gpu)?,
            None => converter.readback(&scene.gpu),
        };
        drawings.push_back(Drawing::start(scene, frame, &converter, buffer)?);
    }
    drawings.into_iter().try_for_each(|drawing| finish(drawing, &scene.gpu).map(drop))
}
