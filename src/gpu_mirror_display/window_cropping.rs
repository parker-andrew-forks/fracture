use super::defaults::{CROP_COLOR, SELECTION_WINDOW_OFFSETS};
use crate::{
    ai::{self, Crop},
    global_application_state::LastReported,
    gpu_mirror_display::state::Application,
    ui_state::{
        ScaleDecision, TitleBarDisplay, UiState, VideoAspect, VideoLocation, WindowBackground,
        WindowBehaviour,
    },
};
use std::sync::Arc;
use winit::dpi::PhysicalSize;

pub fn start_crop_selection(app: &mut Application) {
    // Otherwise the agent would replace the area that the user is about to select.
    ai::agent::stop("Stopped because a crop was selected manually.");

    app.systems.window.set_maximized(false);
    app.systems.window.set_minimized(false);

    app.app_state.intricate_todo_refactor.crop_button_pressed = true;
    app.app_state.intricate_todo_refactor.new_settings = true;

    let active_idx = app.configuration.active.active_profile;
    app.configuration.saved = app.configuration.active.clone().lossy_into_set_ui().into();

    app.configuration.active = UiState {
        display_title: TitleBarDisplay::TitleBarVisible,
        aspect_ratio: VideoAspect::MaintainAspectRatio(
            ScaleDecision::DontScale,
            WindowBehaviour::SizeSetByUser(VideoLocation::Center),
        ),
        frame_transparency: 100.0,
        need_rebuild: true,
        updated: true,

        green_screen: crate::ui_state::GreenScreen::None,
        postprocessor: Default::default(),
        background: WindowBackground::Color(CROP_COLOR.0, CROP_COLOR.1, CROP_COLOR.2, CROP_COLOR.3),
        ..Default::default()
    };

    app.configuration.active.active_profile = active_idx;

    app.external
        .channels
        .gpu_sender_request
        .send(app.configuration.active.clone())
        .unwrap();

    let _ = app.external.settings_ui.gtk_shutdown_signal_checked(&app);

    app.app_state.cropped = Some(CroppedArea {
        relative_to_window_position: InitialAbsoluteWindowPosition { x: 0, y: 0 },
        size: Size {
            width: app.app_state.last_iteration.last_frame_size.0,
            height: app.app_state.last_iteration.last_frame_size.1,
        },
        relative_to_frame_position: InitialAbsoluteFramePosition {
            x: app.app_state.last_iteration.last_reported_offsets.0,
            y: app.app_state.last_iteration.last_reported_offsets.1,
        },
    });

    app.systems
        .window
        .request_inner_size(PhysicalSize {
            width: app.app_state.cropped.as_ref().unwrap().size.width + SELECTION_WINDOW_OFFSETS.0,
            height: app.app_state.cropped.as_ref().unwrap().size.height
                + SELECTION_WINDOW_OFFSETS.1,
        })
        .unwrap();
}

pub fn if_crop_button_is_active(
    app: &mut Application,
    crop_button_press: &bool,
    frame: &Arc<LastReported>,
) {
    let cropped_button_press: bool = *crop_button_press;

    if cropped_button_press {
        if app.systems.window.is_maximized() {
            app.systems.window.set_maximized(false);
        }

        let PhysicalSize { width, height } = app.systems.window.inner_size();
        let (f_w, f_h) = frame.window_dimensions;
        let (off_w, off_h) = SELECTION_WINDOW_OFFSETS;

        if f_w + off_w != width || f_h + off_h != height {
            app.app_state.cropped = Some(CroppedArea {
                relative_to_window_position: InitialAbsoluteWindowPosition { x: 0, y: 0 },
                size: Size {
                    width: frame.window_dimensions.0,
                    height: frame.window_dimensions.1,
                },
                relative_to_frame_position: InitialAbsoluteFramePosition {
                    x: app.app_state.last_iteration.last_reported_offsets.0,
                    y: app.app_state.last_iteration.last_reported_offsets.1,
                },
            });

            app.systems
                .window
                .request_inner_size(PhysicalSize {
                    width: f_w + off_w,
                    height: f_h + off_h,
                })
                .unwrap();
        }
    }
}

/// The window size after the last crop from the AI agent. The window can be limited by the size
/// of the monitor, so the original area is kept to avoid shrinking the window more on each crop.
pub struct AiWindowSize {
    area: f64,
    requested: PhysicalSize<u32>,
}

/// Uses the crop returned by the AI agent if there is a new one.
pub fn if_ai_crop_apply(app: &mut Application, frame: &LastReported) {
    let state = &app.app_state.intricate_todo_refactor;

    if state.crop_button_pressed || state.in_crop_selection {
        return;
    }

    let (off_x, off_y) = frame.last_known_offsets;

    let current = app.app_state.cropped.as_ref().and_then(|v| {
        Crop {
            x: v.relative_to_frame_position.x.saturating_sub(off_x),
            y: v.relative_to_frame_position.y.saturating_sub(off_y),
            width: v.size.width,
            height: v.size.height,
        }
        .clamp_to(frame.window_dimensions)
    });

    // The recorded window might have changed size since the picture was sent.
    let Some(crop) =
        ai::agent::exchange_crop(current).and_then(|v| v.clamp_to(frame.window_dimensions))
    else {
        return;
    };

    app.app_state.cropped = Some(CroppedArea {
        relative_to_window_position: InitialAbsoluteWindowPosition {
            x: crop.x,
            y: crop.y,
        },
        relative_to_frame_position: InitialAbsoluteFramePosition {
            x: crop.x + off_x,
            y: crop.y + off_y,
        },
        size: Size {
            width: crop.width,
            height: crop.height,
        },
    });

    // The window is always shrunk to fit the aspect ratio of the crop, so alternating between wide
    // and tall crops would make it smaller each time. Keeping the same area prevents that.
    if let VideoAspect::MaintainAspectRatio(
        ScaleDecision::Scale,
        WindowBehaviour::SizeMatchesMirrorAspect,
    ) = &app.configuration.active.aspect_ratio
    {
        if app.systems.window.is_maximized() {
            return;
        }

        let size = app.systems.window.inner_size();

        let area = match &app.app_state.ai_window_size {
            Some(v)
                if v.requested.width.abs_diff(size.width) <= 2
                    && v.requested.height.abs_diff(size.height) <= 2 =>
            {
                v.area
            }
            // The user changed the size
            _ => size.width as f64 * size.height as f64,
        };

        let monitor = app
            .systems
            .window
            .current_monitor()
            .map(|v| v.size())
            .filter(|v| v.width > 0 && v.height > 0)
            // Leaves room for panels, otherwise the buttons at the bottom can be off screen.
            .map(|v| PhysicalSize::new(v.width * 9 / 10, v.height * 9 / 10));

        let requested = size_with_same_area(area, (crop.width, crop.height), monitor);

        let _ = app.systems.window.request_inner_size(requested);

        app.app_state.ai_window_size = Some(AiWindowSize { area, requested });
    }
}

fn size_with_same_area(
    area: f64,
    (width, height): (u32, u32),
    max: Option<PhysicalSize<u32>>,
) -> PhysicalSize<u32> {
    let (width, height) = (width as f64, height as f64);

    let mut scale = (area / (width * height)).sqrt();

    if let Some(max) = max {
        scale = scale
            .min(max.width as f64 / width)
            .min(max.height as f64 / height);
    }

    PhysicalSize {
        width: ((width * scale).round() as u32).max(1),
        height: ((height * scale).round() as u32).max(1),
    }
}

#[derive(Debug, PartialEq)]
pub enum CropEndTriggeredFrom {
    MouseUp,
    EnterPress,
}

#[derive(Clone, Debug)]
pub struct InitialAbsoluteWindowPosition {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug)]
pub struct InitialAbsoluteFramePosition {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Debug)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug)]
pub struct CroppedArea {
    /// The x and y values are from mouse clicks on the window that is created
    /// by the application. This window size changes over time.
    pub relative_to_window_position: InitialAbsoluteWindowPosition,
    pub relative_to_frame_position: InitialAbsoluteFramePosition,
    /// A cro
    pub size: Size,
}

pub fn if_in_crop_complete_crop(app: &mut Application, from: CropEndTriggeredFrom) {
    let PhysicalSize { width, height } = app.systems.window.inner_size();

    if app.app_state.intricate_todo_refactor.in_crop_selection
        || app.app_state.intricate_todo_refactor.crop_button_pressed
            && (from == CropEndTriggeredFrom::EnterPress)
    {
        let (min_x, max_x) = {
            match from {
                CropEndTriggeredFrom::MouseUp => (
                    app.app_state
                        .last_iteration
                        .last_known_mouse_position
                        .0
                        .min(app.user_interaction.mouse_select_start.0),
                    app.app_state
                        .last_iteration
                        .last_known_mouse_position
                        .0
                        .max(app.user_interaction.mouse_select_start.0),
                ),
                CropEndTriggeredFrom::EnterPress => (0, width),
            }
        };

        let (min_y, max_y) = {
            match from {
                CropEndTriggeredFrom::MouseUp => (
                    app.app_state
                        .last_iteration
                        .last_known_mouse_position
                        .1
                        .min(app.user_interaction.mouse_select_start.1),
                    app.app_state
                        .last_iteration
                        .last_known_mouse_position
                        .1
                        .max(app.user_interaction.mouse_select_start.1),
                ),
                CropEndTriggeredFrom::EnterPress => (0, height),
            }
        };

        let min_x: i32 = (min_x as i32 - ((SELECTION_WINDOW_OFFSETS.0 / 2) as i32)).max(0);
        let min_y: i32 = (min_y as i32 - ((SELECTION_WINDOW_OFFSETS.1 / 2) as i32)).max(0);

        let max_x: i32 = (max_x as i32 - ((SELECTION_WINDOW_OFFSETS.0 / 2) as i32)).max(0);
        let max_y: i32 = (max_y as i32 - ((SELECTION_WINDOW_OFFSETS.1 / 2) as i32)).max(0);

        let pos = (min_x as u32, min_y as u32);

        let window_position = InitialAbsoluteWindowPosition { x: pos.0, y: pos.1 };

        app.app_state.cropped = Some(CroppedArea {
            relative_to_frame_position: InitialAbsoluteFramePosition {
                x: window_position.x + app.app_state.last_iteration.last_reported_offsets.0,
                y: window_position.y + app.app_state.last_iteration.last_reported_offsets.1,
            },
            relative_to_window_position: window_position,
            size: Size {
                width: ((max_x as i32 - min_x as i32) + 1 as i32)
                    .min(app.app_state.last_iteration.last_frame_size.0 as i32 - pos.0 as i32)
                    .max(0) as u32,
                height: ((max_y as i32 - min_y as i32) + 1 as i32)
                    .min(app.app_state.last_iteration.last_frame_size.1 as i32 - pos.1 as i32)
                    .max(0) as u32,
            },
        });

        if app.app_state.cropped.as_ref().unwrap().size.width <= 5
            || app.app_state.cropped.as_ref().unwrap().size.height <= 5
        {
            // This is kinda a hack to force small selections and entirely offscreen selections to fullscreen. I'm doubtful it will always work,
            // and it seems very likely to crash. I think the section of code that crops and repositions the frame
            // has an off by 1 error that will core dump on very small selections (like 1-5 pixels). There's likely still
            // other unfound crashes with resizing because of it, but the desired behaviour is for very small
            // crops (and entirely offscreen crops) to snap to the entire window size.
            //
            // I'm not fixing it at this time because I want to focus on more important issues before spending time trying to determine
            // what is wrong with it. If this is commented out, (The if statement is removed, and the else is left to be called always)
            // then a 1 pixel selection is made, the crash will happen.
            if_in_crop_complete_crop(app, CropEndTriggeredFrom::EnterPress);
        } else {
            let active_idx = app.configuration.active.active_profile;
            app.configuration.active = app.configuration.saved.clone().into();
            app.configuration.active.active_profile = active_idx;

            app.app_state.intricate_todo_refactor.new_settings = true;

            app.systems
                .window
                .request_inner_size(PhysicalSize {
                    width: app.app_state.cropped.as_ref().unwrap().size.width,
                    height: app.app_state.cropped.as_ref().unwrap().size.height,
                })
                .unwrap();

            app.external
                .channels
                .gpu_sender_request
                .send(app.configuration.active.clone())
                .unwrap();

            // This code isn't very good. When new profiles are loaded, they can have different filters
            // that aren't expected to change. It was originally expected all changes would be from the settings UI,
            // but with the addition of profiles, changes to the config can happen from the main application UI.
            //
            // This forces a reload of the settings by pretending the application was updated from the settings UI.
            app.external
                .channels
                .new_settings_receiver
                .1
                .send(app.configuration.active.clone())
                .unwrap();
        }

        app.app_state.intricate_todo_refactor.in_crop_selection = false;
        app.app_state.intricate_todo_refactor.crop_button_pressed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_keeps_its_area() {
        let size = size_with_same_area(640.0 * 360.0, (1080, 1920), None);
        assert_eq!((size.width, size.height), (360, 640));

        let monitor = Some(PhysicalSize::new(1920, 1080));
        let size = size_with_same_area(1920.0 * 1080.0, (1080, 1920), monitor);
        assert_eq!((size.width, size.height), (608, 1080));
    }
}
