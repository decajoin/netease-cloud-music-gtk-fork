//
// songlist_row.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use crate::{application::Action, path::CACHE, utils::setup_ellipsis_tooltip};
use async_channel::Sender;
use gettextrs::gettext;
use glib::{ParamSpec, ParamSpecBoolean, SendWeakRef, Value};
use gtk::{CompositeTemplate, gdk, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::{SongCopyright, SongInfo, SongList, SongQuality};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    sync::Arc,
};

glib::wrapper! {
    pub struct SonglistRow(ObjectSubclass<imp::SonglistRow>)
        @extends Widget, ListBoxRow,
        @implements Accessible, Actionable, Buildable, ConstraintTarget;
}

impl SonglistRow {
    pub fn new(sender: Sender<Action>, si: &SongInfo) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        if imp.sender.get().is_none() {
            imp.sender.set(sender).unwrap();
        }
        obj.set_from_song_info(si);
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
        self.set_activatable(playable);
        if playable {
            self.remove_css_class("song-row-unavailable");
        } else {
            self.add_css_class("song-row-unavailable");
        }
    }

    pub fn set_index(&self, index: usize) {
        self.imp()
            .index_label
            .set_label(&format!("{:02}", index));
    }

    pub fn set_compact(&self, compact: bool) {
        self.imp().album_box.set_visible(!compact);
    }

    pub fn not_ignore_grey(&self) -> bool {
        self.property("not_ignore_grey")
    }

    pub fn get_song_info(&self) -> Option<SongInfo> {
        self.imp().song_info.borrow().as_ref().cloned()
    }

    pub fn switch_image(&self, visible: bool) {
        let imp = self.imp();
        imp.play_icon.set_visible(visible);
        imp.index_label.set_visible(!visible);
        if visible {
            self.add_css_class("song-row-playing");
        } else {
            self.remove_css_class("song-row-playing");
        }
    }

    pub fn set_like_button_visible(&self, visible: bool) {
        let imp = self.imp();
        imp.like_button.set_visible(visible);
    }

    pub fn set_album_button_visible(&self, visible: bool) {
        let imp = self.imp();
        imp.album_button.set_visible(visible);
    }

    pub fn set_remove_button_visible(&self, visible: bool) {
        let imp = self.imp();
        imp.remove_button.set_visible(visible);
    }

    pub fn thumb_requested(&self) -> bool {
        self.imp().thumb_requested.get()
    }

    pub fn mark_thumb_requested(&self) {
        self.imp().thumb_requested.set(true);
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

    pub fn set_cover_texture(&self, texture: &gdk::Texture) {
        let imp = self.imp();
        imp.cover_picture.set_paintable(Some(texture));
        imp.cover_stack.set_visible_child_name("image");
    }

    fn set_name(&self, label: &str) {
        let imp = self.imp();
        imp.title_label.set_markup(&format_song_title_markup(label));
    }

    fn set_singer(&self, label: &str) {
        let imp = self.imp();
        imp.artist_label.set_label(label);
    }

    fn set_album(&self, label: &str) {
        let imp = self.imp();
        imp.album_label.set_label(label);
    }

    fn set_duration(&self, duration: u64) {
        let imp = self.imp();
        let label = format!("{:0>2}:{:0>2}", duration / 1000 / 60, duration / 1000 % 60);
        imp.duration_label.set_label(&label);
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
        // title_label 使用 Pango markup，自定义纯文本省略提示
        let title_label = imp.title_label.get();
        let song_info = imp.song_info.borrow().clone();
        if let Some(si) = song_info {
            let plain_name = si.name;
            title_label.set_has_tooltip(true);
            title_label.connect_query_tooltip(move |label, _x, _y, _kb, tooltip| {
                if label.layout().is_ellipsized() {
                    tooltip.set_text(Some(&plain_name));
                    true
                } else {
                    false
                }
            });
        }
        for label in [imp.artist_label.get(), imp.album_label.get()] {
            setup_ellipsis_tooltip(&label);
        }
    }
}

#[gtk::template_callbacks]
impl SonglistRow {
    #[template_callback]
    fn on_click(&self) {
        self.emit_activate();
    }

    #[template_callback]
    fn play_next_button_clicked_cb(&self) {
        if !self.is_activatable() && !self.not_ignore_grey() {
            return;
        }
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        let si = { imp.song_info.borrow().clone().unwrap() };
        sender.send_blocking(Action::AddPlayNext(si)).unwrap();
    }

    #[template_callback]
    fn like_button_clicked_cb(&self) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        let si = { imp.song_info.borrow().clone().unwrap() };
        let s_send = SendWeakRef::from(self.downgrade());
        let like = imp.like.get();
        sender
            .send_blocking(Action::LikeSong(
                si.id,
                !like,
                Some(Arc::new(move |_| {
                    if let Some(s) = s_send.upgrade() {
                        s.set_property("like", !like);
                    }
                })),
            ))
            .unwrap();
    }

    #[template_callback]
    fn album_button_clicked_cb(&self) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        let si = { imp.song_info.borrow().clone().unwrap() };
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
        let sender = imp.sender.get().unwrap();
        let si = { imp.song_info.borrow().clone().unwrap() };
        sender
            .send_blocking(Action::RemoveFromPlayList(si))
            .unwrap();
    }
}

/// 将歌名末尾括号副标题（如 `一人行 (Dehors粤语版)`）渲染为柔和淡色，突出主歌名层次。
pub(crate) fn format_song_title_markup(name: &str) -> String {
    let trimmed = name.trim_end();
    let split = [
        ('(', ')'),
        ('（', '）'),
    ]
    .iter()
    .find_map(|&(open, close)| {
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

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/songlist-row.ui")]
    pub struct SonglistRow {
        #[template_child]
        pub index_label: TemplateChild<Label>,
        #[template_child]
        pub play_icon: TemplateChild<Image>,
        #[template_child]
        pub cover_stack: TemplateChild<Stack>,
        #[template_child]
        pub cover_picture: TemplateChild<Picture>,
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
        pub play_next_button: TemplateChild<Button>,
        #[template_child]
        pub like_button: TemplateChild<Button>,
        #[template_child]
        pub album_button: TemplateChild<Button>,
        #[template_child]
        pub remove_button: TemplateChild<Button>,

        pub sender: OnceCell<Sender<Action>>,
        pub song_info: RefCell<Option<SongInfo>>,

        pub like: Cell<bool>,
        pub not_ignore_grey: Cell<bool>,
        pub thumb_requested: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SonglistRow {
        const NAME: &'static str = "SonglistRow";
        type Type = super::SonglistRow;
        type ParentType = ListBoxRow;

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
            let obj = self.obj();

            obj.bind_property("like", &self.like_button.get(), "icon_name")
                .transform_to(|_, v: bool| {
                    Some(
                        (if v {
                            "heart-filled-symbolic"
                        } else {
                            "heart-outline-symbolic"
                        })
                        .to_string(),
                    )
                })
                .build();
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
    impl ListBoxRowImpl for SonglistRow {}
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
        // 全名被括号包裹时不拆分
        assert_eq!(format_song_title_markup("(Intro)"), "(Intro)");
        // XML 特殊字符正确转义
        assert_eq!(
            format_song_title_markup("A & B (Live <2024>)"),
            "A &amp; B <span alpha=\"55%\">(Live &lt;2024&gt;)</span>"
        );
    }

    #[test]
    fn test_highest_quality_badge() {
        assert_eq!(highest_quality_badge(&[SongQuality::Standard, SongQuality::Higher]), None);
        assert_eq!(
            highest_quality_badge(&[SongQuality::Standard, SongQuality::Lossless]),
            Some(("无损", "song-badge-hifi"))
        );
        assert_eq!(
            highest_quality_badge(&[SongQuality::Lossless, SongQuality::HiRes, SongQuality::Master]),
            Some(("超清母带", "song-badge-master"))
        );
    }
}
