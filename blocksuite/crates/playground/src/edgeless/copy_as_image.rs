//! Edgeless `More -> Copy as image` GPU scene readback export matching `0.27.5` `copy-as-image.ts`.

use std::collections::BTreeSet;

use blocksuite_playground_doc::read::{BlockContent, PageSnapshot, SurfaceElementKind};
use ui::{AnyElement, Context, Window, div, prelude::*};

use crate::PlaygroundView;

use super::{
    EdgelessCanvasState, EdgelessRenderInput, PreparedEdgelessScene, build_edgeless_layer_prepared,
    collect_frame_children, find_surface_element,
};

#[cfg(not(target_family = "wasm"))]
use {
    std::io::Cursor,
    ui::{
        App, ClipboardEntry, ClipboardItem, Entity, Image, ImageFormat, Pixels, Point, Size, point,
        px,
    },
};

#[cfg(not(target_family = "wasm"))]
use super::{EdgelessCamera, WorldRect, rotated_bounds};

#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
const WEB_UNAVAILABLE_TOAST: &str =
    "The 'Copy as image' feature is only available on our desktop app";

#[cfg(not(target_family = "wasm"))]
const COPY_AS_IMAGE_MARGIN_WORLD: f32 = 20.0;
#[cfg(not(target_family = "wasm"))]
const FRAME_CAPTURE_INSET_PX: f32 = -2.0;
#[cfg(not(target_family = "wasm"))]
const COPY_SUCCESS_TOAST: &str = "Image copied";
#[cfg(not(target_family = "wasm"))]
const COPY_FAILED_TOAST: &str = "Image copy failed";

#[cfg(not(target_family = "wasm"))]
struct CopyAsImagePlan {
    keep_ids: BTreeSet<String>,
    crop_bound: WorldRect,
    capture_camera: EdgelessCamera,
    is_frame_selected: bool,
    vp_origin: Point<Pixels>,
    vp_size: Size<Pixels>,
}

/// Resolve Mindmap single-node selection promotion and recursively collect all container
/// descendants (`affine:frame`, `Group`, `Mindmap`) matching `0.27.5` `withDescendantElements`.
fn resolve_target_and_descendants(
    snapshot: &PageSnapshot,
    selection: &BTreeSet<String>,
) -> (Vec<String>, BTreeSet<String>) {
    let mut target_roots: Vec<String> = selection.iter().cloned().collect();
    if target_roots.len() == 1
        && let Some(single_id) = target_roots.first()
        && let Some(mindmap_id) = find_enclosing_mindmap_id(snapshot, single_id)
    {
        target_roots = vec![mindmap_id];
    }

    let mut keep_ids = BTreeSet::new();
    let mut stack = target_roots.clone();
    while let Some(id) = stack.pop() {
        if !keep_ids.insert(id.clone()) {
            continue;
        }
        if let Some(node) = snapshot.block(&id)
            && matches!(node.content, BlockContent::Frame { .. })
        {
            stack.extend(collect_frame_children(node));
            continue;
        }
        if let Some((_, el)) = find_surface_element(snapshot, &id) {
            match &el.kind {
                SurfaceElementKind::Group { children, .. } => {
                    stack.extend(children.iter().cloned());
                }
                SurfaceElementKind::Mindmap(mm) => {
                    stack.extend(mm.nodes.keys().cloned());
                }
                _ => {}
            }
        }
    }
    (target_roots, keep_ids)
}

fn find_enclosing_mindmap_id(snapshot: &PageSnapshot, node_id: &str) -> Option<String> {
    let root = snapshot.root.as_ref()?;
    for block in root.walk() {
        if let BlockContent::Surface { elements, .. } = &block.content {
            for el in elements {
                if let SurfaceElementKind::Mindmap(mm) = &el.kind
                    && mm.nodes.contains_key(node_id)
                {
                    return Some(el.id.clone());
                }
            }
        }
    }
    None
}

#[cfg(not(target_family = "wasm"))]
fn capture_margin_px(zoom: f32, is_frame_selected: bool) -> f32 {
    if is_frame_selected {
        FRAME_CAPTURE_INSET_PX
    } else {
        COPY_AS_IMAGE_MARGIN_WORLD * zoom
    }
}

#[cfg(not(target_family = "wasm"))]
fn screen_capture_rect(
    bound: WorldRect,
    camera: EdgelessCamera,
    vp_origin: Point<Pixels>,
    is_frame_selected: bool,
) -> (f32, f32, f32, f32) {
    let tl = camera.world_to_screen(point(px(bound.x), px(bound.y)), vp_origin);
    let br = camera.world_to_screen(point(px(bound.right()), px(bound.bottom())), vp_origin);
    let margin = capture_margin_px(camera.zoom, is_frame_selected);
    (
        f32::from(tl.x) - margin,
        f32::from(tl.y) - margin,
        f32::from(br.x) + margin,
        f32::from(br.y) + margin,
    )
}

#[cfg(not(target_family = "wasm"))]
fn resolve_capture_camera(
    current: EdgelessCamera,
    fit_bound: WorldRect,
    crop_bound: WorldRect,
    is_frame_selected: bool,
    vp_origin: Point<Pixels>,
    vp_size: Size<Pixels>,
) -> EdgelessCamera {
    let vp_l = f32::from(vp_origin.x);
    let vp_t = f32::from(vp_origin.y);
    let vp_w = f32::from(vp_size.width).max(1.0);
    let vp_h = f32::from(vp_size.height).max(1.0);
    let (l, t, r, b) = screen_capture_rect(crop_bound, current, vp_origin, is_frame_selected);
    let fits_viewport = l >= vp_l && t >= vp_t && r <= vp_l + vp_w && b <= vp_t + vp_h;
    if current.zoom >= 1.0 && fits_viewport {
        return current;
    }
    let padding = if is_frame_selected {
        0.0
    } else {
        2.0 * COPY_AS_IMAGE_MARGIN_WORLD
    };
    let fit_zoom = (vp_w / (fit_bound.w + padding).max(1.0))
        .min(vp_h / (fit_bound.h + padding).max(1.0))
        .min(1.0);
    let (cx_w, cy_w) = fit_bound.center();
    EdgelessCamera {
        pan_x: cx_w - (vp_w * 0.5) / fit_zoom,
        pan_y: cy_w - (vp_h * 0.5) / fit_zoom,
        zoom: fit_zoom,
    }
}

#[cfg(not(target_family = "wasm"))]
fn crop_device_rect(
    plan: &CopyAsImagePlan,
    scale_factor: f32,
    img_width: u32,
    img_height: u32,
) -> Option<(u32, u32, u32, u32)> {
    let (l, t, r, b) = screen_capture_rect(
        plan.crop_bound,
        plan.capture_camera,
        plan.vp_origin,
        plan.is_frame_selected,
    );
    let vp_l = f32::from(plan.vp_origin.x);
    let vp_t = f32::from(plan.vp_origin.y);
    let vp_r = vp_l + f32::from(plan.vp_size.width).max(0.0);
    let vp_b = vp_t + f32::from(plan.vp_size.height).max(0.0);
    let cl = l.max(vp_l);
    let ct = t.max(vp_t);
    let cr = r.min(vp_r);
    let cb = b.min(vp_b);
    if cr <= cl || cb <= ct {
        return None;
    }
    let scale = scale_factor.max(0.5);
    let x0 = (cl * scale).floor().clamp(0.0, img_width as f32) as u32;
    let y0 = (ct * scale).floor().clamp(0.0, img_height as f32) as u32;
    let x1 = (cr * scale).ceil().clamp(0.0, img_width as f32) as u32;
    let y1 = (cb * scale).ceil().clamp(0.0, img_height as f32) as u32;
    let w = x1.saturating_sub(x0);
    let h = y1.saturating_sub(y0);
    (w > 0 && h > 0).then_some((x0, y0, w, h))
}

/// Clean Edgeless-only viewport tree rendered during the single offscreen GPU readback frame.
pub(crate) fn render_edgeless_capture(
    state: &mut EdgelessCanvasState,
    prepared: PreparedEdgelessScene,
    input: &EdgelessRenderInput<'_>,
    window: &mut Window,
) -> AnyElement {
    let layer = build_edgeless_layer_prepared(
        state,
        prepared,
        input,
        window,
        Vec::new(),
        true,
        std::iter::empty(),
    );
    div()
        .relative()
        .flex_1()
        .w_full()
        .min_h_0()
        .overflow_hidden()
        .flex()
        .flex_col()
        .child(layer)
        .into_any_element()
}

impl PlaygroundView {
    /// Execute `More -> Copy as image` for the current Edgeless selection.
    pub(crate) fn edgeless_copy_as_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dismiss_edgeless_element_popovers();
        if self.edgeless.authoring.selection.is_empty() {
            cx.notify();
            return;
        }
        #[cfg(target_family = "wasm")]
        {
            let _ = window;
            let _ = resolve_target_and_descendants;
            self.show_timed_context_toast(WEB_UNAVAILABLE_TOAST, cx);
            cx.notify();
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let view = cx.entity();
            window.defer(cx, move |window, cx| {
                Self::finish_copy_as_image_readback(view, window, cx);
            });
            cx.notify();
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn build_copy_as_image_plan(&self, window: &Window) -> Option<CopyAsImagePlan> {
        let snapshot = self.snapshot.as_ref()?;
        if self.edgeless.authoring.selection.is_empty() {
            return None;
        }
        let (target_roots, keep_ids) =
            resolve_target_and_descendants(snapshot, &self.edgeless.authoring.selection);
        let is_frame_selected = target_roots.len() == 1
            && snapshot
                .block(&target_roots[0])
                .is_some_and(|node| matches!(node.content, BlockContent::Frame { .. }));

        let mut fit_bound = WorldRect::new(0.0, 0.0, 0.0, 0.0);
        let mut frame_rect = None;
        for item in self.edgeless.authoring.painted_items.iter() {
            if keep_ids.contains(&item.id) {
                let aabb = rotated_bounds(item.rect, item.rotate_deg);
                fit_bound = fit_bound.union(aabb);
                if is_frame_selected && item.id == target_roots[0] {
                    frame_rect = Some(item.rect);
                }
            }
        }
        let crop_bound = if is_frame_selected {
            frame_rect.unwrap_or(fit_bound)
        } else {
            fit_bound
        };
        if crop_bound.is_empty() || fit_bound.is_empty() {
            return None;
        }

        let (vp_origin, vp_size) = self.canvas_rect(window);
        let capture_camera = resolve_capture_camera(
            self.edgeless.camera,
            fit_bound,
            crop_bound,
            is_frame_selected,
            vp_origin,
            vp_size,
        );
        Some(CopyAsImagePlan {
            keep_ids,
            crop_bound,
            capture_camera,
            is_frame_selected,
            vp_origin,
            vp_size,
        })
    }

    #[cfg(not(target_family = "wasm"))]
    fn finish_copy_as_image_readback(view: Entity<Self>, window: &mut Window, cx: &mut App) {
        let setup = view.update(cx, |this, _cx| {
            let plan = this.build_copy_as_image_plan(window)?;
            let saved_camera = this.edgeless.camera;
            let saved_camera_initialized = this.edgeless.camera_initialized;
            let saved_transition = this.edgeless_camera_transition.take();
            let saved_pan_fling = this.edgeless_pan_fling.take();
            this.edgeless.camera = plan.capture_camera;
            this.edgeless.camera_initialized = true;
            this.edgeless.capture_keep_ids = Some(plan.keep_ids.clone());
            Some((
                plan,
                saved_camera,
                saved_camera_initialized,
                saved_transition,
                saved_pan_fling,
            ))
        });
        let Some((plan, saved_camera, saved_camera_initialized, saved_transition, saved_pan_fling)) =
            setup
        else {
            return;
        };

        window.refresh();
        let capture_clear = window.draw(cx);
        let rendered = window.render_to_image();
        capture_clear.clear(cx);

        let scale_factor = window.scale_factor();
        let encoded = rendered.and_then(|img| {
            let (x, y, w, h) = crop_device_rect(&plan, scale_factor, img.width(), img.height())
                .ok_or_else(|| anyhow::anyhow!("capture bounds outside viewport"))?;
            let cropped = image::imageops::crop_imm(&img, x, y, w, h).to_image();
            let mut png_bytes = Vec::new();
            cropped.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)?;
            Ok(png_bytes)
        });

        view.update(cx, |this, cx| {
            this.edgeless.camera = saved_camera;
            this.edgeless.camera_initialized = saved_camera_initialized;
            this.edgeless_camera_transition = saved_transition;
            this.edgeless_pan_fling = saved_pan_fling;
            this.edgeless.capture_keep_ids = None;
            match encoded {
                Ok(png_bytes) => {
                    cx.write_to_clipboard(ClipboardItem {
                        entries: vec![ClipboardEntry::Image(Image::from_bytes(
                            ImageFormat::Png,
                            png_bytes,
                        ))],
                    });
                    this.show_timed_context_toast(COPY_SUCCESS_TOAST, cx);
                }
                Err(_) => {
                    this.show_timed_context_toast(COPY_FAILED_TOAST, cx);
                }
            }
            cx.notify();
        });

        window.refresh();
        let restore_clear = window.draw(cx);
        restore_clear.clear(cx);
    }
}

#[cfg(test)]
mod tests {
    #[cfg(not(target_family = "wasm"))]
    use blocksuite_playground_doc::schema::SurfaceElementSpec;
    #[cfg(not(target_family = "wasm"))]
    use ui::{ClipboardEntry, ImageFormat};
    #[cfg(not(target_family = "wasm"))]
    use y_octo::{Any, SessionValue};

    use super::*;
    #[cfg(not(target_family = "wasm"))]
    use crate::edgeless::{
        EdgelessElementAction, ElementSubMenu,
        edgeless_canvas_media_tests::{click, frame},
        edgeless_toolbar_tests::{start_edgeless_toolbar_view, start_edgeless_toolbar_view_sized},
    };

    #[cfg(not(target_family = "wasm"))]
    fn read_clipboard_png(app: &ui::ApplicationHandle) -> (Vec<u8>, image::RgbaImage) {
        let item = app
            .update(|cx| cx.read_from_clipboard())
            .expect("clipboard should hold an image");
        assert_eq!(item.entries.len(), 1);
        let ClipboardEntry::Image(img) = &item.entries[0] else {
            panic!("expected image clipboard entry, got {:?}", item.entries);
        };
        assert_eq!(img.format, ImageFormat::Png);
        let decoded = image::load_from_memory_with_format(&img.bytes, image::ImageFormat::Png)
            .expect("clipboard bytes must decode as valid PNG")
            .to_rgba8();
        (img.bytes.clone(), decoded)
    }

    #[cfg(not(target_family = "wasm"))]
    fn count_red_pixels(img: &image::RgbaImage) -> usize {
        img.pixels()
            .filter(|p| p[0] > 200 && p[1] < 70 && p[2] < 70)
            .count()
    }

    #[cfg(not(target_family = "wasm"))]
    fn count_dark_ink_pixels(img: &image::RgbaImage) -> usize {
        img.pixels()
            .filter(|p| p[0] < 90 && p[1] < 90 && p[2] < 90)
            .count()
    }

    #[cfg(not(target_family = "wasm"))]
    fn add_colored_shape(
        app: &ui::ApplicationHandle,
        win: ui::WindowHandle<PlaygroundView>,
        id: &str,
        xywh: &str,
        color: &str,
        ts: u64,
    ) {
        app.update(|cx| {
            win.update(cx, |view, _, cx| {
                let commit = view
                    .page_mut()
                    .unwrap()
                    .structural_edit(ts, |page| {
                        page.add_surface_element(
                            "surf",
                            id,
                            "z9",
                            SurfaceElementSpec::Shape {
                                shape_type: "rect".into(),
                                xywh: xywh.into(),
                                seed: 99,
                                filled: true,
                                text: Some("UNSELECTED".into()),
                            },
                            ts,
                        )?;
                        page.set_surface_element_field(
                            "surf",
                            id,
                            "fillColor",
                            SessionValue::Any(Any::String(color.into())),
                            ts,
                        )?;
                        page.set_surface_element_field(
                            "surf",
                            id,
                            "strokeColor",
                            SessionValue::Any(Any::String(color.into())),
                            ts,
                        )?;
                        Ok(())
                    })
                    .unwrap()
                    .unwrap();
                view.did_edgeless_doc_commit(commit, cx);
            })
        })
        .unwrap();
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn copy_as_image_exports_gpu_rendered_text_and_excludes_grid_and_unselected_overlap() {
        let (platform, app, win, hw) = start_edgeless_toolbar_view();
        // Put a bright-red unselected shape directly overlapping `shape-a` (`[420,160,150,84]`).
        add_colored_shape(
            &app,
            win,
            "overlap-red",
            "[450,150,140,110]",
            "#ff0000",
            300,
        );

        // Select `shape-a` and open the `More` menu.
        app.update(|cx| {
            win.update(cx, |view, _, cx| {
                view.set_edgeless_camera(0.0, 0.0, 1.0, cx);
                view.edgeless_set_selection(["shape-a".into()], cx);
                view.apply_edgeless_element_action(
                    EdgelessElementAction::ToggleSubMenu(ElementSubMenu::More),
                    cx,
                );
            })
        })
        .unwrap();
        let menu_snap = frame(&app, win, &hw);
        let row = menu_snap
            .elements
            .get("chrome.edgeless_element_toolbar.more.copy_as_image")
            .expect("More menu must include Copy as image");
        assert_eq!(row.text.as_deref(), Some("Copy as image"));

        // Capture full canvas before clicking (contains dot-grid, red overlap, toolbar & More menu).
        let before_canvas = app
            .update(|cx| {
                win.update(cx, |_, window, _| window.render_to_image())
                    .unwrap()
            })
            .unwrap();
        assert!(
            count_red_pixels(&before_canvas) > 2000,
            "red unselected overlap must be visible on canvas before copy"
        );

        let camera_before = app
            .update(|cx| win.update(cx, |v, _, _| v.edgeless_camera()))
            .unwrap();

        // Click `Copy as image` in the More menu.
        click(
            &app,
            win,
            &hw,
            &platform,
            "chrome.edgeless_element_toolbar.more.copy_as_image",
        );

        let (_png_bytes, exported) = read_clipboard_png(&app);
        // `shape-a` is 150x84 with 20px margin on each side -> 190x124 at 1.0x zoom.
        assert!(
            (exported.width() as i32 - 190).abs() <= 2
                && (exported.height() as i32 - 124).abs() <= 2,
            "expected ~190x124 exported PNG, got {}x{}",
            exported.width(),
            exported.height()
        );
        // Overlapping unselected red shape is completely hidden.
        assert_eq!(
            count_red_pixels(&exported),
            0,
            "overlapping unselected element must not appear in exported PNG"
        );
        // Shape text ("Collect") is rendered by the real GPU pipeline.
        assert!(
            count_dark_ink_pixels(&exported) > 40,
            "exported shape PNG must contain real rendered text ink"
        );
        // Background dot-grid is hidden: outer 4px margin frame must be uniform background.
        let bg = *exported.get_pixel(0, 0);
        for x in 0..exported.width() {
            assert_eq!(
                *exported.get_pixel(x, 0),
                bg,
                "top edge must have no grid dots"
            );
            assert_eq!(
                *exported.get_pixel(x, exported.height() - 1),
                bg,
                "bottom edge must have no grid dots"
            );
        }

        // Camera, selection, and UI chrome are restored cleanly in the same frame.
        let (camera_after, selection_after, toast, more_open) = app
            .update(|cx| {
                win.update(cx, |v, _, _| {
                    (
                        v.edgeless_camera(),
                        v.edgeless_selection().clone(),
                        v.overlays().context_toast_message().map(str::to_string),
                        v.edgeless.authoring.open_sub_menu,
                    )
                })
            })
            .unwrap();
        assert_eq!(camera_after, camera_before);
        assert!(selection_after.contains("shape-a"));
        assert_eq!(toast.as_deref(), Some(COPY_SUCCESS_TOAST));
        assert_eq!(more_open, None);
        let restored_snap = frame(&app, win, &hw);
        assert!(
            restored_snap
                .elements
                .contains_key("chrome.edgeless_toolbar")
        );
        assert!(
            restored_snap
                .elements
                .contains_key("edgeless.selection_box")
        );

        if let Ok(dir) = std::env::var("COPY_AS_IMAGE_EVIDENCE_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            let _ = before_canvas.save(dir.join("01_before_more_menu_and_overlap.png"));
            let _ = exported.save(dir.join("02_after_shape_exported.png"));
        }
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn copy_as_image_handles_frame_inset_note_connector_and_zoom_fit_restore() {
        let (_platform, app, win, hw) = start_edgeless_toolbar_view();
        // Add an overlapping unselected red shape over `frame-outer` (`[390,90,700,260]`).
        add_colored_shape(
            &app,
            win,
            "frame-overlap-red",
            "[560,120,120,120]",
            "#ff0000",
            310,
        );

        // 1. Single Frame export: margin = -2.0 trims frame border and includes child shapes.
        app.update(|cx| {
            win.update(cx, |view, _, cx| {
                view.set_edgeless_camera(0.0, 0.0, 1.0, cx);
                view.edgeless_set_selection(["frame-outer".into()], cx);
            })
        })
        .unwrap();
        frame(&app, win, &hw);
        app.update(|cx| {
            win.update(cx, |view, window, cx| {
                view.edgeless_copy_as_image(window, cx);
            })
        })
        .unwrap();
        let (_, frame_img) = read_clipboard_png(&app);
        // `frame-outer` is 700x260, inset by -2px per side -> 696x256.
        assert!(
            (frame_img.width() as i32 - 696).abs() <= 2
                && (frame_img.height() as i32 - 256).abs() <= 2,
            "single frame export must apply -2px inset (~696x256), got {}x{}",
            frame_img.width(),
            frame_img.height()
        );
        assert_eq!(
            count_red_pixels(&frame_img),
            0,
            "unselected shape overlapping frame must be hidden"
        );
        assert!(
            count_dark_ink_pixels(&frame_img) > 120,
            "frame export must render child shapes and their labels"
        );

        // 2. Multi-select Note + Shape + Connector while zoomed out and panned off-center:
        //    camera temporarily fits to 1.0x, exports all text/strokes, and restores original camera.
        app.update(|cx| {
            win.update(cx, |view, _, cx| {
                view.set_edgeless_camera(-300.0, -250.0, 0.5, cx);
                view.edgeless_set_selection(
                    [
                        "note-main".into(),
                        "shape-a".into(),
                        "shape-b".into(),
                        "conn-1".into(),
                    ],
                    cx,
                );
            })
        })
        .unwrap();
        frame(&app, win, &hw);
        let zoomed_out_cam = app
            .update(|cx| win.update(cx, |v, _, _| v.edgeless_camera()))
            .unwrap();
        app.update(|cx| {
            win.update(cx, |view, window, cx| {
                view.edgeless_copy_as_image(window, cx);
            })
        })
        .unwrap();
        let (_, combo_img) = read_clipboard_png(&app);
        // Union of note-main `[60,120,280,190]` + shape-a/b + conn-1 is ~750x190 + 40px margins.
        assert!(
            combo_img.width() >= 760 && combo_img.height() >= 210,
            "zoomed-out multi-select must fit to 1.0x before readback, got {}x{}",
            combo_img.width(),
            combo_img.height()
        );
        assert_eq!(count_red_pixels(&combo_img), 0);
        assert!(
            count_dark_ink_pixels(&combo_img) > 250,
            "exported Note + Shape + Connector PNG must contain real rendered text ink"
        );
        let restored_cam = app
            .update(|cx| win.update(cx, |v, _, _| v.edgeless_camera()))
            .unwrap();
        assert_eq!(restored_cam, zoomed_out_cam);

        // 3. Mindmap single-node promotion collects the mindmap and all its node shapes.
        let keep = app
            .update(|cx| {
                win.update(cx, |v, _, _| {
                    let snap = v.page_snapshot().unwrap();
                    let sel = BTreeSet::from(["mm-c1".to_string()]);
                    resolve_target_and_descendants(snap, &sel)
                })
            })
            .unwrap();
        assert_eq!(keep.0, vec!["mm-1".to_string()]);
        for id in ["mm-1", "mm-root", "mm-c1", "mm-c2"] {
            assert!(keep.1.contains(id), "mindmap export must include {id}");
        }
        assert_eq!(
            WEB_UNAVAILABLE_TOAST,
            "The 'Copy as image' feature is only available on our desktop app"
        );

        if let Ok(dir) = std::env::var("COPY_AS_IMAGE_EVIDENCE_DIR") {
            let dir = std::path::PathBuf::from(dir);
            let _ = std::fs::create_dir_all(&dir);
            let _ = frame_img.save(dir.join("03_after_frame_exported.png"));
            let _ = combo_img.save(dir.join("04_after_note_shape_connector_exported.png"));
        }
    }
    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn copy_as_image_keeps_both_ends_of_wide_selections_and_restores_camera() {
        for (width, height, right_x, right_color, right_channel) in [
            (400, 480, 4800, "#ff0000", 0),
            (800, 600, 12000, "#0000ff", 2),
        ] {
            let (_, app, win, hw) = start_edgeless_toolbar_view_sized(width, height);
            add_colored_shape(&app, win, "left", "[0,120,180,100]", "#ff0000", 320);
            add_colored_shape(
                &app,
                win,
                "right",
                &format!("[{right_x},120,180,100]"),
                right_color,
                321,
            );
            let before = app
                .update(|cx| {
                    win.update(cx, |view, _, cx| {
                        view.set_edgeless_camera(-20.0, 50.0, 0.5, cx);
                        view.edgeless_set_selection(["left".into(), "right".into()], cx);
                        view.edgeless_camera()
                    })
                })
                .unwrap();
            frame(&app, win, &hw);
            app.update(|cx| {
                win.update(cx, |view, window, cx| {
                    view.edgeless_copy_as_image(window, cx);
                })
            })
            .unwrap();
            let (_, png) = read_clipboard_png(&app);
            if let Ok(dir) = std::env::var("COPY_AS_IMAGE_EVIDENCE_DIR") {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                png.save(dir.join(format!("wide_selection_{width}.png")))
                    .unwrap();
            }
            for (left, channel) in [(true, 0), (false, right_channel)] {
                assert!(
                    png.enumerate_pixels().any(|(x, _, p)| {
                        (x < png.width() / 2) == left
                            && p[channel] > 200
                            && (0..3).all(|other| other == channel || p[other] < 70)
                    }),
                    "viewport {width}x{height}, right x={right_x}, PNG {}x{} lacks color in the {} half",
                    png.width(),
                    png.height(),
                    if left { "left" } else { "right" },
                );
            }
            let after = app
                .update(|cx| win.update(cx, |view, _, _| view.edgeless_camera()))
                .unwrap();
            assert_eq!(after, before);
        }
    }
}
