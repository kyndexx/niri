use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::output::{Mode, PhysicalProperties, Subpixel};

use super::*;

fn output() -> Output {
    let output = Output::new(
        "DSI-1".into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: String::new(),
            model: String::new(),
            serial_number: String::new(),
        },
    );
    let mode = Mode {
        size: (3840, 2560).into(),
        refresh: 60_000,
    };
    output.change_current_state(Some(mode), None, None, None);
    output
}

fn element(buffer: &SolidColorBuffer, kind: Kind) -> SolidColorRenderElement {
    SolidColorRenderElement::from_buffer(buffer, (0, 0), 1., 1., kind)
}

#[test]
fn repeated_video_damage_renews_until_three_seconds_after_last_frame() {
    let output = output();
    for fps in [24, 30, 60] {
        let mut tracker = None;
        let mut activity = Activity::default();
        let mut video = SolidColorBuffer::new((1280, 720), [0., 0., 0., 1.]);
        for frame in 0..=fps * 4 {
            let now = Duration::from_millis(frame * 1000 / fps);
            video.set_color([(frame % 2) as f32, 0., 0., 1.]);
            let scene = [element(&video, Kind::ScanoutCandidate)];
            observe_scene(&mut tracker, &mut activity, &output, &scene, now);
            assert_eq!(activity.fast_until(now).is_some(), frame >= 2);
        }
        assert!(activity.fast_until(Duration::from_millis(6999)).is_some());
        assert!(activity.fast_until(Duration::from_secs(7)).is_none());
    }
}

#[test]
fn single_repaint_and_rebased_tracker_do_not_create_motion() {
    let output = output();
    let mut tracker = None;
    let mut activity = Activity::default();
    let mut background = SolidColorBuffer::new((3840, 2560), [0., 0., 0., 1.]);
    for ms in [0, 16, 32, 48, 64] {
        if ms == 16 {
            background.set_color([1., 0., 0., 1.]);
        }
        if ms == 48 {
            // A successful mode switch discards the comparison baseline.
            tracker = None;
            let mut mode = output.current_mode().unwrap();
            mode.refresh = 120_000;
            output.change_current_state(Some(mode), None, None, None);
        }
        if ms == 64 {
            background.set_color([0., 1., 0., 1.]);
        }
        let now = Duration::from_millis(ms);
        let scene = [element(&background, Kind::Unspecified)];
        observe_scene(&mut tracker, &mut activity, &output, &scene, now);
        assert!(activity.fast_until(now).is_none());
    }
}

#[test]
fn cursor_and_small_animations_do_not_boost_a_static_desktop() {
    let output = output();
    let mut tracker = None;
    let mut activity = Activity::default();
    let background = SolidColorBuffer::new((3840, 2560), [0., 0., 0., 1.]);
    // Deliberately exceed the area threshold so only the kind can exclude it.
    let mut cursor = SolidColorBuffer::new((640, 480), [0., 0., 0., 1.]);
    let mut clock = SolidColorBuffer::new((128, 48), [0., 0., 0., 1.]);
    for frame in 0..8 {
        let now = Duration::from_millis(frame * 16);
        let color = [(frame % 2) as f32, 0., 0., 1.];
        cursor.set_color(color);
        clock.set_color(color);
        let scene = [
            element(&cursor, Kind::Cursor),
            element(&clock, Kind::Unspecified),
            element(&background, Kind::Unspecified),
        ];
        observe_scene(&mut tracker, &mut activity, &output, &scene, now);
        assert!(activity.fast_until(now).is_none());
    }
}
