//
// songlist_row.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use crate::{application::Action, path::CACHE, utils::setup_ellipsis_tooltip};
use async_channel::Sender;
use gettextrs::gettext;
use glib::{
    ParamSpec, ParamSpecBoolean, SendWeakRef, SignalHandlerId, Value, subclass::Signal,
};
use gtk::{CompositeTemplate, gdk, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::{SongCopyright, SongInfo, SongList, SongQuality};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    sync::Arc,
};

glib::wrapper! {
    pub struct SonglistRow(ObjectSubclass<imp::SonglistRow>)
        @extends Widget, Box,
        @implements Accessible, Buildable, ConstraintTarget, Orientable;
}

impl SonglistRow {
    pub fn new(sender: Sender<Action>) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        if imp.sender.get().is_none() {
            imp.sender.set(sender).unwrap();
        }
        obj.setup_tooltips();
        obj
    }

    pub fn set_from_song_info(&self, si: &SongInfo) {
        self.imp().song_info.replace(Some(si.clone()));

        self.set_name(&si.name);
        self.set_singer(&si.singer);
        self.set_album(&si.album);
        self.set_duration(si.duration);
        self.update_badges(si);

        let playable = si.copyright.playable();
        self.imp().playable.set(playable);
        if playable {
            self.remove_css_class("song-row-unavailable");
        } else {
            self.add_css_class("song-row-unavailable");
        }
    }

    pub fn is_playable(&self) -> bool {
        self.imp().playable.get()
    }

    pub fn not_ignore_grey(&self) -> bool {
        self.imp().not_ignore_grey.get()
    }

    pub fn set_not_ignore_grey(&self, val: bool) {
        self.imp().not_ignore_grey.set(val);
    }

    pub fn set_index(&self, index: usize) {
        let lbl = self.imp().index_label.get();
        lbl.set_label(&format!("{:02}", index));
        lbl.remove_css_class("rank-1");
        lbl.remove_css_class("rank-2");
        lbl.remove_css_class("rank-3");
        match index {
            1 => lbl.add_css_class("rank-1"),
            2 => lbl.add_css_class("rank-2"),
            3 => lbl.add_css_class("rank-3"),
            _ => {}
        }
    }

    pub fn set_play_record(&self, play_count: u64, score: u32) {
        let lbl = self.imp().play_count_label.get();
        if play_count > 0 {
            lbl.set_label(&crate::utils::gettext_f(
                "{count} plays",
                &[("count", &play_count.to_string())],
            ));
            lbl.set_visible(true);
        } else if score > 0 {
            lbl.set_label(&format!("{}%", score));
            lbl.set_visible(true);
        } else {
            lbl.set_visible(false);
        }
    }

    pub fn set_compact(&self, compact: bool) {
        self.imp().album_box.set_visible(!compact);
    }

    pub fn get_song_info(&self) -> Option<SongInfo> {
        self.imp().song_info.borrow().as_ref().cloned()
    }

    pub fn switch_image(&self, visible: bool) {
        let imp = self.imp();
        imp.playing_visible.set(visible);
        imp.play_icon.set_visible(visible);
        imp.index_label.set_visible(!visible);
        if visible {
            self.add_css_class("song-row-playing");
            if !imp.playback_active.get() {
                imp.eq_heights.set(EQ_PAUSED_HEIGHTS);
                imp.play_icon.queue_draw();
            }
            self.sync_eq_animation();
        } else {
            self.remove_css_class("song-row-playing");
            self.stop_eq_tick();
            imp.eq_heights.set(EQ_PAUSED_HEIGHTS);
        }
    }

    pub fn set_playback_active(&self, active: bool) {
        let imp = self.imp();
        if imp.playback_active.replace(active) != active {
            self.sync_eq_animation();
        }
    }

    fn setup_eq_indicator(&self) {
        let area = self.imp().play_icon.get();
        let row_weak = self.downgrade();
        area.set_draw_func(move |area, cr, width, height| {
            let Some(row) = row_weak.upgrade() else {
                return;
            };
            let heights = row.imp().eq_heights.get();
            let color = area.color();
            cr.set_source_rgba(
                color.red() as f64,
                color.green() as f64,
                color.blue() as f64,
                color.alpha() as f64,
            );

            let scale = (width.min(height) as f64) / 16.0;
            let offset_x = (width as f64 - 16.0 * scale) * 0.5;
            let offset_y = (height as f64 - 16.0 * scale) * 0.5;
            let _ = cr.save();
            cr.translate(offset_x, offset_y);
            cr.scale(scale, scale);

            let xs = [2.0_f64, 6.7_f64, 11.4_f64];
            let bar_w = 2.6_f64;
            let r = bar_w * 0.5;
            let y_bottom = 14.0_f64;

            for (&x, &h) in xs.iter().zip(heights.iter()) {
                let h = h.clamp(bar_w, 12.0);
                let y_top = y_bottom - h;
                let cx = x + r;
                cr.new_sub_path();
                cr.arc(cx, y_top + r, r, std::f64::consts::PI, 2.0 * std::f64::consts::PI);
                cr.arc(cx, y_bottom - r, r, 0.0, std::f64::consts::PI);
                cr.close_path();
                let _ = cr.fill();
            }
            let _ = cr.restore();
        });

        let row_weak = self.downgrade();
        area.connect_map(move |_| {
            if let Some(row) = row_weak.upgrade() {
                row.sync_eq_animation();
            }
        });

        let row_weak = self.downgrade();
        area.connect_unmap(move |_| {
            if let Some(row) = row_weak.upgrade() {
                row.stop_eq_tick();
            }
        });
    }

    fn stop_eq_tick(&self) {
        if let Some(id) = self.imp().eq_tick_id.borrow_mut().take() {
            id.remove();
        }
        self.imp().eq_last_time_us.set(0);
    }

    fn sync_eq_animation(&self) {
        let imp = self.imp();
        let area = imp.play_icon.get();
        if !imp.playing_visible.get() || !area.is_mapped() {
            self.stop_eq_tick();
            return;
        }
        let active = imp.playback_active.get();
        let at_rest = imp
            .eq_heights
            .get()
            .iter()
            .zip(EQ_PAUSED_HEIGHTS.iter())
            .all(|(cur, dst)| (cur - dst).abs() < 0.15);
        if !active && at_rest {
            imp.eq_heights.set(EQ_PAUSED_HEIGHTS);
            self.stop_eq_tick();
            area.queue_draw();
            return;
        }
        if imp.eq_tick_id.borrow().is_some() {
            return;
        }
        imp.eq_last_time_us.set(0);
        let row_weak = self.downgrade();
        let tick_id = area.add_tick_callback(move |area, clock| {
            let Some(row) = row_weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let imp = row.imp();
            if !imp.playing_visible.get() || !area.is_mapped() {
                let _ = imp.eq_tick_id.borrow_mut().take();
                imp.eq_last_time_us.set(0);
                return glib::ControlFlow::Break;
            }

            let now_us = clock.frame_time();
            let last_us = imp.eq_last_time_us.replace(now_us);
            let dt = if last_us > 0 && now_us > last_us {
                ((now_us - last_us) as f64 / 1_000_000.0).min(0.05)
            } else {
                1.0 / 60.0
            };

            let mut cur = imp.eq_heights.get();
            if imp.playback_active.get() {
                let phase = imp.eq_phase.get() + dt;
                imp.eq_phase.set(phase);
                let target = eq_target_heights(phase);
                let alpha = 1.0 - (-dt * 18.0).exp();
                for i in 0..3 {
                    cur[i] += (target[i] - cur[i]) * alpha;
                }
                imp.eq_heights.set(cur);
                area.queue_draw();
                glib::ControlFlow::Continue
            } else {
                // 暂停时平滑回落到静态 3 条高度后停止刷新（0% CPU）
                let alpha = 1.0 - (-dt * 14.0).exp();
                let mut settled = true;
                for i in 0..3 {
                    cur[i] += (EQ_PAUSED_HEIGHTS[i] - cur[i]) * alpha;
                    if (cur[i] - EQ_PAUSED_HEIGHTS[i]).abs() >= 0.12 {
                        settled = false;
                    }
                }
                if settled {
                    imp.eq_heights.set(EQ_PAUSED_HEIGHTS);
                    area.queue_draw();
                    let _ = imp.eq_tick_id.borrow_mut().take();
                    imp.eq_last_time_us.set(0);
                    glib::ControlFlow::Break
                } else {
                    imp.eq_heights.set(cur);
                    area.queue_draw();
                    glib::ControlFlow::Continue
                }
            }
        });
        imp.eq_tick_id.replace(Some(tick_id));
    }

    pub fn set_like_button_visible(&self, visible: bool) {
        self.imp().like_button.set_visible(visible);
    }

    pub fn set_add_playlist_button_visible(&self, visible: bool) {
        self.imp().add_to_playlist_button.set_visible(visible);
    }

    pub fn set_album_button_visible(&self, visible: bool) {
        self.imp().album_button.set_visible(visible);
    }

    pub fn set_remove_button_visible(&self, visible: bool) {
        self.imp().remove_button.set_visible(visible);
    }

    pub fn set_custom_remove(&self, enabled: bool, tooltip: Option<&str>) {
        self.imp().custom_remove.set(enabled);
        if let Some(tip) = tooltip {
            self.imp().remove_button.set_tooltip_text(Some(tip));
        } else {
            self.imp()
                .remove_button
                .set_tooltip_text(Some(&gettext("Remove song")));
        }
    }

    pub fn connect_remove_clicked<F: Fn(&Self) + 'static>(&self, f: F) -> SignalHandlerId {
        self.connect_local("remove-clicked", false, move |args| {
            let row = args[0].get::<Self>().unwrap();
            f(&row);
            None
        })
    }

    pub fn thumb_cache_info(&self) -> Option<(String, PathBuf)> {
        let guard = self.imp().song_info.borrow();
        let si = guard.as_ref()?;
        if si.pic_url.is_empty() {
            return None;
        }
        let mut path = CACHE.clone();
        if si.album_id != 0 {
            path.push(format!("{}-thumb.jpg", si.album_id));
        } else {
            path.push(format!("song-{}-thumb.jpg", si.id));
        }
        Some((si.pic_url.clone(), path))
    }

    pub fn set_expected_cover_path(&self, path: Option<PathBuf>) {
        self.imp().expected_cover_path.replace(path);
    }

    pub fn matches_cover_path(&self, path: &Path) -> bool {
        self.imp()
            .expected_cover_path
            .borrow()
            .as_deref()
            == Some(path)
    }

    pub fn set_cover_placeholder(&self) {
        let img = self.imp().cover_image.get();
        img.set_icon_name(Some("audio-x-generic-symbolic"));
        img.set_pixel_size(18);
        img.set_opacity(0.45);
    }

    pub fn set_cover_texture(&self, texture: &gdk::Texture) {
        let img = self.imp().cover_image.get();
        img.set_pixel_size(40);
        img.set_opacity(1.0);
        img.set_paintable(Some(texture));
    }

    pub fn store_item_handlers(&self, item: glib::WeakRef<glib::Object>, ids: Vec<SignalHandlerId>) {
        self.clear_item_handlers();
        self.imp().bound_item.replace(Some((item, ids)));
    }

    pub fn clear_item_handlers(&self) {
        self.stop_eq_tick();
        if let Some((item_weak, ids)) = self.imp().bound_item.borrow_mut().take() {
            if let Some(item) = item_weak.upgrade() {
                for id in ids {
                    item.disconnect(id);
                }
            }
        }
        self.imp().expected_cover_path.replace(None);
    }

    pub fn connect_activated<F: Fn(&Self) + 'static>(&self, f: F) -> SignalHandlerId {
        self.connect_local("activated", false, move |args| {
            let row = args[0].get::<Self>().unwrap();
            f(&row);
            None
        })
    }

    fn set_name(&self, label: &str) {
        let imp = self.imp();
        imp.title_label.set_markup(&format_song_title_markup(label));
    }

    fn set_singer(&self, label: &str) {
        self.imp().artist_label.set_label(label);
    }

    fn set_album(&self, label: &str) {
        self.imp().album_label.set_label(label);
    }

    fn set_duration(&self, duration: u64) {
        let label = format!("{:0>2}:{:0>2}", duration / 1000 / 60, duration / 1000 % 60);
        self.imp().duration_label.set_label(&label);
    }

    fn update_badges(&self, si: &SongInfo) {
        let imp = self.imp();
        let q_badge = imp.quality_badge.get();
        q_badge.remove_css_class("song-badge-hifi");
        q_badge.remove_css_class("song-badge-master");
        if let Some((text, css_class)) = highest_quality_badge(&si.quality.available) {
            q_badge.set_label(text);
            q_badge.add_css_class(css_class);
            q_badge.set_visible(true);
        } else {
            q_badge.set_visible(false);
        }

        let v_badge = imp.vip_badge.get();
        v_badge.remove_css_class("song-badge-vip");
        v_badge.remove_css_class("song-badge-unavail");
        match si.copyright {
            SongCopyright::VipOnly | SongCopyright::VipOnlyHighRate => {
                v_badge.set_label("VIP");
                v_badge.add_css_class("song-badge-vip");
                v_badge.set_visible(true);
            }
            SongCopyright::Unavailable => {
                v_badge.set_label(&gettext("No source"));
                v_badge.add_css_class("song-badge-unavail");
                v_badge.set_visible(true);
            }
            _ => {
                v_badge.set_visible(false);
            }
        }
    }

    fn setup_tooltips(&self) {
        let imp = self.imp();
        let title_label = imp.title_label.get();
        let row_weak = self.downgrade();
        title_label.set_has_tooltip(true);
        title_label.connect_query_tooltip(move |label, _x, _y, _kb, tooltip| {
            if label.layout().is_ellipsized() {
                if let Some(row) = row_weak.upgrade() {
                    if let Some(si) = row.get_song_info() {
                        tooltip.set_text(Some(&si.name));
                        return true;
                    }
                }
            }
            false
        });
        for label in [imp.artist_label.get(), imp.album_label.get()] {
            setup_ellipsis_tooltip(&label);
        }
    }
}

#[gtk::template_callbacks]
impl SonglistRow {
    #[template_callback]
    fn on_click(&self) {
        self.emit_by_name::<()>("activated", &[]);
    }

    #[template_callback]
    fn play_next_button_clicked_cb(&self) {
        if !self.is_playable() && !self.not_ignore_grey() {
            return;
        }
        let imp = self.imp();
        let Some(sender) = imp.sender.get() else {
            return;
        };
        let Some(si) = imp.song_info.borrow().clone() else {
            return;
        };
        sender.send_blocking(Action::AddPlayNext(si)).unwrap();
    }

    #[template_callback]
    fn add_to_playlist_button_clicked_cb(&self) {
        let imp = self.imp();
        let Some(sender) = imp.sender.get() else {
            return;
        };
        let Some(si) = imp.song_info.borrow().clone() else {
            return;
        };
        sender.send_blocking(Action::ShowAddToPlaylist(si)).unwrap();
    }

    #[template_callback]
    fn like_button_clicked_cb(&self) {
        let imp = self.imp();
        let Some(sender) = imp.sender.get() else {
            return;
        };
        let Some(si) = imp.song_info.borrow().clone() else {
            return;
        };
        let s_send = SendWeakRef::from(self.downgrade());
        let like = imp.like.get();
        let song_id = si.id;
        sender
            .send_blocking(Action::LikeSong(
                song_id,
                !like,
                Some(Arc::new(move |_| {
                    if let Some(s) = s_send.upgrade() {
                        if s.get_song_info().map(|x| x.id) == Some(song_id) {
                            s.set_property("like", !like);
                        }
                    }
                })),
            ))
            .unwrap();
    }

    #[template_callback]
    fn album_button_clicked_cb(&self) {
        let imp = self.imp();
        let Some(sender) = imp.sender.get() else {
            return;
        };
        let Some(si) = imp.song_info.borrow().clone() else {
            return;
        };
        if si.album_id != 0 {
            let songlist = SongList {
                id: si.album_id,
                name: si.album,
                cover_img_url: si.pic_url,
                author: String::new(),
                special_type: 0,
            };
            sender.send_blocking(Action::ToAlbumPage(songlist)).unwrap();
        } else {
            sender
                .send_blocking(Action::AddToast(gettext("Album not found!")))
                .unwrap();
        }
    }

    #[template_callback]
    fn remove_button_clicked_cb(&self) {
        let imp = self.imp();
        if imp.custom_remove.get() {
            self.emit_by_name::<()>("remove-clicked", &[]);
            return;
        }
        let Some(sender) = imp.sender.get() else {
            return;
        };
        let Some(si) = imp.song_info.borrow().clone() else {
            return;
        };
        sender
            .send_blocking(Action::RemoveFromPlayList(si))
            .unwrap();
    }
}

/// 将歌名末尾括号副标题（如 `一人行 (Dehors粤语版)`）渲染为柔和淡色，突出主歌名层次。
pub(crate) fn format_song_title_markup(name: &str) -> String {
    let trimmed = name.trim_end();
    let split = [('(', ')'), ('（', '）')].iter().find_map(|&(open, close)| {
        if trimmed.ends_with(close) {
            let open_pos = trimmed.rfind(open)?;
            let main_part = trimmed[..open_pos].trim_end();
            if !main_part.is_empty() {
                return Some((main_part, &trimmed[open_pos..]));
            }
        }
        None
    });

    if let Some((main_part, sub_part)) = split {
        format!(
            "{} <span alpha=\"55%\">{}</span>",
            glib::markup_escape_text(main_part),
            glib::markup_escape_text(sub_part),
        )
    } else {
        glib::markup_escape_text(name).to_string()
    }
}

/// 根据曲目可用最高音质返回轻量级行内角标文本与样式类（标准/较高/极高不显示，保持视觉清爽）。
pub(crate) fn highest_quality_badge(
    available: &[SongQuality],
) -> Option<(&'static str, &'static str)> {
    let mut best_rank = 0u8;
    let mut best: Option<(&'static str, &'static str)> = None;
    for q in available {
        let (rank, label, cls) = match q {
            SongQuality::Master => (4, "超清母带", "song-badge-master"),
            SongQuality::AudioVivid => (3, "全景声", "song-badge-master"),
            SongQuality::Surround => (3, "臻音", "song-badge-hifi"),
            SongQuality::HiRes => (2, "Hi-Res", "song-badge-hifi"),
            SongQuality::Lossless => (1, "无损", "song-badge-hifi"),
            _ => continue,
        };
        if rank > best_rank {
            best_rank = rank;
            best = Some((label, cls));
        }
    }
    best
}

/// 暂停态静态三柱高度（与原 SVG 视觉比例一致，略收敛以区分播放中律动）
const EQ_PAUSED_HEIGHTS: [f64; 3] = [5.2, 9.6, 6.8];

/// 三根不等频多谐波包络，产生自然有节奏感且不单调的音频条跳动
fn eq_target_heights(t: f64) -> [f64; 3] {
    let w0 = 0.5 + 0.34 * (t * 6.4).sin() + 0.16 * (t * 11.3 + 0.8).sin();
    let w1 = 0.5 + 0.36 * (t * 8.1 + 1.9).sin() + 0.14 * (t * 13.7 + 0.2).sin();
    let w2 = 0.5 + 0.34 * (t * 5.7 + 3.4).sin() + 0.16 * (t * 10.1 + 2.1).sin();
    let to_h = |w: f64| 3.2 + w.clamp(0.0, 1.0) * 8.8;
    [to_h(w0), to_h(w1), to_h(w2)]
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/songlist-row.ui")]
    pub struct SonglistRow {
        #[template_child]
        pub index_label: TemplateChild<Label>,
        #[template_child]
        pub play_icon: TemplateChild<DrawingArea>,
        #[template_child]
        pub cover_image: TemplateChild<Image>,
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub quality_badge: TemplateChild<Label>,
        #[template_child]
        pub vip_badge: TemplateChild<Label>,
        #[template_child]
        pub artist_label: TemplateChild<Label>,
        #[template_child]
        pub album_box: TemplateChild<Box>,
        #[template_child]
        pub album_label: TemplateChild<Label>,
        #[template_child]
        pub duration_label: TemplateChild<Label>,
        #[template_child]
        pub play_count_label: TemplateChild<Label>,
        #[template_child]
        pub play_next_button: TemplateChild<Button>,
        #[template_child]
        pub add_to_playlist_button: TemplateChild<Button>,
        #[template_child]
        pub like_button: TemplateChild<Button>,
        #[template_child]
        pub album_button: TemplateChild<Button>,
        #[template_child]
        pub remove_button: TemplateChild<Button>,

        pub sender: OnceCell<Sender<Action>>,
        pub song_info: RefCell<Option<SongInfo>>,
        pub expected_cover_path: RefCell<Option<PathBuf>>,
        pub bound_item: RefCell<Option<(glib::WeakRef<glib::Object>, Vec<SignalHandlerId>)>>,

        pub like: Cell<bool>,
        pub playable: Cell<bool>,
        pub not_ignore_grey: Cell<bool>,
        pub custom_remove: Cell<bool>,

        pub playing_visible: Cell<bool>,
        pub playback_active: Cell<bool>,
        pub eq_heights: Cell<[f64; 3]>,
        pub eq_phase: Cell<f64>,
        pub eq_last_time_us: Cell<i64>,
        pub eq_tick_id: RefCell<Option<gtk::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SonglistRow {
        const NAME: &'static str = "SonglistRow";
        type Type = super::SonglistRow;
        type ParentType = Box;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SonglistRow {
        fn constructed(&self) {
            self.parent_constructed();
            self.eq_heights.set(EQ_PAUSED_HEIGHTS);
            let obj = self.obj();
            obj.set_cover_placeholder();
            obj.setup_eq_indicator();
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: Lazy<Vec<Signal>> = Lazy::new(|| {
                vec![
                    Signal::builder("activated").build(),
                    Signal::builder("remove-clicked").build(),
                ]
            });
            SIGNALS.as_ref()
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("like").build(),
                    ParamSpecBoolean::builder("not-ignore-grey").build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "like" => {
                    let like: bool = value.get().expect("The value needs to be of type `bool`.");
                    self.like.replace(like);
                    let btn = self.like_button.get();
                    btn.set_icon_name(if like {
                        "heart-filled-symbolic"
                    } else {
                        "heart-outline-symbolic"
                    });
                    if like {
                        btn.add_css_class("liked");
                    } else {
                        btn.remove_css_class("liked");
                    }
                }
                "not-ignore-grey" => {
                    let val: bool = value.get().unwrap();
                    self.not_ignore_grey.replace(val);
                }
                n => unimplemented!("{}", n),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "like" => self.like.get().to_value(),
                "not-ignore-grey" => self.not_ignore_grey.get().to_value(),
                n => unimplemented!("{}", n),
            }
        }
    }
    impl WidgetImpl for SonglistRow {}
    impl BoxImpl for SonglistRow {}
}

#[cfg(test)]
mod tests {
    use super::{format_song_title_markup, highest_quality_badge};
    use ncm_api::SongQuality;

    #[test]
    fn test_format_song_title_markup() {
        assert_eq!(
            format_song_title_markup("一人行 (Dehors粤语版)"),
            "一人行 <span alpha=\"55%\">(Dehors粤语版)</span>"
        );
        assert_eq!(
            format_song_title_markup("晴天（Live）"),
            "晴天 <span alpha=\"55%\">（Live）</span>"
        );
        assert_eq!(format_song_title_markup("东方"), "东方");
        assert_eq!(format_song_title_markup("(Intro)"), "(Intro)");
        assert_eq!(
            format_song_title_markup("A & B (Live <2024>)"),
            "A &amp; B <span alpha=\"55%\">(Live &lt;2024&gt;)</span>"
        );
    }

    #[test]
    fn test_highest_quality_badge() {
        assert_eq!(
            highest_quality_badge(&[SongQuality::Standard, SongQuality::Higher]),
            None
        );
        assert_eq!(
            highest_quality_badge(&[SongQuality::Standard, SongQuality::Lossless]),
            Some(("无损", "song-badge-hifi"))
        );
        assert_eq!(
            highest_quality_badge(&[
                SongQuality::Lossless,
                SongQuality::HiRes,
                SongQuality::Master
            ]),
            Some(("超清母带", "song-badge-master"))
        );
    }
}
