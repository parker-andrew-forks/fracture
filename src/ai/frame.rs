use super::Crop;
use crate::{
    application_channel_creator::AiSide,
    global_application_state::{CpuFrame, FRAME_TRANSFER, FrameData, LastReported},
    stream_creation::start_mirror_stream::ScanRequest,
};
use image::{ExtendedColorType, RgbImage, codecs::jpeg::JpegEncoder, imageops};
use std::{
    sync::OnceLock,
    time::{Duration, Instant, SystemTime},
};

/// Pictures inside of these limits aren't resized again by the providers, so the coordinates
/// that are returned match the picture that was sent.
const MAX_SIDE: f64 = 1280.0;
const MAX_PIXELS: f64 = 1280.0 * 800.0;

const JPEG_QUALITY: u8 = 80;

/// The order of the colors in the recorded frames. It's set once the video format is known.
pub static PIXEL_FORMAT: OnceLock<wgpu::TextureFormat> = OnceLock::new();

pub struct Picture {
    pub jpeg: Vec<u8>,
    /// The size of the JPEG
    pub size: (u32, u32),
    /// The size of the recorded window that the picture was made from
    pub source_size: (u32, u32),
}

impl Picture {
    /// Converts an area on the picture into an area on the recorded window.
    pub fn to_source(&self, (x, y, width, height): (f64, f64, f64, f64)) -> Option<Crop> {
        let scale_x = self.source_size.0 as f64 / self.size.0 as f64;
        let scale_y = self.source_size.1 as f64 / self.size.1 as f64;

        Crop::from_rect(
            (x * scale_x, y * scale_y, width * scale_x, height * scale_y),
            self.source_size,
        )
    }

    /// Converts an area on the recorded window into an area on the picture.
    pub fn from_source(&self, crop: &Crop) -> (u32, u32, u32, u32) {
        let scale_x = self.size.0 as f64 / self.source_size.0 as f64;
        let scale_y = self.size.1 as f64 / self.source_size.1 as f64;

        (
            (crop.x as f64 * scale_x).round() as u32,
            (crop.y as f64 * scale_y).round() as u32,
            (crop.width as f64 * scale_x).round() as u32,
            (crop.height as f64 * scale_y).round() as u32,
        )
    }
}

/// Takes a picture of the entire recorded window, including the parts that are cropped out.
pub fn take_picture(channels: &AiSide) -> Result<Picture, String> {
    let format = PIXEL_FORMAT
        .get()
        .ok_or("The recording hasn't started yet.")?;

    let is_bgr = match format.remove_srgb_suffix() {
        wgpu::TextureFormat::Bgra8Unorm => true,
        wgpu::TextureFormat::Rgba8Unorm => false,
        other => return Err(format!("{other:?} recordings are not supported.")),
    };

    let requested = SystemTime::now();
    let started = Instant::now();
    let mut last_request: Option<Instant> = None;

    while started.elapsed() < Duration::from_secs(5) {
        let frame = FRAME_TRANSFER.lock().unwrap().clone();

        if let Some(frame) = frame {
            match &*frame.frame_data {
                FrameData::CpuData(cpu) => return encode(cpu, &frame, is_bgr),
                FrameData::DmaBuffers(dma) => {
                    if let Some(cpu) = &dma.saved_cpu_frame {
                        if cpu.scan_time > requested {
                            return encode(cpu, &frame, is_bgr);
                        }
                    }
                }
            }
        }

        // DMA buffers are only readable by the GPU, so the rendering thread needs to copy it. The
        // request is lost if the redraw that received it failed, so it's repeated.
        if last_request.is_none_or(|v| v.elapsed() > Duration::from_millis(500)) {
            let _ = channels.gpu_frame_scan_requested.send(ScanRequest::new());
            let _ = channels.new_frame_notifier.send(());

            last_request = Some(Instant::now());
        }

        std::thread::sleep(Duration::from_millis(20));
    }

    Err("Timed out waiting for a frame from the recording.".into())
}

fn encode(cpu: &CpuFrame, frame: &LastReported, is_bgr: bool) -> Result<Picture, String> {
    let (off_x, off_y) = frame.last_known_offsets;
    let (stride, rows) = (cpu.layout.width, cpu.layout.height);

    // The window can change size between frames, so the last reported size might not fit.
    let width = frame.window_dimensions.0.min(stride.saturating_sub(off_x));
    let height = frame.window_dimensions.1.min(rows.saturating_sub(off_y));

    let end = ((off_y + height) as usize * stride as usize) * 4;

    if width == 0 || height == 0 || cpu.frame_data.len() < end {
        return Err("The last recorded frame is incomplete.".into());
    }

    let full = RgbImage::from_fn(width, height, |x, y| {
        let idx = ((off_y + y) as usize * stride as usize + (off_x + x) as usize) * 4;
        let px = &cpu.frame_data[idx..idx + 3];

        match is_bgr {
            true => image::Rgb([px[2], px[1], px[0]]),
            false => image::Rgb([px[0], px[1], px[2]]),
        }
    });

    let size = scaled_size((width, height));

    let picture = match size == (width, height) {
        true => full,
        false => imageops::thumbnail(&full, size.0, size.1),
    };

    let mut jpeg = vec![];

    JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
        .encode(picture.as_raw(), size.0, size.1, ExtendedColorType::Rgb8)
        .map_err(|e| format!("Failed to create a picture of the recording: {e}"))?;

    Ok(Picture {
        jpeg,
        size,
        source_size: (width, height),
    })
}

fn scaled_size((width, height): (u32, u32)) -> (u32, u32) {
    let (w, h) = (width as f64, height as f64);

    let scale = (MAX_SIDE / w.max(h))
        .min((MAX_PIXELS / (w * h)).sqrt())
        .min(1.0);

    (((w * scale) as u32).max(1), ((h * scale) as u32).max(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::global_application_state::FrameLayout;
    use std::sync::Arc;

    #[test]
    fn large_frames_are_scaled_down() {
        assert_eq!(scaled_size((3840, 2160)), (1280, 720));
        assert_eq!(scaled_size((800, 600)), (800, 600));

        let (w, h) = scaled_size((4000, 4000));
        assert!(w == h && (w * h) as f64 <= MAX_PIXELS);
    }

    #[test]
    fn picture_skips_offsets_and_padding_and_swaps_bgr() {
        // 100x80 recording padded to 128x80. The window is 64x48 at (10, 20), and it's red.
        let mut data = vec![0u8; 128 * 80 * 4];

        for y in 20..20 + 48 {
            for x in 10..10 + 64 {
                data[(y * 128 + x) * 4 + 2] = 255;
            }
        }

        let cpu = CpuFrame {
            frame_data: data,
            layout: FrameLayout {
                width: 128,
                height: 80,
                bytes_per_pixel: 4,
            },
            scan_time: SystemTime::now(),
        };

        let frame = LastReported {
            frame_data: Arc::new(FrameData::CpuData(cpu.clone())),
            window_dimensions: (64, 48),
            last_known_offsets: (10, 20),
        };

        let picture = encode(&cpu, &frame, true).unwrap();
        assert_eq!(picture.size, (64, 48));

        let decoded = image::load_from_memory(&picture.jpeg).unwrap().to_rgb8();

        for (x, y) in [(0, 0), (63, 0), (0, 47), (63, 47)] {
            let px = decoded.get_pixel(x, y);
            assert!(px[0] > 240 && px[1] < 15 && px[2] < 15, "{px:?}");
        }
    }

    #[test]
    fn coordinates_scale_to_the_source_and_back() {
        let picture = Picture {
            jpeg: vec![],
            size: (1280, 720),
            source_size: (3840, 2160),
        };

        let crop = picture.to_source((100.0, 50.0, 200.0, 100.0)).unwrap();

        assert_eq!(
            crop,
            Crop {
                x: 300,
                y: 150,
                width: 600,
                height: 300
            }
        );
        assert_eq!(picture.from_source(&crop), (100, 50, 200, 100));
    }
}
