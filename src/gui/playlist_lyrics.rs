//
// playlist_lyrics.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use adw::subclass::prelude::BinImpl;
use async_channel::Sender;
use gettextrs::gettext;
use gio::Settings;
use glib::{ParamSpec, SendWeakRef, Value, clone, closure_local};
use gtk::{CompositeTemplate, gdk, gio, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::{SongInfo, SongList};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use crate::{
    application::Action,
    gui::{
        songlist_row::SonglistRow,
        songlist_view::{SongListView, ensure_songlist_css},
    },
    model::ImageDownloadImpl,
    ncmapi::{SongComment, SongCommentsPage},
    path::CACHE,
    utils::{gettext_f, make_blurred_ambient_texture},
};

pub(crate) fn format_compact_count(count: u64) -> String {
    if count >= 100_000_000 {
        format!("{:.1}亿", count as f64 / 100_000_000.0)
    } else if count >= 10_000 {
        format!("{:.1}万", count as f64 / 10_000.0)
    } else {
        count.to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LyricGroup {
    pub time_ms: u64,
    pub main: String,
    pub trans: Option<String>,
}

/// 将同时间戳的原词与译文合并成可交互歌词组，便于单行大字高亮与点击跳转。
pub(crate) fn group_lyrics_by_timestamp(lyrics: &[(u64, String)]) -> Vec<LyricGroup> {
    let mut groups: Vec<LyricGroup> = Vec::new();
    for (ts, raw) in lyrics {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(last) = groups.last_mut() {
            if last.time_ms == *ts {
                match &mut last.trans {
                    Some(existing) => {
                        existing.push('\n');
                        existing.push_str(line);
                    }
                    None => {
                        last.trans = Some(line.to_string());
                    }
                }
                continue;
            }
        }
        groups.push(LyricGroup {
            time_ms: *ts,
            main: line.to_string(),
            trans: None,
        });
    }
    groups
}

/// 计算歌词高亮样式受影响的邻域下标范围（±4 行），使切句更新从 O(N) 降为 O(1)。
pub(crate) fn lyric_neighbor_range(center: usize, len: usize) -> std::ops::Range<usize> {
    if len == 0 {
        return 0..0;
    }
    center.saturating_sub(4)..(center.saturating_add(5)).min(len)
}

/// 查找当前播放时间（毫秒）对应的高亮歌词组下标。
pub(crate) fn find_active_group_index(groups: &[LyricGroup], time_ms: u64) -> Option<usize> {
    if groups.is_empty() {
        return None;
    }
    let mut active = None;
    for (i, g) in groups.iter().enumerate() {
        if time_ms >= g.time_ms {
            active = Some(i);
        } else {
            break;
        }
    }
    active
}

glib::wrapper! {
    pub struct PlayListLyricsPage(ObjectSubclass<imp::PlayListLyricsPage>)
        @extends adw::Bin, Widget,
        @implements Accessible, ConstraintTarget, Buildable;
}

impl PlayListLyricsPage {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn refresh_background(&self) {
        let imp = self.imp();
        let Some(settings) = imp.settings.get() else {
            return;
        };
        let opacity = settings.double("custom-bg-opacity").clamp(0.0, 1.0);
        imp.ambient_picture.set_opacity(opacity);
    }

    pub fn set_playing(&self, is_playing: bool) {
        let cover_box = self.imp().big_cover_box.get();
        if is_playing {
            cover_box.remove_css_class("paused");
        } else {
            cover_box.add_css_class("paused");
        }
    }

    pub fn set_sender(&self, sender_: Sender<Action>) {
        let sender = sender_.clone();
        self.imp().sender.set(sender).unwrap();

        let sender = sender_;
        let page_weak = self.downgrade();
        self.imp()
            .songs_list
            .get()
            .connect_row_activated(closure_local!(move |_: SongListView, row: SonglistRow| {
                if let Some(si) = row.get_song_info() {
                    if let Some(page) = page_weak.upgrade() {
                        page.update_track_header(&si);
                    }
                    sender.send_blocking(Action::UpdateLyrics(si, 0)).unwrap();
                }
            }));
    }

    pub fn init_page(&self, sis: &[SongInfo], si: SongInfo, likes: &[bool]) {
        let imp = self.imp();
        let songs_list = imp.songs_list.get();
        songs_list.clear_list();
        self.update_playlist(sis, si, likes);
    }

    pub fn loaded_song_id(&self) -> u64 {
        self.imp().loaded_song_id.get()
    }

    pub fn set_loaded_song_id(&self, id: u64) {
        self.imp().loaded_song_id.set(id);
    }

    fn setup_scroll_controller(&self) {
        let scroll_win = self.imp().scroll_lyrics_win.get();
        let scrolled = self.imp().scrolled.clone();
        let anim_gen = self.imp().scroll_anim_gen.clone();

        let scroll_controller = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        scroll_controller.connect_scroll(move |_, _, _| {
            // 用户手动滚动时立即中止自动平滑滚动动画，并暂停自动居中 3 秒
            anim_gen.set(anim_gen.get().wrapping_add(1));
            {
                let mut val = scrolled.lock().unwrap();
                *val += 1;
            }
            let scrolled = scrolled.clone();
            glib::timeout_add_seconds(3, move || {
                let mut val = scrolled.lock().unwrap();
                *val = val.saturating_sub(1);
                glib::ControlFlow::Break
            });
            glib::Propagation::Proceed
        });
        scroll_win.add_controller(scroll_controller);
    }

    pub fn update_playlist(&self, sis: &[SongInfo], current_song: SongInfo, likes: &[bool]) {
        let imp = self.imp();
        imp.playlist.replace(sis.to_vec());
        imp.queue_count_label.set_label(&gettext_f(
            "{num} songs",
            &[("num", &sis.len().to_string())],
        ));
        let sender = imp.sender.get().unwrap();
        let songs_list = imp.songs_list.get();
        songs_list.set_sender(sender.clone());
        songs_list.init_new_list(sis, likes);

        if current_song.id != 0 {
            self.update_track_header(&current_song);
        } else if let Some(first) = sis.first() {
            self.update_track_header(first);
        }
    }

    pub fn update_track_header(&self, si: &SongInfo) {
        let imp = self.imp();
        if si.id == 0 {
            return;
        }
        let prev_song_id = imp.current_song.borrow().as_ref().map(|s| s.id).unwrap_or(0);
        imp.current_song.replace(Some(si.clone()));
        let meta = if si.album.is_empty() {
            si.singer.clone()
        } else {
            format!("{} · {}", si.singer, si.album)
        };
        imp.mini_title_label.set_label(&si.name);
        imp.mini_meta_label.set_label(&meta);
        imp.big_title_label.set_label(&si.name);
        imp.big_meta_label.set_label(&meta);

        // 切歌时重置评论缓存；若当前正停留在评论页则自动加载新歌评论
        if prev_song_id != si.id {
            self.reset_comments_state();
            if imp.right_stack.visible_child_name().as_deref() == Some("comments") {
                self.load_comments(si.id, 0);
            }
        }

        // 同一张封面不重复解码和模糊
        if imp.cover_album_id.get() == si.album_id && si.album_id != 0 {
            return;
        }
        imp.cover_album_id.set(si.album_id);

        let mut path = CACHE.clone();
        if si.album_id != 0 {
            path.push(format!("{}-songlist.jpg", si.album_id));
        } else {
            path.push(format!("song-{}-cover.jpg", si.id));
        }

        if path.exists() {
            self.apply_cover_from_file(&path);
        } else {
            imp.mini_cover_image
                .set_icon_name(Some("audio-x-generic-symbolic"));
            imp.big_cover_image
                .set_icon_name(Some("audio-x-generic-symbolic"));
            imp.ambient_picture
                .set_paintable(Option::<&gdk::Texture>::None);
            if !si.pic_url.is_empty() {
                if let Some(sender) = imp.sender.get() {
                    let page_weak = SendWeakRef::from(self.downgrade());
                    let path_cb = path.clone();
                    let album_id = si.album_id;
                    let _ = sender.send_blocking(Action::DownloadImage(
                        si.pic_url.clone(),
                        path,
                        320,
                        320,
                        Some(Arc::new(move |_| {
                            if let Some(page) = page_weak.upgrade() {
                                if page.imp().cover_album_id.get() == album_id {
                                    page.apply_cover_from_file(&path_cb);
                                }
                            }
                        })),
                    ));
                }
            }
        }
    }

    fn apply_cover_from_file(&self, path: &Path) {
        let imp = self.imp();
        if let Ok(texture) = gdk::Texture::from_filename(path) {
            imp.mini_cover_image.set_paintable(Some(&texture));
            imp.big_cover_image.set_paintable(Some(&texture));
        }
        if let Some(blurred) = make_blurred_ambient_texture(path) {
            imp.ambient_picture.set_paintable(Some(&blurred));
        }
    }

    // 在页面挂载到窗口后调用：订阅 current-song-changed / song-like-changed 并定位到当前曲目。
    pub fn bind_current_song(&self, window: &crate::window::NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();
        if !imp.subscribed.get() {
            imp.subscribed.set(true);
            let songs_list = imp.songs_list.get().downgrade();
            let page_weak = self.downgrade();
            let win_weak = window.downgrade();
            window.connect_local("current-song-changed", false, move |args| {
                let id = args[1].get::<u64>().unwrap_or(0);
                if let Some(songs_list) = songs_list.upgrade() {
                    songs_list.update_playing_song(id);
                }
                if let (Some(page), Some(win)) = (page_weak.upgrade(), win_weak.upgrade()) {
                    if let Some(si) = win.current_song() {
                        page.update_track_header(&si);
                    }
                }
                None
            });
            let songs_list = imp.songs_list.get().downgrade();
            window.connect_local("song-like-changed", false, move |args| {
                let id = args[1].get::<u64>().unwrap_or(0);
                let liked = args[2].get::<bool>().unwrap_or(false);
                if let Some(songs_list) = songs_list.upgrade() {
                    songs_list.update_song_like(id, liked);
                }
                None
            });
        }
        let current_id = window.current_song_id();
        if let Some(si) = window.current_song() {
            self.update_track_header(&si);
        }
        imp.songs_list.get().update_playing_song(current_id);
        imp.songs_list.get().scroll_to_song(current_id);
    }

    fn clear_lyrics_box(&self) {
        let imp = self.imp();
        let lyrics_box = imp.lyrics_box.get();
        while let Some(child) = lyrics_box.last_child() {
            lyrics_box.remove(&child);
        }
        imp.lyric_buttons.borrow_mut().clear();
        imp.last_active.set(None);
    }

    pub fn update_lyrics_text(&self, text: &str) {
        let imp = self.imp();
        self.clear_lyrics_box();
        imp.lyric_groups.borrow_mut().clear();
        imp.status_label.set_label(text);
        imp.status_label.set_visible(true);
    }

    pub fn update_lyrics(&self, lyrics: Vec<(u64, String)>) {
        let imp = self.imp();
        self.clear_lyrics_box();

        let groups = group_lyrics_by_timestamp(&lyrics);
        if groups.is_empty() {
            imp.lyric_groups.borrow_mut().clear();
            imp.status_label.set_label(&gettext("No lyrics found!"));
            imp.status_label.set_visible(true);
            return;
        }
        imp.status_label.set_visible(false);

        let lyrics_box = imp.lyrics_box.get();
        let sender = imp.sender.get().cloned();
        let mut buttons = Vec::with_capacity(groups.len());

        for (idx, group) in groups.iter().enumerate() {
            let content = gtk::Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(3)
                .halign(Align::Center)
                .build();

            let main_lbl = Label::builder()
                .label(&group.main)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .justify(Justification::Center)
                .halign(Align::Center)
                .build();
            main_lbl.add_css_class("lyric-main-text");
            content.append(&main_lbl);

            if let Some(trans) = &group.trans {
                let trans_lbl = Label::builder()
                    .label(trans)
                    .wrap(true)
                    .wrap_mode(pango::WrapMode::WordChar)
                    .justify(Justification::Center)
                    .halign(Align::Center)
                    .build();
                trans_lbl.add_css_class("lyric-trans-text");
                content.append(&trans_lbl);
            }

            let btn = Button::builder()
                .child(&content)
                .focus_on_click(false)
                .build();
            btn.add_css_class("flat");
            btn.add_css_class("lyric-line-btn");

            let time_ms = group.time_ms;
            if let Some(sender) = sender.clone() {
                let page_weak = self.downgrade();
                btn.connect_clicked(move |_| {
                    if let Some(page) = page_weak.upgrade() {
                        page.apply_active_index(idx, true);
                    }
                    let _ = sender.send_blocking(Action::SeekTo(time_ms * 1000));
                });
            }

            lyrics_box.append(&btn);
            buttons.push(btn);
        }

        imp.lyric_groups.replace(groups);
        imp.lyric_buttons.replace(buttons);
        imp.scroll_lyrics_win.vadjustment().set_value(0.0);
    }

    fn reset_comments_state(&self) {
        let imp = self.imp();
        imp.comments_song_id.set(0);
        imp.comments_offset.set(0);
        imp.comments_loading.set(false);
        imp.comments_load_more_btn.replace(None);
        imp.comments_spinner.set_spinning(false);
        imp.comments_status_label.set_visible(false);
        imp.comments_tab_btn.set_label(&gettext("Comments"));
        let box_w = imp.comments_box.get();
        while let Some(child) = box_w.last_child() {
            box_w.remove(&child);
        }
    }

    pub fn load_comments(&self, song_id: u64, offset: u32) {
        let imp = self.imp();
        if song_id == 0 || imp.comments_loading.get() {
            return;
        }
        let Some(sender) = imp.sender.get().cloned() else {
            return;
        };

        imp.comments_loading.set(true);
        if offset == 0 {
            imp.comments_song_id.set(song_id);
            imp.comments_offset.set(0);
            imp.comments_load_more_btn.replace(None);
            let box_w = imp.comments_box.get();
            while let Some(child) = box_w.last_child() {
                box_w.remove(&child);
            }
            imp.comments_status_label.set_visible(false);
            imp.comments_spinner.set_spinning(true);
            imp.comments_scroll.vadjustment().set_value(0.0);
        } else if let Some(btn) = imp.comments_load_more_btn.borrow().as_ref() {
            btn.set_sensitive(false);
            btn.set_label(&gettext("Loading more content..."));
        }

        let page_weak = SendWeakRef::from(self.downgrade());
        let _ = sender.send_blocking(Action::FetchSongComments(
            song_id,
            offset,
            Arc::new(move |res| {
                if let Some(page) = page_weak.upgrade() {
                    page.on_comments_loaded(song_id, offset, res);
                }
            }),
        ));
    }

    fn on_comments_loaded(
        &self,
        song_id: u64,
        offset: u32,
        res: Option<SongCommentsPage>,
    ) {
        let imp = self.imp();
        // 防止切歌后旧请求回包覆盖新歌曲评论
        let cur_id = imp.current_song.borrow().as_ref().map(|s| s.id).unwrap_or(0);
        if cur_id != 0 && cur_id != song_id {
            return;
        }
        imp.comments_loading.set(false);
        imp.comments_spinner.set_spinning(false);

        let comments_box = imp.comments_box.get();
        if let Some(old_btn) = imp.comments_load_more_btn.borrow_mut().take() {
            comments_box.remove(&old_btn);
        }

        let Some(data) = res else {
            if offset == 0 {
                imp.comments_song_id.set(0);
                imp.comments_status_label
                    .set_label(&gettext("Failed to load comments"));
                imp.comments_status_label.set_visible(true);
            }
            return;
        };

        if offset == 0 {
            if data.total > 0 {
                imp.comments_tab_btn.set_label(&format!(
                    "{} ({})",
                    gettext("Comments"),
                    format_compact_count(data.total)
                ));
            } else {
                imp.comments_tab_btn.set_label(&gettext("Comments"));
            }

            if data.hot_comments.is_empty() && data.comments.is_empty() {
                imp.comments_status_label
                    .set_label(&gettext("No comments yet"));
                imp.comments_status_label.set_visible(true);
                return;
            }

            if !data.hot_comments.is_empty() {
                let hot_hdr = Label::builder()
                    .label(&gettext_f(
                        "Hot Comments ({num})",
                        &[("num", &data.hot_comments.len().to_string())],
                    ))
                    .halign(Align::Start)
                    .build();
                hot_hdr.add_css_class("comment-section-title");
                comments_box.append(&hot_hdr);

                for c in &data.hot_comments {
                    comments_box.append(&self.build_comment_card(c, true));
                }
            }

            if !data.comments.is_empty() {
                let latest_hdr = Label::builder()
                    .label(&if data.total > 0 {
                        gettext_f(
                            "Latest Comments ({num})",
                            &[("num", &format_compact_count(data.total))],
                        )
                    } else {
                        gettext("Latest Comments")
                    })
                    .halign(Align::Start)
                    .margin_top(if data.hot_comments.is_empty() { 0 } else { 10 })
                    .build();
                latest_hdr.add_css_class("comment-section-title");
                comments_box.append(&latest_hdr);
            }
        }

        let added = data.comments.len() as u32;
        for c in &data.comments {
            comments_box.append(&self.build_comment_card(c, false));
        }

        let next_offset = offset + added;
        imp.comments_offset.set(next_offset);

        if data.more && added > 0 {
            let more_btn = Button::builder()
                .label(&gettext("Load More Comments"))
                .halign(Align::Center)
                .margin_top(6)
                .focus_on_click(false)
                .build();
            more_btn.add_css_class("lyrics-mode-pill");
            let page_weak = self.downgrade();
            more_btn.connect_clicked(move |_| {
                if let Some(page) = page_weak.upgrade() {
                    let next = page.imp().comments_offset.get();
                    page.load_comments(song_id, next);
                }
            });
            comments_box.append(&more_btn);
            imp.comments_load_more_btn.replace(Some(more_btn));
        }
    }

    fn build_comment_card(&self, comment: &SongComment, is_hot: bool) -> gtk::Box {
        let card = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(12)
            .hexpand(true)
            .build();
        card.add_css_class("comment-card");
        if is_hot {
            card.add_css_class("comment-card-hot");
        }

        let avatar = adw::Avatar::new(34, Some(&comment.user_name), true);
        avatar.set_valign(Align::Start);
        avatar.set_margin_top(2);
        if !comment.avatar_url.is_empty() {
            let mut path = CACHE.clone();
            if comment.user_id != 0 {
                path.push(format!("user-avatar-{}.jpg", comment.user_id));
            } else {
                path.push(format!("comment-avatar-{}.jpg", comment.comment_id));
            }
            if let Ok(texture) = gdk::Texture::from_filename(&path) {
                avatar.set_custom_image(Some(&texture));
            } else if let Some(sender) = self.imp().sender.get() {
                avatar.set_from_net(comment.avatar_url.clone(), path, (68, 68), sender);
            }
        }
        card.append(&avatar);

        let body_col = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(5)
            .hexpand(true)
            .build();

        // Top meta bar: nickname + time/IP + like count
        let meta_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .valign(Align::Center)
            .build();

        let author_lbl = Label::builder()
            .label(&comment.user_name)
            .halign(Align::Start)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(24)
            .build();
        author_lbl.add_css_class("comment-author");
        meta_row.append(&author_lbl);

        let mut meta_parts = Vec::new();
        if !comment.time_str.is_empty() {
            meta_parts.push(comment.time_str.clone());
        }
        if let Some(ip) = &comment.ip_location {
            meta_parts.push(ip.clone());
        }
        if !meta_parts.is_empty() {
            let meta_lbl = Label::builder()
                .label(&meta_parts.join(" · "))
                .halign(Align::Start)
                .hexpand(true)
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            meta_lbl.add_css_class("comment-meta");
            meta_row.append(&meta_lbl);
        } else {
            let spacer = gtk::Box::new(Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            meta_row.append(&spacer);
        }

        if comment.liked_count > 0 {
            let likes_box = gtk::Box::builder()
                .orientation(Orientation::Horizontal)
                .spacing(4)
                .halign(Align::End)
                .valign(Align::Center)
                .build();
            likes_box.add_css_class("comment-likes");
            let icon = Image::builder()
                .icon_name("heart-outline-symbolic")
                .pixel_size(12)
                .build();
            let count_lbl = Label::new(Some(&format_compact_count(comment.liked_count)));
            likes_box.append(&icon);
            likes_box.append(&count_lbl);
            meta_row.append(&likes_box);
        }

        body_col.append(&meta_row);

        let content_lbl = Label::builder()
            .label(&comment.content)
            .xalign(0.0)
            .halign(Align::Fill)
            .hexpand(true)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .build();
        content_lbl.add_css_class("comment-body");
        body_col.append(&content_lbl);

        if let Some(reply) = &comment.be_replied {
            let reply_box = gtk::Box::builder()
                .orientation(Orientation::Vertical)
                .hexpand(true)
                .margin_top(2)
                .build();
            reply_box.add_css_class("comment-reply-box");
            let reply_lbl = Label::builder()
                .label(&format!("@{}：{}", reply.user_name, reply.content))
                .xalign(0.0)
                .halign(Align::Fill)
                .hexpand(true)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .build();
            reply_lbl.add_css_class("comment-reply-text");
            reply_box.append(&reply_lbl);
            body_col.append(&reply_box);
        }

        card.append(&body_col);
        card
    }

    pub fn update_lyrics_highlight(&self, time_ms: u64) {
        let active = {
            let groups = self.imp().lyric_groups.borrow();
            find_active_group_index(&groups, time_ms)
        };
        let Some(idx) = active else {
            return;
        };
        if self.imp().last_active.get() == Some(idx) {
            return;
        }
        let user_scrolling = *self.imp().scrolled.lock().unwrap() > 0;
        self.apply_active_index(idx, !user_scrolling);
    }

    fn apply_active_index(&self, idx: usize, should_scroll: bool) {
        let imp = self.imp();
        let prev = imp.last_active.replace(Some(idx));
        let buttons = imp.lyric_buttons.borrow();
        let len = buttons.len();

        // 仅清理上一句附近 ±4 行，再写入新句附近 ±4 行，避免 O(N) 全表样式重算
        if let Some(old_idx) = prev {
            for i in lyric_neighbor_range(old_idx, len) {
                let btn = &buttons[i];
                btn.remove_css_class("lyric-active");
                btn.remove_css_class("lyric-near");
                btn.remove_css_class("lyric-mid");
            }
        }
        for i in lyric_neighbor_range(idx, len) {
            let btn = &buttons[i];
            btn.remove_css_class("lyric-active");
            btn.remove_css_class("lyric-near");
            btn.remove_css_class("lyric-mid");
            match i.abs_diff(idx) {
                0 => btn.add_css_class("lyric-active"),
                1..=2 => btn.add_css_class("lyric-near"),
                3..=4 => btn.add_css_class("lyric-mid"),
                _ => {}
            }
        }
        if let Some(cur_btn) = buttons.get(idx) {
            if should_scroll {
                self.smooth_scroll_to_button(cur_btn);
            }
        }
    }

    /// 260ms cubic ease-out 平滑滚动，将当前演唱歌词居中至屏幕黄金位置（42% 高度）。
    fn smooth_scroll_to_button(&self, btn: &Button) {
        let imp = self.imp();
        let scroll_win = imp.scroll_lyrics_win.get();
        let lyrics_box = imp.lyrics_box.get();
        let btn_weak = btn.downgrade();
        let box_weak = lyrics_box.downgrade();
        let win_weak = scroll_win.downgrade();
        let anim_gen = imp.scroll_anim_gen.clone();
        let anim_id = anim_gen.get().wrapping_add(1);
        anim_gen.set(anim_id);

        glib::idle_add_local_once(move || {
            if anim_gen.get() != anim_id {
                return;
            }
            let (Some(btn), Some(lbox), Some(sw)) =
                (btn_weak.upgrade(), box_weak.upgrade(), win_weak.upgrade())
            else {
                return;
            };
            let Some(pt) = btn.compute_point(&lbox, &graphene::Point::zero()) else {
                return;
            };
            let vadj = sw.vadjustment();
            let page = vadj.page_size();
            let upper = vadj.upper();
            if page <= 0.0 || upper <= page {
                return;
            }
            let btn_h = btn.height() as f64;
            let margin_top = lbox.margin_top() as f64;
            let target = (pt.y() as f64 + margin_top + btn_h / 2.0 - page * 0.42)
                .clamp(vadj.lower(), upper - page);
            let start = vadj.value();
            if (target - start).abs() < 1.5 {
                vadj.set_value(target);
                return;
            }

            let started = Instant::now();
            const DURATION_SECS: f64 = 0.26;
            let anim_gen_tick = anim_gen.clone();
            sw.add_tick_callback(move |sw, _| {
                if anim_gen_tick.get() != anim_id {
                    return glib::ControlFlow::Break;
                }
                let t = (started.elapsed().as_secs_f64() / DURATION_SECS).clamp(0.0, 1.0);
                // Cubic ease-out
                let eased = 1.0 - (1.0 - t).powi(3);
                let val = start + (target - start) * eased;
                sw.vadjustment().set_value(val);
                if t >= 1.0 {
                    glib::ControlFlow::Break
                } else {
                    glib::ControlFlow::Continue
                }
            });
        });
    }
}

impl Default for PlayListLyricsPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/playlist-lyrics-page.ui")]
    pub struct PlayListLyricsPage {
        #[template_child]
        pub ambient_picture: TemplateChild<Picture>,
        #[template_child]
        pub left_stack: TemplateChild<Stack>,
        #[template_child]
        pub queue_count_label: TemplateChild<Label>,
        #[template_child]
        pub songs_list: TemplateChild<SongListView>,
        #[template_child]
        pub big_cover_box: TemplateChild<Box>,
        #[template_child]
        pub big_cover_image: TemplateChild<Image>,
        #[template_child]
        pub big_title_label: TemplateChild<Label>,
        #[template_child]
        pub big_meta_label: TemplateChild<Label>,
        #[template_child]
        pub mini_track_bar: TemplateChild<Box>,
        #[template_child]
        pub mini_cover_image: TemplateChild<Image>,
        #[template_child]
        pub mini_title_label: TemplateChild<Label>,
        #[template_child]
        pub mini_meta_label: TemplateChild<Label>,
        #[template_child]
        pub lyrics_tab_btn: TemplateChild<ToggleButton>,
        #[template_child]
        pub comments_tab_btn: TemplateChild<ToggleButton>,
        #[template_child]
        pub right_stack: TemplateChild<Stack>,
        #[template_child]
        pub scroll_lyrics_win: TemplateChild<ScrolledWindow>,
        #[template_child]
        pub lyrics_box: TemplateChild<Box>,
        #[template_child]
        pub status_label: TemplateChild<Label>,
        #[template_child]
        pub comments_scroll: TemplateChild<ScrolledWindow>,
        #[template_child]
        pub comments_box: TemplateChild<Box>,
        #[template_child]
        pub comments_spinner: TemplateChild<Spinner>,
        #[template_child]
        pub comments_status_label: TemplateChild<Label>,

        pub(crate) scrolled: Arc<Mutex<usize>>,
        pub(crate) scroll_anim_gen: Rc<Cell<u64>>,
        pub playlist: Rc<RefCell<Vec<SongInfo>>>,
        pub current_song: RefCell<Option<SongInfo>>,
        pub sender: OnceCell<Sender<Action>>,
        pub settings: OnceCell<Settings>,
        pub(crate) lyric_groups: RefCell<Vec<LyricGroup>>,
        pub(crate) lyric_buttons: RefCell<Vec<Button>>,
        pub subscribed: Cell<bool>,
        pub last_active: Cell<Option<usize>>,
        pub loaded_song_id: Cell<u64>,
        pub cover_album_id: Cell<u64>,
        pub comments_song_id: Cell<u64>,
        pub comments_offset: Cell<u32>,
        pub comments_loading: Cell<bool>,
        pub comments_load_more_btn: RefCell<Option<Button>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayListLyricsPage {
        const NAME: &'static str = "PlayListLyricsPage";
        type Type = super::PlayListLyricsPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl PlayListLyricsPage {
        #[template_callback]
        fn locate_button_clicked_cb(&self) {
            let current_id = self
                .obj()
                .root()
                .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                .map(|w| w.current_song_id())
                .unwrap_or(0);
            if !self.songs_list.scroll_to_song(current_id) {
                if let Some(sender) = self.sender.get() {
                    let _ = sender.send_blocking(Action::AddToast(gettext(
                        "Current song is not in this list",
                    )));
                }
            }
        }

        #[template_callback]
        fn cover_clicked_cb(&self) {
            let Some(sender) = self.sender.get() else {
                return;
            };
            if let Some(si) = self.current_song.borrow().clone() {
                if si.album_id != 0 {
                    let songlist = SongList {
                        id: si.album_id,
                        name: si.album,
                        cover_img_url: si.pic_url,
                        author: String::new(),
                        special_type: 0,
                    };
                    let _ = sender.send_blocking(Action::ToAlbumPage(songlist));
                } else {
                    let _ = sender.send_blocking(Action::AddToast(gettext("Album not found!")));
                }
            }
        }

        #[template_callback]
        fn toggle_immersive_cb(&self) {
            let is_artwork = self.left_stack.visible_child_name().as_deref() == Some("artwork");
            if is_artwork {
                self.left_stack.set_visible_child_name("queue");
                self.mini_track_bar.set_visible(true);
            } else {
                self.left_stack.set_visible_child_name("artwork");
                self.mini_track_bar.set_visible(false);
            }
        }

        #[template_callback]
        fn lyrics_tab_toggled_cb(&self, btn: &ToggleButton) {
            if btn.is_active() {
                self.right_stack.set_visible_child_name("lyrics");
            }
        }

        #[template_callback]
        fn comments_tab_toggled_cb(&self, btn: &ToggleButton) {
            if btn.is_active() {
                self.right_stack.set_visible_child_name("comments");
                let song_id = self
                    .current_song
                    .borrow()
                    .as_ref()
                    .map(|s| s.id)
                    .unwrap_or(0);
                if song_id != 0 && self.comments_song_id.get() != song_id {
                    self.obj().load_comments(song_id, 0);
                }
            }
        }
    }

    impl ObjectImpl for PlayListLyricsPage {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();
            ensure_songlist_css();
            obj.setup_scroll_controller();

            let settings = Settings::new(crate::APP_ID);
            settings.connect_changed(
                Some("custom-bg-opacity"),
                clone!(
                    #[weak(rename_to = page)]
                    obj,
                    move |_, _| {
                        page.refresh_background();
                    }
                ),
            );
            let _ = self.settings.set(settings);
            obj.refresh_background();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(Vec::new);
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, _value: &Value, pspec: &ParamSpec) {
            pspec.name();
            unimplemented!()
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            pspec.name();
            unimplemented!()
        }
    }
    impl WidgetImpl for PlayListLyricsPage {}
    impl BinImpl for PlayListLyricsPage {}
}

#[cfg(test)]
mod tests {
    use super::{
        find_active_group_index, format_compact_count, group_lyrics_by_timestamp,
        lyric_neighbor_range,
    };

    #[test]
    fn test_lyric_neighbor_range() {
        assert_eq!(lyric_neighbor_range(0, 0), 0..0);
        assert_eq!(lyric_neighbor_range(0, 20), 0..5);
        assert_eq!(lyric_neighbor_range(6, 20), 2..11);
        assert_eq!(lyric_neighbor_range(18, 20), 14..20);
    }

    #[test]
    fn test_format_compact_count() {
        assert_eq!(format_compact_count(0), "0");
        assert_eq!(format_compact_count(999), "999");
        assert_eq!(format_compact_count(12_345), "1.2万");
        assert_eq!(format_compact_count(150_000_000), "1.5亿");
    }

    #[test]
    fn test_group_lyrics_and_find_active() {
        let lyrics = vec![
            (1_000, "line1\n".to_string()),
            (3_000, "line2\n".to_string()),
            (3_000, "line2-trans\n".to_string()),
            (6_000, "   \n".to_string()),
            (8_000, "line3\n".to_string()),
        ];
        let groups = group_lyrics_by_timestamp(&lyrics);
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0].main, "line1");
        assert_eq!(groups[0].trans, None);
        assert_eq!(groups[1].main, "line2");
        assert_eq!(groups[1].trans.as_deref(), Some("line2-trans"));
        assert_eq!(groups[2].time_ms, 8_000);

        assert_eq!(find_active_group_index(&groups, 500), None);
        assert_eq!(find_active_group_index(&groups, 1_500), Some(0));
        assert_eq!(find_active_group_index(&groups, 3_500), Some(1));
        assert_eq!(find_active_group_index(&groups, 9_999), Some(2));
        assert_eq!(find_active_group_index(&[], 1_000), None);
    }
}
