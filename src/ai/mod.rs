//! Lets a multimodal chat agent (ChatGPT, Claude, ...) choose the cropped area.
//!
//! 1. The user sends a message from the chat window (`gtk_user_interfaces::ai_ui`).
//! 2. The worker (`agent::run_agent`) sends the message with a picture of the entire
//!    recorded window to the selected provider, then repeats it on an interval.
//! 3. The GPU thread takes the returned crop on its next redraw
//!    (`window_cropping::if_ai_crop_apply`).

pub mod agent;
pub mod frame;
pub mod provider;
pub mod settings;

/// Crops smaller than this aren't useful, and very small textures are known to cause
/// issues while rendering (see `if_in_crop_complete_crop`).
const MIN_CROP_SIZE: f64 = 32.0;

/// A cropped area in pixels of the recorded window. (0, 0) is the top left of the window's
/// content, so the offsets reported with a frame are not included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// Builds a crop that is always inside of the bounds. Returns None if there's nothing usable.
    pub fn from_rect(
        (x, y, width, height): (f64, f64, f64, f64),
        (bounds_w, bounds_h): (u32, u32),
    ) -> Option<Crop> {
        if ![x, y, width, height].iter().all(|v| v.is_finite())
            || width <= 0.0
            || height <= 0.0
            || bounds_w == 0
            || bounds_h == 0
        {
            return None;
        }

        let (x, width) = fit_axis(x, width, bounds_w)?;
        let (y, height) = fit_axis(y, height, bounds_h)?;

        Some(Crop {
            x,
            y,
            width,
            height,
        })
    }

    pub fn clamp_to(&self, bounds: (u32, u32)) -> Option<Crop> {
        Crop::from_rect(
            (
                self.x as f64,
                self.y as f64,
                self.width as f64,
                self.height as f64,
            ),
            bounds,
        )
    }

    /// Intersection over union. 1.0 is the same area, 0.0 doesn't overlap.
    pub fn overlap(&self, other: &Crop) -> f64 {
        let w =
            (self.x + self.width).min(other.x + other.width) as f64 - self.x.max(other.x) as f64;
        let h =
            (self.y + self.height).min(other.y + other.height) as f64 - self.y.max(other.y) as f64;

        let shared = w.max(0.0) * h.max(0.0);
        let total = self.width as f64 * self.height as f64
            + other.width as f64 * other.height as f64
            - shared;

        if total <= 0.0 { 0.0 } else { shared / total }
    }
}

/// Clips one axis to the bounds, and grows it around its center if it's too small.
fn fit_axis(start: f64, length: f64, bound: u32) -> Option<(u32, u32)> {
    let bound = bound as f64;

    let mut low = start.max(0.0);
    let mut high = (start + length).min(bound);

    if high <= low {
        return None;
    }

    let min = MIN_CROP_SIZE.min(bound);

    if high - low < min {
        low = ((low + high) / 2.0 - min / 2.0).clamp(0.0, bound - min);
        high = low + min;
    }

    let low = low.round();
    let high = high.round();

    Some((low as u32, (high - low) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_is_clipped_to_bounds() {
        let crop = Crop::from_rect((-50.0, 900.0, 500.0, 400.0), (1920, 1080)).unwrap();

        assert_eq!(
            crop,
            Crop {
                x: 0,
                y: 900,
                width: 450,
                height: 180
            }
        );
    }

    #[test]
    fn small_crops_grow_and_stay_inside() {
        let crop = Crop::from_rect((1918.0, 0.0, 2.0, 2.0), (1920, 1080)).unwrap();

        assert_eq!((crop.width, crop.height), (32, 32));
        assert_eq!((crop.x, crop.y), (1920 - 32, 0));
    }

    #[test]
    fn unusable_crops_are_rejected() {
        let bounds = (1920, 1080);

        assert_eq!(Crop::from_rect((0.0, 0.0, 0.0, 10.0), bounds), None);
        assert_eq!(Crop::from_rect((2000.0, 0.0, 50.0, 50.0), bounds), None);
        assert_eq!(Crop::from_rect((f64::NAN, 0.0, 50.0, 50.0), bounds), None);
        assert_eq!(Crop::from_rect((0.0, 0.0, 50.0, 50.0), (0, 0)), None);
    }

    #[test]
    fn overlap_of_areas() {
        let a = Crop::from_rect((0.0, 0.0, 100.0, 100.0), (1000, 1000)).unwrap();
        let b = Crop::from_rect((50.0, 0.0, 100.0, 100.0), (1000, 1000)).unwrap();
        let c = Crop::from_rect((500.0, 500.0, 100.0, 100.0), (1000, 1000)).unwrap();

        assert_eq!(a.overlap(&a), 1.0);
        assert!((a.overlap(&b) - 1.0 / 3.0).abs() < 0.001);
        assert_eq!(a.overlap(&c), 0.0);
    }
}
