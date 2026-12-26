//! Headless EGL reference for a single reduced composition target.
//! The final GLES pass models the source/destination geometry only. It never
//! submits a DRM framebuffer or establishes DPU support, quality or power use.

use niri_config::Config;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use smithay::backend::renderer::element::{Element, Kind};
use smithay::backend::renderer::{Bind as _, Color32F, ExportMem as _, Texture as _};
use smithay::output::Output;
use smithay::utils::{Point, Scale, Transform};

use super::Fixture;
use crate::render_helpers::texture::{TextureBuffer, TextureRenderElement};
use crate::render_helpers::{
    copy_framebuffer, create_texture, render_to_vec, RenderCtx, RenderTarget,
};
use crate::utils::output_size;

fn map_window(f: &mut Fixture, output: u8, rgb: [u32; 3]) {
    f.niri_focus_output(output);
    let client = f.add_client();
    let window = f.client(client).create_window();
    let surface = window.surface.clone();
    window.commit();
    f.double_roundtrip(client);
    let window = f.client(client).window(&surface);
    let buffer =
        window
            .spbm
            .create_u32_rgba_buffer(rgb[0], rgb[1], rgb[2], u32::MAX, &window.qh, ());
    window.surface.attach(Some(&buffer), 0, 0);
    window.set_size(240, 180);
    window.ack_last_and_commit();
    f.double_roundtrip(client);
    f.niri().layout.center_window(None);
    f.niri_complete_animations();
}

fn pixels(f: &mut Fixture, output: &Output, target: RenderTarget, reduced: bool) -> Vec<u8> {
    let s = f.niri_state();
    s.niri.update_render_elements(Some(output));
    s.backend
        .with_primary_renderer(|renderer| {
            let scene = s.niri.render_to_vec(
                RenderCtx {
                    renderer,
                    target,
                    xray: None,
                },
                output,
                false,
            );
            let native = output.current_mode().unwrap().size;
            let scale = output.current_scale().fractional_scale();
            let transform = output.current_transform();
            assert_eq!(transform, Transform::Normal);
            let size = if reduced { (1920, 1280).into() } else { native };
            let mut texture = create_texture(renderer, size, Fourcc::Abgr8888).unwrap();
            assert_eq!(
                (texture.width(), texture.height()),
                (size.w as u32, size.h as u32)
            );
            let mut tracker = OutputDamageTracker::new(size, scale, transform);
            {
                let mut fb = renderer.bind(&mut texture).unwrap();
                if !reduced {
                    tracker
                        .render_output(renderer, &mut fb, 0, &scene, Color32F::TRANSPARENT)
                        .unwrap();
                    let mapping = copy_framebuffer(renderer, &fb, Fourcc::Abgr8888).unwrap();
                    return renderer.map_texture(&mapping).unwrap().to_vec();
                }
                // Preserve the output scale seen by existing elements and their buffer sources.
                let half: Vec<_> = scene
                    .into_iter()
                    .map(|e| RescaleRenderElement::from_element(e, (0, 0).into(), 0.5))
                    .collect();
                tracker
                    .render_output(renderer, &mut fb, 0, &half, Color32F::TRANSPARENT)
                    .unwrap();
            }
            let source =
                TextureBuffer::from_texture(renderer, texture, scale / 2., transform, Vec::new());
            assert_eq!(source.logical_size(), output_size(output));
            let plane = TextureRenderElement::from_texture_buffer(
                source,
                (0., 0.),
                1.,
                None,
                None,
                Kind::Unspecified,
            );
            assert_eq!(plane.src().size, (1920., 1280.).into());
            assert_eq!(plane.geometry(Scale::from(scale)).size, native);
            render_to_vec(
                renderer,
                native,
                Scale::from(scale),
                transform,
                Fourcc::Abgr8888,
                [plane].into_iter(),
            )
            .unwrap()
        })
        .unwrap()
}

fn red_bounds(frame: &[u8]) -> [usize; 4] {
    assert_eq!(frame.len(), 3840 * 2560 * 4);
    let mut bounds = [3840, 2560, 0, 0];
    let mut count = 0;
    for (index, p) in frame.chunks_exact(4).enumerate() {
        if p[0] > 180 && p[1] < 80 && p[2] < 80 {
            let (x, y) = (index % 3840, index / 3840);
            bounds = [
                bounds[0].min(x),
                bounds[1].min(y),
                bounds[2].max(x),
                bounds[3].max(y),
            ];
            count += 1;
        }
    }
    assert!(
        count > 250_000,
        "expected a visible 600 × 450 window, got {count} red pixels"
    );
    bounds
}

#[test]
fn egl_half_target_preserves_layout_second_output_and_capture_policy() {
    let config = Config::parse_mem(
        r#"
        output "headless-1" { scale 2.5; }
        output "headless-2" { scale 1.25; }
        layout { gaps 0; border { off; }; focus-ring { off; }; shadow { off; }; }
        window-rule { open-floating true; block-out-from "screen-capture"; }
        hotkey-overlay { skip-at-startup; }
        animations { off; }
    "#,
    )
    .unwrap();
    let mut f = Fixture::with_config(config);
    f.niri_state().backend.headless().add_renderer().unwrap();
    f.add_output(1, (3840, 2560));
    f.add_output(2, (800, 600));
    map_window(&mut f, 2, [0, u32::MAX, 0]);
    map_window(&mut f, 1, [u32::MAX, 0, 0]);
    let panel = f.niri_output(1);
    let external = f.niri_output(2);
    let window = f.niri().layout.focus().unwrap().id();
    let hit = Point::from((768., 512.));
    let check_layout = |f: &mut Fixture| {
        assert_eq!(panel.current_mode().unwrap().size, (3840, 2560).into());
        assert_eq!(panel.current_scale().fractional_scale(), 2.5);
        assert_eq!(output_size(&panel), (1536., 1024.).into());
        assert_eq!(
            f.niri().layout.window_under(&panel, hit).unwrap().0.id(),
            window
        );
    };
    check_layout(&mut f);
    let other = pixels(&mut f, &external, RenderTarget::Output, false);
    assert!(other
        .chunks_exact(4)
        .any(|p| p[1] > 180 && p[0] < 80 && p[2] < 80));
    let original = red_bounds(&pixels(&mut f, &panel, RenderTarget::Output, false));
    let enlarged = red_bounds(&pixels(&mut f, &panel, RenderTarget::Output, true));
    for (a, b) in original.into_iter().zip(enlarged) {
        assert!(
            a.abs_diff(b) <= 2,
            "native {original:?}, enlarged {enlarged:?}"
        );
    }
    check_layout(&mut f);
    assert!(pixels(&mut f, &external, RenderTarget::Output, false) == other);
    // Capture must use its own filtered scene, never a copy of the display texture.
    let capture = pixels(&mut f, &panel, RenderTarget::ScreenCapture, false);
    assert_eq!(capture.len(), 3840 * 2560 * 4);
    assert!(!capture
        .chunks_exact(4)
        .any(|p| p[0] > 180 && p[1] < 80 && p[2] < 80));
    assert_eq!(
        red_bounds(&pixels(&mut f, &panel, RenderTarget::Output, false)),
        original
    );
}
