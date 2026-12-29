//
// lyrics_effects.rs
// Apple Music inspired GPU-accelerated visual widgets for the lyrics & now-playing page:
// 1. FluidAmbientBackground: dynamic cover-palette silk mesh gradient with smooth color morphing
// 2. CoverGlowBackdrop: soft colored ambient diffusion glow behind the large album cover
// 3. LyricsFadeBin: hardware alpha-masked top/bottom fade container for lyrics & comments
// 4. InterludeDotsWidget: Apple Music style 3-dot progressive breathing interlude indicator
//

use adw::subclass::prelude::BinImpl;
use gtk::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*, *};
use std::{
    cell::{Cell, RefCell},
    f32::consts::TAU,
    time::Instant,
};

use crate::utils::AmbientPalette;

fn lerp_f32(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_rgb(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        lerp_f32(a[0], b[0], t),
        lerp_f32(a[1], b[1], t),
        lerp_f32(a[2], b[2], t),
    ]
}

fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

fn rgba(rgb: [f32; 3], alpha: f32) -> gdk::RGBA {
    gdk::RGBA::new(
        rgb[0].clamp(0.0, 1.0),
        rgb[1].clamp(0.0, 1.0),
        rgb[2].clamp(0.0, 1.0),
        alpha.clamp(0.0, 1.0),
    )
}

fn radial_blob_stops(rgb: [f32; 3], peak_alpha: f32) -> [gsk::ColorStop; 4] {
    [
        gsk::ColorStop::new(0.0, rgba(rgb, peak_alpha)),
        gsk::ColorStop::new(0.38, rgba(rgb, peak_alpha * 0.66)),
        gsk::ColorStop::new(0.72, rgba(rgb, peak_alpha * 0.22)),
        gsk::ColorStop::new(1.0, rgba(rgb, 0.0)),
    ]
}

// ============================================================================
// 1. FluidAmbientBackground
// ============================================================================

mod imp_fluid {
    use super::*;

    pub struct FluidAmbientBackground {
        pub from_palette: Cell<AmbientPalette>,
        pub to_palette: Cell<AmbientPalette>,
        pub morph_started: Cell<Option<Instant>>,
        pub prev_texture: RefCell<Option<gdk::Texture>>,
        pub curr_texture: RefCell<Option<gdk::Texture>>,
        pub intensity: Cell<f64>,
        pub playing: Cell<bool>,
        pub phase: Cell<f64>,
        pub last_tick: Cell<Option<Instant>>,
        pub last_draw: Cell<Option<Instant>>,
        pub tick_id: RefCell<Option<TickCallbackId>>,
    }

    impl Default for FluidAmbientBackground {
        fn default() -> Self {
            let def = AmbientPalette::default();
            Self {
                from_palette: Cell::new(def),
                to_palette: Cell::new(def),
                morph_started: Cell::new(None),
                prev_texture: RefCell::new(None),
                curr_texture: RefCell::new(None),
                intensity: Cell::new(0.38),
                playing: Cell::new(false),
                phase: Cell::new(0.4),
                last_tick: Cell::new(None),
                last_draw: Cell::new(None),
                tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FluidAmbientBackground {
        const NAME: &'static str = "FluidAmbientBackground";
        type Type = super::FluidAmbientBackground;
        type ParentType = Widget;
    }

    impl ObjectImpl for FluidAmbientBackground {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_overflow(Overflow::Hidden);
        }

        fn dispose(&self) {
            self.obj().stop_tick();
        }
    }

    impl WidgetImpl for FluidAmbientBackground {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            self.obj().stop_tick();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            let rect = graphene::Rect::new(0.0, 0.0, w, h);
            // 无论全局是浅色还是深色模式，沉浸歌词页始终保持深邃暗色底布，避免低透明度下透出纯白窗口底色
            snapshot.append_color(&rgba([0.075, 0.078, 0.095], 1.0), &rect);

            let intensity = self.intensity.get().clamp(0.0, 1.0);
            if intensity <= 0.004 {
                return;
            }

            let morph_t = widget.current_morph_progress();
            let (blobs, _glow) = widget.interpolated_colors(morph_t);
            let phase = self.phase.get() as f32;

            // 轻微抬升中低透明度下的视觉质感，0 时彻底关闭
            let visual_opacity = intensity.powf(0.72).clamp(0.0, 1.0);
            snapshot.push_opacity(visual_opacity);

            // 1. 封面真实深暗色调打底（100% 取自 K-Means 真实封面色，零色偏）
            let deep_base = [
                blobs[2][0] * 0.68,
                blobs[2][1] * 0.68,
                blobs[2][2] * 0.68,
            ];
            snapshot.append_linear_gradient(
                &rect,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(w, h),
                &[
                    gsk::ColorStop::new(0.0, rgba(deep_base, 0.98)),
                    gsk::ColorStop::new(0.55, rgba(blobs[0], 0.86)),
                    gsk::ColorStop::new(1.0, rgba(deep_base, 0.98)),
                ],
            );

            // 2. Apple Music 光学柔光干涉流体：两层保色相高对比云团封面反向旋转 + SoftLight 混合
            //    亮区相遇涌现通透原色高光、暗区交错沉降深邃暗影，100% 忠于封面原色且流动感极强！
            let curr_tex = self.curr_texture.borrow().clone();
            let prev_tex = self.prev_texture.borrow().clone();
            let draw_drifting_cover = |snap: &Snapshot, tex: &gdk::Texture| {
                let diag = (w * w + h * h).sqrt();
                let side1 = diag * 1.28;
                let tex_rect1 = graphene::Rect::new(-side1 * 0.5, -side1 * 0.5, side1, side1);
                let side2 = diag * 1.46;
                let tex_rect2 = graphene::Rect::new(-side2 * 0.5, -side2 * 0.5, side2, side2);

                // GPU SoftLight 混合：先记录底层顺时针流动云团，再记录顶层逆时针镜像云团
                snap.push_blend(gsk::BlendMode::SoftLight);

                // 底层主旋转云团
                snap.save();
                snap.translate(&graphene::Point::new(
                    w * (0.50 + 0.14 * (phase * 0.55).sin()),
                    h * (0.50 + 0.12 * (phase * 0.44 + 0.6).cos()),
                ));
                snap.rotate(phase * 22.0);
                snap.append_texture(tex, &tex_rect1);
                snap.restore();

                snap.pop();

                // 顶层反向旋转 + 水平镜像云团（与底层产生真实液态光浪干涉！）
                snap.save();
                snap.translate(&graphene::Point::new(
                    w * (0.50 + 0.16 * (phase * 0.42 + 2.3).cos()),
                    h * (0.50 + 0.14 * (phase * 0.58 + 1.4).sin()),
                ));
                snap.rotate(-phase * 18.0 + 72.0);
                snap.scale(-1.0, 1.0);
                snap.push_opacity(0.88);
                snap.append_texture(tex, &tex_rect2);
                snap.pop();
                snap.restore();

                snap.pop();
            };

            if curr_tex.is_some() || prev_tex.is_some() {
                if morph_t < 0.999 && prev_tex.is_some() && curr_tex.is_some() {
                    snapshot.push_cross_fade(morph_t as f64);
                    if let Some(t) = prev_tex.as_ref() {
                        draw_drifting_cover(snapshot, t);
                    }
                    snapshot.pop();
                    if let Some(t) = curr_tex.as_ref() {
                        draw_drifting_cover(snapshot, t);
                    }
                    snapshot.pop();
                } else if let Some(t) = curr_tex.as_ref().or(prev_tex.as_ref()) {
                    draw_drifting_cover(snapshot, t);
                }
            }

            // 3. 叠加同色相明暗呼吸光团（纯原色亮峰 + 原色暗谷），进一步强化液态起伏层次
            let max_dim = w.max(h);
            let accent_blobs: [([f32; 3], f32, f32, f32, f32, f32); 3] = [
                (
                    blobs[3],
                    0.30 + 0.30 * (phase * 0.68).sin(),
                    0.28 + 0.24 * (phase * 0.50 + 0.9).cos(),
                    max_dim * 0.44,
                    max_dim * 0.38,
                    0.46,
                ),
                (
                    deep_base,
                    0.56 + 0.28 * (phase * 0.52 + 1.8).sin(),
                    0.58 + 0.26 * (phase * 0.60 + 3.0).cos(),
                    max_dim * 0.42,
                    max_dim * 0.38,
                    0.52,
                ),
                (
                    blobs[1],
                    0.72 + 0.26 * (phase * 0.56 + 2.6).cos(),
                    0.66 + 0.22 * (phase * 0.47 + 0.4).sin(),
                    max_dim * 0.46,
                    max_dim * 0.40,
                    0.38,
                ),
            ];

            for (color, cx, cy, rx, ry, peak) in accent_blobs {
                let stops = radial_blob_stops(color, peak);
                snapshot.append_radial_gradient(
                    &rect,
                    &graphene::Point::new(cx * w, cy * h),
                    rx,
                    ry,
                    0.0,
                    1.0,
                    &stops,
                );
            }

            // 4. 自适应压暗保护：暗封面几乎不动，高饱和亮红/纯白封面自动温和压沉 15%~34%，
            //    确保纯白歌词、呼吸三点与顶底栏在任意封面下都清晰高级、不刺眼。
            let avg_luma = (0..3)
                .map(|i| {
                    let c = blobs[i];
                    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
                })
                .sum::<f32>()
                / 3.0;
            let avg_chroma = (0..3)
                .map(|i| {
                    let c = blobs[i];
                    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
                })
                .sum::<f32>()
                / 3.0;
            let luma_boost = ((avg_luma - 0.22).max(0.0) * 0.56).min(0.28);
            let chroma_boost = ((avg_chroma - 0.36).max(0.0) * 0.32).min(0.14);
            let dim_alpha = (0.06 + luma_boost + chroma_boost).clamp(0.06, 0.40);
            snapshot.append_linear_gradient(
                &rect,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(0.0, h),
                &[
                    gsk::ColorStop::new(0.0, rgba([0.04, 0.04, 0.06], (dim_alpha * 1.18).min(0.46))),
                    gsk::ColorStop::new(0.24, rgba([0.04, 0.04, 0.06], dim_alpha * 0.88)),
                    gsk::ColorStop::new(0.76, rgba([0.04, 0.04, 0.06], dim_alpha * 0.92)),
                    gsk::ColorStop::new(1.0, rgba([0.04, 0.04, 0.06], (dim_alpha * 1.24).min(0.50))),
                ],
            );

            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct FluidAmbientBackground(ObjectSubclass<imp_fluid::FluidAmbientBackground>)
        @extends Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl FluidAmbientBackground {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_intensity(&self, opacity: f64) {
        let clamped = opacity.clamp(0.0, 1.0);
        if (self.imp().intensity.get() - clamped).abs() > 1e-4 {
            self.imp().intensity.set(clamped);
            self.queue_draw();
        }
    }

    pub fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.playing.get() == playing {
            return;
        }
        imp.playing.set(playing);
        imp.last_tick.set(None);
        self.sync_tick_state();
    }

    pub fn set_cover_visual(&self, palette: AmbientPalette, blurred: Option<gdk::Texture>) {
        let imp = self.imp();
        let current = self.current_palette_snapshot();
        imp.from_palette.set(current);
        imp.to_palette.set(palette);
        imp.morph_started.set(Some(Instant::now()));

        let prev = imp.curr_texture.borrow().clone();
        imp.prev_texture.replace(prev);
        imp.curr_texture.replace(blurred);

        self.queue_draw();
        self.sync_tick_state();
    }

    pub fn clear_cover_visual(&self) {
        let imp = self.imp();
        imp.prev_texture.replace(None);
        imp.curr_texture.replace(None);
        self.queue_draw();
    }

    fn current_morph_progress(&self) -> f32 {
        const MORPH_SECS: f32 = 0.85;
        let Some(started) = self.imp().morph_started.get() else {
            return 1.0;
        };
        let t = (started.elapsed().as_secs_f32() / MORPH_SECS).clamp(0.0, 1.0);
        ease_out_cubic(t)
    }

    fn interpolated_colors(&self, t: f32) -> ([[f32; 3]; 4], [f32; 3]) {
        let from = self.imp().from_palette.get();
        let to = self.imp().to_palette.get();
        let blobs = [
            lerp_rgb(from.blobs[0], to.blobs[0], t),
            lerp_rgb(from.blobs[1], to.blobs[1], t),
            lerp_rgb(from.blobs[2], to.blobs[2], t),
            lerp_rgb(from.blobs[3], to.blobs[3], t),
        ];
        let glow = lerp_rgb(from.glow, to.glow, t);
        (blobs, glow)
    }

    fn current_palette_snapshot(&self) -> AmbientPalette {
        let t = self.current_morph_progress();
        let (blobs, glow) = self.interpolated_colors(t);
        AmbientPalette { blobs, glow }
    }

    fn needs_animation(&self) -> bool {
        let imp = self.imp();
        if !self.is_mapped() || imp.intensity.get() <= 0.004 {
            return false;
        }
        let morphing = imp
            .morph_started
            .get()
            .is_some_and(|s| s.elapsed().as_secs_f32() < 0.88);
        imp.playing.get() || morphing
    }

    fn sync_tick_state(&self) {
        if self.needs_animation() {
            self.start_tick();
        } else {
            self.stop_tick();
        }
    }

    fn start_tick(&self) {
        let imp = self.imp();
        if imp.tick_id.borrow().is_some() {
            return;
        }
        imp.last_tick.set(Some(Instant::now()));
        imp.last_draw.set(None);
        let id = self.add_tick_callback(|widget, _| {
            let imp = widget.imp();
            let now = Instant::now();
            if let Some(prev) = imp.last_tick.replace(Some(now)) {
                let dt = now.duration_since(prev).as_secs_f64().min(0.1);
                if imp.playing.get() {
                    // 优雅但肉眼清晰可见的丝绸极光流速（约 10s 完成明显光斑迁徙）
                    let next_phase = (imp.phase.get() + dt * 0.62) % (TAU as f64 * 12.0);
                    imp.phase.set(next_phase);
                }
            }
            if let Some(started) = imp.morph_started.get() {
                if started.elapsed().as_secs_f32() >= 0.88 {
                    imp.morph_started.set(None);
                    imp.prev_texture.replace(None);
                }
            }
            // 30fps redraw throttle: buttery smooth for slow silk gradients while keeping GPU idle
            let should_draw = imp
                .last_draw
                .get()
                .is_none_or(|d| now.duration_since(d).as_millis() >= 32);
            if should_draw {
                imp.last_draw.set(Some(now));
                widget.queue_draw();
            }

            if widget.needs_animation() {
                glib::ControlFlow::Continue
            } else {
                imp.tick_id.borrow_mut().take();
                glib::ControlFlow::Break
            }
        });
        imp.tick_id.replace(Some(id));
    }

    fn stop_tick(&self) {
        if let Some(id) = self.imp().tick_id.borrow_mut().take() {
            id.remove();
        }
        self.imp().last_tick.set(None);
    }
}

impl Default for FluidAmbientBackground {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 2. CoverGlowBackdrop (Apple Music colored ambient drop-glow behind cover)
// ============================================================================

mod imp_glow {
    use super::*;

    pub struct CoverGlowBackdrop {
        pub from_color: Cell<[f32; 3]>,
        pub to_color: Cell<[f32; 3]>,
        pub morph_started: Cell<Option<Instant>>,
        pub playing: Cell<bool>,
        pub tick_id: RefCell<Option<TickCallbackId>>,
    }

    impl Default for CoverGlowBackdrop {
        fn default() -> Self {
            let def = AmbientPalette::default().glow;
            Self {
                from_color: Cell::new(def),
                to_color: Cell::new(def),
                morph_started: Cell::new(None),
                playing: Cell::new(true),
                tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverGlowBackdrop {
        const NAME: &'static str = "CoverGlowBackdrop";
        type Type = super::CoverGlowBackdrop;
        type ParentType = Widget;
    }

    impl ObjectImpl for CoverGlowBackdrop {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_can_target(false);
        }

        fn dispose(&self) {
            self.obj().stop_tick();
        }
    }

    impl WidgetImpl for CoverGlowBackdrop {
        fn unmap(&self) {
            self.obj().stop_tick();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            let rect = graphene::Rect::new(0.0, 0.0, w, h);
            let color = widget.current_color();
            let playing = self.playing.get();
            let scale = if playing { 1.0_f32 } else { 0.84_f32 };
            let peak = if playing { 0.78_f32 } else { 0.36_f32 };

            // Primary colored ambient diffusion glow centered slightly below cover
            let stops = radial_blob_stops(color, peak);
            snapshot.append_radial_gradient(
                &rect,
                &graphene::Point::new(w * 0.5, h * 0.53),
                w * 0.52 * scale,
                h * 0.50 * scale,
                0.0,
                1.0,
                &stops,
            );

            // Subtle dark grounding shadow right under the album edge for crisp 3D elevation
            let dark_stops = radial_blob_stops([0.0, 0.0, 0.0], if playing { 0.46 } else { 0.24 });
            snapshot.append_radial_gradient(
                &rect,
                &graphene::Point::new(w * 0.5, h * 0.56),
                w * 0.44 * scale,
                h * 0.42 * scale,
                0.0,
                1.0,
                &dark_stops,
            );
        }
    }
}

glib::wrapper! {
    pub struct CoverGlowBackdrop(ObjectSubclass<imp_glow::CoverGlowBackdrop>)
        @extends Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl CoverGlowBackdrop {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_color(&self, color: [f32; 3]) {
        let imp = self.imp();
        let current = self.current_color();
        imp.from_color.set(current);
        imp.to_color.set(color);
        imp.morph_started.set(Some(Instant::now()));
        self.queue_draw();
        self.start_morph_tick();
    }

    pub fn set_playing(&self, playing: bool) {
        if self.imp().playing.get() != playing {
            self.imp().playing.set(playing);
            self.queue_draw();
        }
    }

    fn current_color(&self) -> [f32; 3] {
        const MORPH_SECS: f32 = 0.65;
        let imp = self.imp();
        let t = imp
            .morph_started
            .get()
            .map(|s| ease_out_cubic((s.elapsed().as_secs_f32() / MORPH_SECS).clamp(0.0, 1.0)))
            .unwrap_or(1.0);
        lerp_rgb(imp.from_color.get(), imp.to_color.get(), t)
    }

    fn start_morph_tick(&self) {
        let imp = self.imp();
        if imp.tick_id.borrow().is_some() || !self.is_mapped() {
            return;
        }
        let id = self.add_tick_callback(|widget, _| {
            widget.queue_draw();
            let done = widget
                .imp()
                .morph_started
                .get()
                .is_none_or(|s| s.elapsed().as_secs_f32() >= 0.68);
            if done {
                widget.imp().morph_started.set(None);
                widget.imp().tick_id.borrow_mut().take();
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
        imp.tick_id.replace(Some(id));
    }

    fn stop_tick(&self) {
        if let Some(id) = self.imp().tick_id.borrow_mut().take() {
            id.remove();
        }
    }
}

impl Default for CoverGlowBackdrop {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 3. LyricsFadeBin (GPU Alpha Mask top/bottom seamless fade-out)
// ============================================================================

mod imp_fade {
    use super::*;

    #[derive(Default)]
    pub struct LyricsFadeBin;

    #[glib::object_subclass]
    impl ObjectSubclass for LyricsFadeBin {
        const NAME: &'static str = "LyricsFadeBin";
        type Type = super::LyricsFadeBin;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for LyricsFadeBin {}

    impl WidgetImpl for LyricsFadeBin {
        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 40.0 {
                self.parent_snapshot(snapshot);
                return;
            }

            let top_fade = (92.0_f32 / h).clamp(0.0, 0.28);
            let bottom_fade = (120.0_f32 / h).clamp(0.0, 0.32);
            let rect = graphene::Rect::new(0.0, 0.0, w, h);

            // GTK4 push_mask: first sub-tree is the alpha mask, second sub-tree is the source widget
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_linear_gradient(
                &rect,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(0.0, h),
                &[
                    gsk::ColorStop::new(0.0, gdk::RGBA::new(1.0, 1.0, 1.0, 0.0)),
                    gsk::ColorStop::new(top_fade * 0.55, gdk::RGBA::new(1.0, 1.0, 1.0, 0.45)),
                    gsk::ColorStop::new(top_fade, gdk::RGBA::new(1.0, 1.0, 1.0, 1.0)),
                    gsk::ColorStop::new(1.0 - bottom_fade, gdk::RGBA::new(1.0, 1.0, 1.0, 1.0)),
                    gsk::ColorStop::new(
                        1.0 - bottom_fade * 0.55,
                        gdk::RGBA::new(1.0, 1.0, 1.0, 0.45),
                    ),
                    gsk::ColorStop::new(1.0, gdk::RGBA::new(1.0, 1.0, 1.0, 0.0)),
                ],
            );
            snapshot.pop();
            self.parent_snapshot(snapshot);
            snapshot.pop();
        }
    }

    impl BinImpl for LyricsFadeBin {}
}

glib::wrapper! {
    pub struct LyricsFadeBin(ObjectSubclass<imp_fade::LyricsFadeBin>)
        @extends adw::Bin, Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl LyricsFadeBin {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for LyricsFadeBin {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 3b. BottomFadeBin (GPU Alpha Mask smooth top-to-bottom transparent dissolve)
// ============================================================================

mod imp_bottom_fade {
    use super::*;

    #[derive(Default)]
    pub struct BottomFadeBin;

    #[glib::object_subclass]
    impl ObjectSubclass for BottomFadeBin {
        const NAME: &'static str = "BottomFadeBin";
        type Type = super::BottomFadeBin;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for BottomFadeBin {}

    impl WidgetImpl for BottomFadeBin {
        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 1.0 {
                self.parent_snapshot(snapshot);
                return;
            }
            let rect = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.push_mask(gsk::MaskMode::Alpha);
            snapshot.append_linear_gradient(
                &rect,
                &graphene::Point::new(0.0, 0.0),
                &graphene::Point::new(0.0, h),
                &[
                    gsk::ColorStop::new(0.0, gdk::RGBA::new(1.0, 1.0, 1.0, 0.92)),
                    gsk::ColorStop::new(0.42, gdk::RGBA::new(1.0, 1.0, 1.0, 0.56)),
                    gsk::ColorStop::new(0.76, gdk::RGBA::new(1.0, 1.0, 1.0, 0.16)),
                    gsk::ColorStop::new(1.0, gdk::RGBA::new(1.0, 1.0, 1.0, 0.0)),
                ],
            );
            snapshot.pop();
            self.parent_snapshot(snapshot);
            snapshot.pop();
        }
    }

    impl BinImpl for BottomFadeBin {}
}

glib::wrapper! {
    pub struct BottomFadeBin(ObjectSubclass<imp_bottom_fade::BottomFadeBin>)
        @extends adw::Bin, Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl BottomFadeBin {
    pub fn new() -> Self {
        glib::Object::new()
    }
}

impl Default for BottomFadeBin {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 4. InterludeDotsWidget (Apple Music 3-dot progressive breathing indicator)
// ============================================================================

mod imp_dots {
    use super::*;

    pub struct InterludeDotsWidget {
        pub progress: Cell<f64>,
        pub duration_ms: Cell<u64>,
        pub updated_at: Cell<Option<Instant>>,
        pub active: Cell<bool>,
        pub playing: Cell<bool>,
        pub phase: Cell<f64>,
        pub last_tick: Cell<Option<Instant>>,
        pub tick_id: RefCell<Option<TickCallbackId>>,
    }

    impl Default for InterludeDotsWidget {
        fn default() -> Self {
            Self {
                progress: Cell::new(0.0),
                duration_ms: Cell::new(6000),
                updated_at: Cell::new(None),
                active: Cell::new(false),
                playing: Cell::new(false),
                phase: Cell::new(0.0),
                last_tick: Cell::new(None),
                tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for InterludeDotsWidget {
        const NAME: &'static str = "InterludeDotsWidget";
        type Type = super::InterludeDotsWidget;
        type ParentType = Widget;
    }

    impl ObjectImpl for InterludeDotsWidget {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_size_request(112, 44);
            obj.set_halign(Align::Start);
            obj.set_valign(Align::Center);
            obj.set_can_target(false);
        }

        fn dispose(&self) {
            self.obj().stop_tick();
        }
    }

    impl WidgetImpl for InterludeDotsWidget {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            self.obj().stop_tick();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 1.0 {
                return;
            }

            let base_fg = widget.color();
            let prog = widget.smooth_progress();
            let phase = self.phase.get() as f32;

            // Gentle overall scale-down fade in the final 10% right before vocals resume
            let outro = if prog > 0.90 {
                ((1.0 - prog) / 0.10).clamp(0.0, 1.0)
            } else {
                1.0
            };

            let spacing = 26.0_f32;
            let base_radius = 6.2_f32;
            let cx0 = 18.0_f32;
            let cy0 = h * 0.5;

            for i in 0..3 {
                let seg_start = i as f32 / 3.0;
                let seg_end = (i as f32 + 1.0) / 3.0;
                let local = ((prog - seg_start) / (seg_end - seg_start)).clamp(0.0, 1.0);
                let wave = (phase * 2.8 - i as f32 * 0.90).sin();

                // Progressive illumination + gentle breathing scale/float
                let alpha = (0.24 + local * 0.74 + wave * 0.06 * (0.35 + local * 0.65))
                    .clamp(0.18, 1.0)
                    * outro;
                let scale = (0.80 + local * 0.34 + wave * 0.09 * (0.4 + local * 0.6))
                    * (0.72 + 0.28 * outro);
                let radius = base_radius * scale;
                let x = cx0 + i as f32 * spacing;
                let y = cy0 + wave * 2.4;

                // Soft glow halo around active dot
                if local > 0.08 {
                    let halo_r = radius * 2.2;
                    let halo_rect =
                        graphene::Rect::new(x - halo_r, y - halo_r, halo_r * 2.0, halo_r * 2.0);
                    let halo_stops = [
                        gsk::ColorStop::new(
                            0.0,
                            gdk::RGBA::new(
                                base_fg.red(),
                                base_fg.green(),
                                base_fg.blue(),
                                0.32 * local * outro,
                            ),
                        ),
                        gsk::ColorStop::new(
                            1.0,
                            gdk::RGBA::new(base_fg.red(), base_fg.green(), base_fg.blue(), 0.0),
                        ),
                    ];
                    snapshot.append_radial_gradient(
                        &halo_rect,
                        &graphene::Point::new(x, y),
                        halo_r,
                        halo_r,
                        0.0,
                        1.0,
                        &halo_stops,
                    );
                }

                let dot_rect = graphene::Rect::new(x - radius, y - radius, radius * 2.0, radius * 2.0);
                let rounded = gsk::RoundedRect::from_rect(dot_rect, radius);
                snapshot.push_rounded_clip(&rounded);
                snapshot.append_color(
                    &gdk::RGBA::new(base_fg.red(), base_fg.green(), base_fg.blue(), alpha),
                    &dot_rect,
                );
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct InterludeDotsWidget(ObjectSubclass<imp_dots::InterludeDotsWidget>)
        @extends Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl InterludeDotsWidget {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_state(&self, active: bool, progress: f64, duration_ms: u64) {
        let imp = self.imp();
        let was_active = imp.active.replace(active);
        imp.progress.set(progress.clamp(0.0, 1.0));
        imp.duration_ms.set(duration_ms.max(1000));
        imp.updated_at.set(Some(Instant::now()));
        if active || was_active {
            self.queue_draw();
        }
        self.sync_tick_state();
    }

    pub fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.playing.get() == playing {
            return;
        }
        imp.playing.set(playing);
        imp.last_tick.set(None);
        if playing {
            imp.updated_at.set(Some(Instant::now()));
        }
        self.sync_tick_state();
    }

    /// 在 500ms 播放器时间戳之间平滑外推进度，使三点渐亮如丝般连续。
    fn smooth_progress(&self) -> f32 {
        let imp = self.imp();
        let base = imp.progress.get();
        if !imp.playing.get() {
            return base as f32;
        }
        let extra = imp
            .updated_at
            .get()
            .map(|t| {
                let elapsed_ms = t.elapsed().as_secs_f64() * 1000.0;
                (elapsed_ms / imp.duration_ms.get().max(1000) as f64).min(0.18)
            })
            .unwrap_or(0.0);
        (base + extra).clamp(0.0, 1.0) as f32
    }

    fn sync_tick_state(&self) {
        let imp = self.imp();
        if self.is_mapped() && imp.active.get() && imp.playing.get() {
            self.start_tick();
        } else {
            self.stop_tick();
        }
    }

    fn start_tick(&self) {
        let imp = self.imp();
        if imp.tick_id.borrow().is_some() {
            return;
        }
        imp.last_tick.set(Some(Instant::now()));
        let id = self.add_tick_callback(|widget, _| {
            let imp = widget.imp();
            let now = Instant::now();
            if let Some(prev) = imp.last_tick.replace(Some(now)) {
                let dt = now.duration_since(prev).as_secs_f64().min(0.1);
                imp.phase.set((imp.phase.get() + dt) % (TAU as f64 * 10.0));
            }
            widget.queue_draw();
            if widget.is_mapped() && imp.active.get() && imp.playing.get() {
                glib::ControlFlow::Continue
            } else {
                imp.tick_id.borrow_mut().take();
                glib::ControlFlow::Break
            }
        });
        imp.tick_id.replace(Some(id));
    }

    fn stop_tick(&self) {
        if let Some(id) = self.imp().tick_id.borrow_mut().take() {
            id.remove();
        }
        self.imp().last_tick.set(None);
    }
}

impl Default for InterludeDotsWidget {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 5. WindowAmbientBackdrop (Global browsing pages GPU backdrop)
// ============================================================================

fn default_idle_palette() -> AmbientPalette {
    AmbientPalette {
        blobs: [
            [0.36, 0.24, 0.30],
            [0.20, 0.26, 0.38],
            [0.24, 0.22, 0.32],
            [0.32, 0.22, 0.26],
        ],
        glow: [0.46, 0.26, 0.30],
    }
}

fn draw_cover_texture(
    snapshot: &Snapshot,
    tex: &gdk::Texture,
    w: f32,
    h: f32,
    blur_radius: f64,
) {
    let tw = tex.width().max(1) as f32;
    let th = tex.height().max(1) as f32;
    let blur = blur_radius.clamp(0.0, 48.0);
    // Pad draw bounds when blurring so Gaussian kernel never pulls transparent edge bleed
    let bleed = if blur > 0.1 { (blur as f32) * 2.2 } else { 0.0 };
    let target_w = w + bleed * 2.0;
    let target_h = h + bleed * 2.0;
    let scale = (target_w / tw).max(target_h / th);
    let draw_w = tw * scale;
    let draw_h = th * scale;
    let x = (w - draw_w) * 0.5;
    let y = (h - draw_h) * 0.5;
    let draw_rect = graphene::Rect::new(x, y, draw_w, draw_h);

    if blur > 0.1 {
        snapshot.push_blur(blur);
        snapshot.append_texture(tex, &draw_rect);
        snapshot.pop();
    } else {
        snapshot.append_texture(tex, &draw_rect);
    }
}

mod imp_backdrop {
    use super::*;

    pub struct WindowAmbientBackdrop {
        pub from_palette: Cell<AmbientPalette>,
        pub to_palette: Cell<AmbientPalette>,
        pub palette_morph_started: Cell<Option<Instant>>,
        pub has_song_palette: Cell<bool>,

        pub prev_custom_tex: RefCell<Option<gdk::Texture>>,
        pub curr_custom_tex: RefCell<Option<gdk::Texture>>,
        pub image_morph_started: Cell<Option<Instant>>,

        pub intensity: Cell<f64>,
        pub blur_radius: Cell<f64>,
        pub tick_id: RefCell<Option<TickCallbackId>>,
    }

    impl Default for WindowAmbientBackdrop {
        fn default() -> Self {
            let def = default_idle_palette();
            Self {
                from_palette: Cell::new(def),
                to_palette: Cell::new(def),
                palette_morph_started: Cell::new(None),
                has_song_palette: Cell::new(false),
                prev_custom_tex: RefCell::new(None),
                curr_custom_tex: RefCell::new(None),
                image_morph_started: Cell::new(None),
                intensity: Cell::new(0.42),
                blur_radius: Cell::new(10.0),
                tick_id: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WindowAmbientBackdrop {
        const NAME: &'static str = "WindowAmbientBackdrop";
        type Type = super::WindowAmbientBackdrop;
        type ParentType = Widget;
    }

    impl ObjectImpl for WindowAmbientBackdrop {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_overflow(Overflow::Hidden);
            obj.set_hexpand(true);
            obj.set_vexpand(true);

            let style_mgr = adw::StyleManager::default();
            let weak = obj.downgrade();
            style_mgr.connect_dark_notify(move |_| {
                if let Some(w) = weak.upgrade() {
                    w.queue_draw();
                }
            });
        }

        fn dispose(&self) {
            self.obj().stop_tick();
        }
    }

    impl WidgetImpl for WindowAmbientBackdrop {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_tick_state();
        }

        fn unmap(&self) {
            self.obj().stop_tick();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f32;
            let h = widget.height() as f32;
            if w <= 1.0 || h <= 1.0 {
                return;
            }
            let intensity = self.intensity.get().clamp(0.0, 1.0);
            if intensity <= 0.004 {
                return;
            }

            let rect = graphene::Rect::new(0.0, 0.0, w, h);
            let is_dark = adw::StyleManager::default().is_dark();
            let curr_tex = self.curr_custom_tex.borrow().clone();
            let prev_tex = self.prev_custom_tex.borrow().clone();
            let img_t = widget.image_morph_progress();
            let blur = self.blur_radius.get().clamp(0.0, 24.0);

            let draw_ambient_glow = |snap: &Snapshot| {
                let morph_t = widget.palette_morph_progress();
                let palette = widget.interpolated_palette(morph_t);
                let has_song = self.has_song_palette.get();
                // Restrained ambient wash so browsing pages feel atmospheric without distracting from covers
                let scale = if is_dark {
                    if has_song { 0.88 } else { 0.55 }
                } else if has_song {
                    0.42
                } else {
                    0.26
                };
                let alpha_mul = (intensity.powf(0.80) as f32) * scale;
                let max_dim = w.max(h);

                // Top-left primary ambient mist
                let stops1 = radial_blob_stops(palette.blobs[0], 0.36 * alpha_mul);
                snap.append_radial_gradient(
                    &rect,
                    &graphene::Point::new(w * 0.16, h * 0.08),
                    max_dim * 0.68,
                    max_dim * 0.52,
                    0.0,
                    1.0,
                    &stops1,
                );

                // Top-right warm highlight mist
                let stops2 = radial_blob_stops(palette.glow, 0.24 * alpha_mul);
                snap.append_radial_gradient(
                    &rect,
                    &graphene::Point::new(w * 0.86, h * 0.14),
                    max_dim * 0.58,
                    max_dim * 0.46,
                    0.0,
                    1.0,
                    &stops2,
                );

                // Bottom-right secondary depth wash
                let stops3 = radial_blob_stops(palette.blobs[1], 0.22 * alpha_mul);
                snap.append_radial_gradient(
                    &rect,
                    &graphene::Point::new(w * 0.78, h * 0.92),
                    max_dim * 0.62,
                    max_dim * 0.48,
                    0.0,
                    1.0,
                    &stops3,
                );

                // Bottom-left soft grounding tint
                let stops4 = radial_blob_stops(palette.blobs[2], 0.18 * alpha_mul);
                snap.append_radial_gradient(
                    &rect,
                    &graphene::Point::new(w * 0.14, h * 0.88),
                    max_dim * 0.54,
                    max_dim * 0.44,
                    0.0,
                    1.0,
                    &stops4,
                );
            };

            let draw_custom_layer = |snap: &Snapshot, tex: &gdk::Texture| {
                if is_dark {
                    // Dark mode: full wallpaper dynamic range with gentle dark legibility scrim
                    let img_opacity = intensity.powf(0.88).clamp(0.0, 1.0);
                    snap.push_opacity(img_opacity);
                    draw_cover_texture(snap, tex, w, h, blur);
                    snap.pop();

                    let scrim_rgb = [0.08_f32, 0.08, 0.10];
                    let scrim_strength = (intensity as f32) * 0.34;
                    snap.append_linear_gradient(
                        &rect,
                        &graphene::Point::new(0.0, 0.0),
                        &graphene::Point::new(0.0, h),
                        &[
                            gsk::ColorStop::new(0.0, rgba(scrim_rgb, scrim_strength * 1.15)),
                            gsk::ColorStop::new(0.18, rgba(scrim_rgb, scrim_strength * 0.72)),
                            gsk::ColorStop::new(0.82, rgba(scrim_rgb, scrim_strength * 0.78)),
                            gsk::ColorStop::new(1.0, rgba(scrim_rgb, scrim_strength * 1.25)),
                        ],
                    );
                } else {
                    // Light mode: high-readability frosted white veil so even dark wallpapers
                    // render as an airy watercolor/ink wash with crisp dark typography
                    let img_opacity = (intensity.powf(0.92) * 0.78).clamp(0.0, 0.78);
                    snap.push_opacity(img_opacity);
                    draw_cover_texture(snap, tex, w, h, blur);
                    snap.pop();

                    let scrim_rgb = [0.98_f32, 0.985, 0.995];
                    let veil_scale = (0.14 + 0.86 * (intensity as f32).powf(0.42)).clamp(0.0, 1.0);
                    snap.append_linear_gradient(
                        &rect,
                        &graphene::Point::new(0.0, 0.0),
                        &graphene::Point::new(0.0, h),
                        &[
                            gsk::ColorStop::new(0.0, rgba(scrim_rgb, 0.78 * veil_scale)),
                            gsk::ColorStop::new(0.18, rgba(scrim_rgb, 0.68 * veil_scale)),
                            gsk::ColorStop::new(0.80, rgba(scrim_rgb, 0.70 * veil_scale)),
                            gsk::ColorStop::new(1.0, rgba(scrim_rgb, 0.80 * veil_scale)),
                        ],
                    );
                }
            };

            snapshot.push_clip(&rect);
            if img_t < 0.999 && (prev_tex.is_some() || curr_tex.is_some()) {
                snapshot.push_cross_fade(img_t as f64);
                if let Some(prev) = prev_tex.as_ref() {
                    draw_custom_layer(snapshot, prev);
                } else {
                    draw_ambient_glow(snapshot);
                }
                snapshot.pop();
                if let Some(curr) = curr_tex.as_ref() {
                    draw_custom_layer(snapshot, curr);
                } else {
                    draw_ambient_glow(snapshot);
                }
                snapshot.pop();
            } else if let Some(curr) = curr_tex.as_ref() {
                draw_custom_layer(snapshot, curr);
            } else {
                draw_ambient_glow(snapshot);
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct WindowAmbientBackdrop(ObjectSubclass<imp_backdrop::WindowAmbientBackdrop>)
        @extends Widget,
        @implements Accessible, Buildable, ConstraintTarget;
}

impl WindowAmbientBackdrop {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_intensity(&self, opacity: f64) {
        let clamped = opacity.clamp(0.0, 1.0);
        if (self.imp().intensity.get() - clamped).abs() > 1e-4 {
            self.imp().intensity.set(clamped);
            self.queue_draw();
        }
    }

    pub fn set_blur_radius(&self, radius: f64) {
        let clamped = radius.clamp(0.0, 24.0);
        if (self.imp().blur_radius.get() - clamped).abs() > 1e-3 {
            self.imp().blur_radius.set(clamped);
            self.queue_draw();
        }
    }

    pub fn set_custom_texture(&self, texture: Option<gdk::Texture>) {
        let imp = self.imp();
        let prev = imp.curr_custom_tex.replace(texture);
        imp.prev_custom_tex.replace(prev);
        imp.image_morph_started.set(Some(Instant::now()));
        self.queue_draw();
        self.sync_tick_state();
    }

    pub fn set_palette(&self, palette: AmbientPalette) {
        let imp = self.imp();
        let cur_t = self.palette_morph_progress();
        let cur = self.interpolated_palette(cur_t);
        imp.from_palette.set(cur);
        imp.to_palette.set(palette);
        imp.has_song_palette.set(true);
        imp.palette_morph_started.set(Some(Instant::now()));
        self.queue_draw();
        self.sync_tick_state();
    }

    fn palette_morph_progress(&self) -> f32 {
        const MORPH_SECS: f32 = 0.65;
        let Some(started) = self.imp().palette_morph_started.get() else {
            return 1.0;
        };
        ease_out_cubic((started.elapsed().as_secs_f32() / MORPH_SECS).clamp(0.0, 1.0))
    }

    fn image_morph_progress(&self) -> f32 {
        const MORPH_SECS: f32 = 0.45;
        let Some(started) = self.imp().image_morph_started.get() else {
            return 1.0;
        };
        ease_out_cubic((started.elapsed().as_secs_f32() / MORPH_SECS).clamp(0.0, 1.0))
    }

    fn interpolated_palette(&self, t: f32) -> AmbientPalette {
        let from = self.imp().from_palette.get();
        let to = self.imp().to_palette.get();
        AmbientPalette {
            blobs: [
                lerp_rgb(from.blobs[0], to.blobs[0], t),
                lerp_rgb(from.blobs[1], to.blobs[1], t),
                lerp_rgb(from.blobs[2], to.blobs[2], t),
                lerp_rgb(from.blobs[3], to.blobs[3], t),
            ],
            glow: lerp_rgb(from.glow, to.glow, t),
        }
    }

    fn needs_animation(&self) -> bool {
        if !self.is_mapped() {
            return false;
        }
        let imp = self.imp();
        let palette_active = imp
            .palette_morph_started
            .get()
            .is_some_and(|s| s.elapsed().as_secs_f32() < 0.68);
        let image_active = imp
            .image_morph_started
            .get()
            .is_some_and(|s| s.elapsed().as_secs_f32() < 0.48);
        palette_active || image_active
    }

    fn sync_tick_state(&self) {
        if self.needs_animation() {
            self.start_tick();
        } else {
            self.stop_tick();
        }
    }

    fn start_tick(&self) {
        let imp = self.imp();
        if imp.tick_id.borrow().is_some() {
            return;
        }
        let id = self.add_tick_callback(|widget, _| {
            let imp = widget.imp();
            if let Some(s) = imp.palette_morph_started.get() {
                if s.elapsed().as_secs_f32() >= 0.68 {
                    imp.palette_morph_started.set(None);
                }
            }
            if let Some(s) = imp.image_morph_started.get() {
                if s.elapsed().as_secs_f32() >= 0.48 {
                    imp.image_morph_started.set(None);
                    imp.prev_custom_tex.replace(None);
                }
            }
            widget.queue_draw();
            if widget.needs_animation() {
                glib::ControlFlow::Continue
            } else {
                imp.tick_id.borrow_mut().take();
                glib::ControlFlow::Break
            }
        });
        imp.tick_id.replace(Some(id));
    }

    fn stop_tick(&self) {
        if let Some(id) = self.imp().tick_id.borrow_mut().take() {
            id.remove();
        }
    }
}

impl Default for WindowAmbientBackdrop {
    fn default() -> Self {
        Self::new()
    }
}
