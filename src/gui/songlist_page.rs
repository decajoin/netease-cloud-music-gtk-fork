//
// songlist_page.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use async_channel::Sender;
use chrono::{TimeZone, Utc};
use gettextrs::gettext;
use gio::Settings;
use glib::{ParamSpec, ParamSpecBoolean, SendWeakRef, Value, clone};
pub(crate) use gtk::{CompositeTemplate, gdk, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::SongList;
use once_cell::sync::{Lazy, OnceCell};

use crate::{
    application::Action,
    gui::songlist_view::{SongListView, ensure_songlist_css},
    model::{DiscoverSubPage, SongListDetail},
    path::CACHE,
    utils::*,
};
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::Arc,
};

glib::wrapper! {
    pub struct SonglistPage(ObjectSubclass<imp::SonglistPage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl SonglistPage {
    pub fn new() -> Self {
        let songlist_page: SonglistPage = glib::Object::new();
        setup_ellipsis_tooltip(&songlist_page.imp().title_label.get());
        songlist_page
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
    }

    pub fn focus_search(&self) -> bool {
        let entry = self.imp().search_entry.get();
        if entry.is_visible() {
            entry.grab_focus();
            true
        } else {
            false
        }
    }

    pub fn refresh_background(&self) {
        let imp = self.imp();
        let Some(settings) = imp.settings.get() else {
            return;
        };
        let bg_path = settings.string("custom-bg-path");
        let opacity = settings.double("custom-bg-opacity").clamp(0.0, 1.0);
        imp.ambient_picture.set_opacity(opacity);
        let path = Path::new(bg_path.as_str());
        if !bg_path.is_empty() && path.is_file() {
            if let Ok(texture) = gdk::Texture::from_filename(path) {
                imp.custom_bg_picture.set_paintable(Some(&texture));
                imp.custom_bg_picture.set_opacity(opacity);
                imp.custom_bg_box.set_visible(true);
                imp.ambient_box.set_visible(false);
                return;
            }
        }
        imp.custom_bg_picture.set_paintable(Option::<&gdk::Texture>::None);
        imp.custom_bg_box.set_visible(false);
        imp.ambient_box.set_visible(true);
    }

    fn apply_cover_from_file(&self, path: &Path) {
        let imp = self.imp();
        if let Ok(texture) = gdk::Texture::from_filename(path) {
            imp.cover_image.set_paintable(Some(&texture));
            imp.cover_stack.set_visible_child_name("image");
        }
        if let Some(blurred) = make_blurred_ambient_texture(path) {
            imp.ambient_picture.set_paintable(Some(&blurred));
        }
    }

    pub fn init_songlist_info(&self, songlist: &SongList, is_album: bool, is_logined: bool) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        imp.songlist.replace(Some(songlist.to_owned()));

        if is_album {
            imp.time_label.set_visible(true);
        } else {
            imp.time_label.set_visible(false);
        }

        if !songlist.author.is_empty() {
            imp.author_label.set_label(&songlist.author);
            imp.author_label.set_visible(true);
        } else {
            imp.author_label.set_visible(false);
        }
        imp.play_count_pill.set_visible(false);

        // 判断是否显示收藏按钮（「我喜欢的音乐」special_type == 5 隐藏收藏歌单按钮）
        let like_button = imp.like_button.get();
        if is_logined {
            like_button.set_visible(songlist.special_type != 5);
            imp.songs_list.set_property("no-act-like", false);
        } else {
            like_button.set_visible(false);
            imp.songs_list.set_property("no-act-like", true);
        }

        // 设置封面图与自动氛围背景
        imp.cover_stack.set_visible_child_name("placeholder");
        imp.cover_image.set_paintable(Option::<&gdk::Texture>::None);
        imp.ambient_picture.set_paintable(Option::<&gdk::Texture>::None);
        let mut path = CACHE.clone();
        path.push(format!("{}-songlist.jpg", songlist.id));
        if path.exists() {
            self.apply_cover_from_file(&path);
        } else if !songlist.cover_img_url.is_empty() {
            let page_weak = SendWeakRef::from(self.downgrade());
            let path_cb = path.clone();
            let _ = sender.send_blocking(Action::DownloadImage(
                songlist.cover_img_url.to_owned(),
                path,
                320,
                320,
                Some(Arc::new(move |_| {
                    if let Some(page) = page_weak.upgrade() {
                        page.apply_cover_from_file(&path_cb);
                    }
                })),
            ));
        }

        // 设置标题
        let title = imp.title_label.get();
        title.set_label(&songlist.name);

        imp.num_label
            .get()
            .set_label(&gettext_f("{num} songs", &[("num", "0")]));
        self.set_property("like", false);

        imp.base_num_text.borrow_mut().clear();
        imp.favs_count.set(0);
        imp.owned_editable.set(false);
        imp.rename_button.set_visible(false);
        imp.delete_button.set_visible(false);
        imp.songs_list.set_custom_remove(false, None);
        imp.songs_list.set_property("no-act-remove", true);
        imp.search_entry.set_text("");
        imp.songs_list.set_filter_text("");
        imp.songs_list.clear_list();
        self.refresh_background();
        // 页面创建时为加载态，列表填充完成后由 init_songlist 关闭
        self.set_property("loading", true);
    }

    /// 标记当前页面为用户自建可管理歌单（非「我喜欢的音乐」），开启重命名、删除歌单与单曲移除能力。
    pub fn set_owned_editable(&self, owned: bool) {
        let imp = self.imp();
        imp.owned_editable.set(owned);
        imp.rename_button.set_visible(owned);
        imp.delete_button.set_visible(owned);
        if owned {
            // 自建歌单无需显示“收藏他人歌单”红心按钮
            imp.like_button.set_visible(false);
            let remove_tip = gettext("Remove from playlist");
            imp.songs_list.set_custom_remove(true, Some(&remove_tip));
            imp.songs_list.set_property("no-act-remove", false);
        } else {
            imp.songs_list.set_custom_remove(false, None);
            imp.songs_list.set_property("no-act-remove", true);
        }
    }

    pub fn update_title_after_rename(&self, new_name: &str) {
        let imp = self.imp();
        imp.title_label.set_label(new_name);
        if let Some(sl) = imp.songlist.borrow_mut().as_mut() {
            sl.name = new_name.to_string();
        }
    }

    pub fn on_song_removed(&self, song_id: u64) {
        let imp = self.imp();
        if let Some(new_total) = imp.songs_list.remove_song_by_id(song_id) {
            let favs = imp.favs_count.get();
            let base = format!(
                "{} · {}",
                gettext_f("{num} songs", &[("num", &new_total.to_string())]),
                gettext_f("{num} favs", &[("num", &favs.to_string())])
            );
            imp.base_num_text.replace(base);
            self.apply_filter();
        }
    }

    pub fn init_songlist(&self, detail: &SongListDetail, likes: &[bool]) {
        let imp = self.imp();
        let songs_list = imp.songs_list.get();

        let sis = &mut detail.sis().clone();

        let base_num_text = match detail {
            SongListDetail::Album(detail, dy) => {
                self.set_property("like", dy.is_sub);
                imp.songs_list.set_property("no-act-album", true);
                imp.songs_list.set_property("no-act-remove", true);
                imp.page_type.replace(Some(DiscoverSubPage::Album));
                if let Some(dt) = Utc.timestamp_millis_opt(detail.publish_time as i64).single() {
                    imp.time_label.set_label(&dt.format("%Y-%m-%d").to_string());
                    imp.time_label.set_visible(true);
                }

                format!(
                    "{} · {}",
                    gettext_f("{num} songs", &[("num", &sis.len().to_string())]),
                    gettext_f("{num} favs", &[("num", &dy.sub_count.to_string())])
                )
            }
            SongListDetail::PlayList(pl_detail, dy) => {
                self.set_property("like", dy.subscribed);
                imp.favs_count.set(dy.booked_count);
                imp.songs_list.set_property("no-act-album", false);
                let owned = imp.owned_editable.get();
                imp.songs_list.set_property("no-act-remove", !owned);
                if owned {
                    imp.like_button.set_visible(false);
                }
                imp.page_type.replace(Some(DiscoverSubPage::SongList));

                if pl_detail.create_time > 0 {
                    if let Some(dt) = Utc
                        .timestamp_millis_opt(pl_detail.create_time as i64)
                        .single()
                    {
                        let date_str = dt.format("%Y-%m-%d").to_string();
                        imp.time_label
                            .set_label(&gettext_f("Created {date}", &[("date", &date_str)]));
                        imp.time_label.set_visible(true);
                    }
                }

                if dy.play_count > 0 {
                    imp.play_count_label
                        .set_label(&format_play_count(dy.play_count));
                    imp.play_count_pill.set_visible(true);
                }

                // 若初始未拿到封面但详情里有封面链接，则补拉一次
                if imp.cover_stack.visible_child_name().as_deref() != Some("image")
                    && !pl_detail.cover_img_url.is_empty()
                {
                    let mut path = CACHE.clone();
                    path.push(format!("{}-songlist.jpg", pl_detail.id));
                    if path.exists() {
                        self.apply_cover_from_file(&path);
                    } else if let Some(sender) = imp.sender.get() {
                        let page_weak = SendWeakRef::from(self.downgrade());
                        let path_cb = path.clone();
                        let _ = sender.send_blocking(Action::DownloadImage(
                            pl_detail.cover_img_url.clone(),
                            path,
                            320,
                            320,
                            Some(Arc::new(move |_| {
                                if let Some(page) = page_weak.upgrade() {
                                    page.apply_cover_from_file(&path_cb);
                                }
                            })),
                        ));
                    }
                }

                format!(
                    "{} · {}",
                    gettext_f("{num} songs", &[("num", &sis.len().to_string())]),
                    gettext_f("{num} favs", &[("num", &dy.booked_count.to_string())])
                )
            }
            SongListDetail::Radio(detail) => {
                imp.songs_list.set_property("no-act-album", true);
                imp.songs_list.set_property("no-act-like", true);
                imp.songs_list.set_property("no-act-remove", true);
                // 电台页不支持收藏，隐藏收藏按钮
                imp.like_button.get().set_visible(false);
                imp.page_type.replace(Some(DiscoverSubPage::Radio));
                for si in sis.iter_mut() {
                    if let Ok(date) = si.album.parse() {
                        let dt = Utc.timestamp_millis_opt(date).unwrap();
                        let dt = dt.format("%Y-%m-%d");
                        si.album = dt.to_string();
                    } else {
                        si.album = "未知".to_string();
                    }
                }
                // 缓存电台节目列表，供点击排序按钮时本地反转重渲染
                imp.radio_songs.replace(sis.clone());
                imp.radio_asc.set(false);
                // 默认按“最新优先”展示，并据此设置按钮提示
                let sort_btn = imp.sort_button.get();
                sort_btn.set_active(false);
                sort_btn.set_tooltip_text(Some(&gettext("Switch to oldest first")));
                gettext_f("Total {num} issues", &[("num", &detail.len().to_string())])
            }
        };
        imp.base_num_text.replace(base_num_text.clone());
        imp.num_label.set_label(&base_num_text);

        let sender = imp.sender.get().unwrap();
        songs_list.set_sender(sender.clone());
        if matches!(detail, SongListDetail::Radio(_)) {
            self.render_radio();
        } else {
            songs_list.init_new_list(sis, likes);
            self.apply_filter();
        }
        imp.sort_button
            .get()
            .set_visible(matches!(detail, SongListDetail::Radio(_)));

        // 订阅窗口当前播放歌曲与收藏状态变化，使音柱与红心实时同步。
        if let Some(window) = self
            .root()
            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
        {
            if !imp.subscribed.get() {
                imp.subscribed.set(true);
                let songs_list_weak = songs_list.downgrade();
                window.connect_local("current-song-changed", false, move |args| {
                    let id = args[1].get::<u64>().unwrap_or(0);
                    if let Some(songs_list) = songs_list_weak.upgrade() {
                        songs_list.update_playing_song(id);
                    }
                    None
                });
                let songs_list_weak = songs_list.downgrade();
                window.connect_local("song-like-changed", false, move |args| {
                    let id = args[1].get::<u64>().unwrap_or(0);
                    let liked = args[2].get::<bool>().unwrap_or(false);
                    if let Some(songs_list) = songs_list_weak.upgrade() {
                        songs_list.update_song_like(id, liked);
                    }
                    None
                });
            }
            songs_list.update_playing_song(window.current_song_id());
        }
        // 列表已填充，关闭加载动画
        self.set_property("loading", false);
    }

    // 依据当前排序状态重渲染电台节目列表（最早优先时反转缓存的列表）
    fn render_radio(&self) {
        let imp = self.imp();
        let mut sis = imp.radio_songs.borrow().clone();
        if imp.radio_asc.get() {
            sis.reverse();
        }
        let likes = vec![false; sis.len()];
        imp.songs_list.clear_list();
        imp.songs_list.init_new_list(&sis, &likes);
        self.apply_filter();
        if let Some(window) = self
            .root()
            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
        {
            imp.songs_list.update_playing_song(window.current_song_id());
        }
    }

    fn apply_filter(&self) {
        let imp = self.imp();
        let text = imp.search_entry.text();
        let (matched, total) = imp.songs_list.set_filter_text(&text);
        if text.trim().is_empty() {
            let base = imp.base_num_text.borrow();
            if !base.is_empty() {
                imp.num_label.set_label(&base);
            }
        } else {
            imp.num_label.set_label(&gettext_f(
                "Matched {matched} / {total} songs",
                &[
                    ("matched", &matched.to_string()),
                    ("total", &total.to_string()),
                ],
            ));
        }
    }
}

impl Default for SonglistPage {
    fn default() -> Self {
        Self::new()
    }
}

/// 格式化歌单播放量（万 / 亿紧凑展示）
pub(crate) fn format_play_count(count: u64) -> String {
    if count >= 100_000_000 {
        format!("{:.1}亿", count as f64 / 100_000_000.0)
    } else if count >= 100_000 {
        format!("{}万", count / 10_000)
    } else if count >= 10_000 {
        format!("{:.1}万", count as f64 / 10_000.0)
    } else {
        count.to_string()
    }
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/songlist-page.ui")]
    pub struct SonglistPage {
        #[template_child(id = "ambient_box")]
        pub ambient_box: TemplateChild<Overlay>,
        #[template_child(id = "ambient_picture")]
        pub ambient_picture: TemplateChild<Picture>,
        #[template_child(id = "custom_bg_box")]
        pub custom_bg_box: TemplateChild<Overlay>,
        #[template_child(id = "custom_bg_picture")]
        pub custom_bg_picture: TemplateChild<Picture>,
        #[template_child(id = "cover_stack")]
        pub cover_stack: TemplateChild<Stack>,
        #[template_child(id = "cover_image")]
        pub cover_image: TemplateChild<Image>,
        #[template_child(id = "play_count_pill")]
        pub play_count_pill: TemplateChild<Box>,
        #[template_child(id = "play_count_label")]
        pub play_count_label: TemplateChild<Label>,
        #[template_child(id = "title_label")]
        pub title_label: TemplateChild<Label>,
        #[template_child(id = "author_label")]
        pub author_label: TemplateChild<Label>,
        #[template_child(id = "time_label")]
        pub time_label: TemplateChild<Label>,
        #[template_child(id = "num_label")]
        pub num_label: TemplateChild<Label>,
        #[template_child(id = "play_button")]
        pub play_button: TemplateChild<Button>,
        #[template_child(id = "like_button")]
        pub like_button: TemplateChild<Button>,
        #[template_child(id = "rename_button")]
        pub rename_button: TemplateChild<Button>,
        #[template_child(id = "delete_button")]
        pub delete_button: TemplateChild<Button>,

        #[template_child(id = "songs_list")]
        pub songs_list: TemplateChild<SongListView>,

        // 用于切换电台节目排序的圆形切换按钮
        #[template_child(id = "sort_button")]
        pub sort_button: TemplateChild<ToggleButton>,

        #[template_child(id = "search_entry")]
        pub search_entry: TemplateChild<SearchEntry>,

        // 列表加载时的居中旋转指示器
        #[template_child(id = "loading_spinner")]
        pub loading_spinner: TemplateChild<Spinner>,

        pub songlist: Rc<RefCell<Option<SongList>>>,
        pub page_type: Rc<RefCell<Option<DiscoverSubPage>>>,
        pub base_num_text: RefCell<String>,

        pub sender: OnceCell<Sender<Action>>,
        pub settings: OnceCell<Settings>,

        pub subscribed: Cell<bool>,
        pub owned_editable: Cell<bool>,
        pub favs_count: Cell<u64>,
        like: Cell<bool>,
        loading: Cell<bool>,

        // 电台节目排序状态：缓存已加载的节目列表与当前顺序
        // （false=最新优先，true=最早优先），以便本地反转而无需重新请求接口
        pub radio_songs: Rc<RefCell<Vec<ncm_api::SongInfo>>>,
        pub radio_asc: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SonglistPage {
        const NAME: &'static str = "SonglistPage";
        type Type = super::SonglistPage;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl SonglistPage {
        #[template_callback]
        fn play_button_clicked_cb(&self) {
            let sender = self.sender.get().unwrap();
            let playlist = self.songs_list.get_visible_songinfo_list();
            if !playlist.is_empty() {
                sender
                    .send_blocking(Action::AddPlayList(playlist, true))
                    .unwrap();
            } else {
                sender
                    .send_blocking(Action::AddToast(gettext("This is an empty song list！")))
                    .unwrap();
            }
        }

        #[template_callback]
        fn search_changed_cb(&self) {
            self.obj().apply_filter();
        }

        #[template_callback]
        fn stop_search_cb(&self) {
            self.search_entry.set_text("");
        }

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
        fn sort_button_clicked_cb(&self) {
            let asc = !self.radio_asc.get();
            self.radio_asc.set(asc);
            let btn = self.sort_button.get();
            if asc {
                btn.set_tooltip_text(Some(&gettext("Switch to newest first")));
            } else {
                btn.set_tooltip_text(Some(&gettext("Switch to oldest first")));
            }
            btn.set_active(asc);
            self.obj().render_radio();
        }

        #[template_callback]
        fn rename_button_clicked_cb(&self) {
            let Some(songlist) = self.songlist.borrow().clone() else {
                return;
            };
            let Some(window) = self
                .obj()
                .root()
                .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
            else {
                return;
            };
            let page_weak = self.obj().downgrade();
            window.show_rename_playlist_dialog(
                songlist.id,
                songlist.name,
                Rc::new(move |new_name| {
                    if let Some(page) = page_weak.upgrade() {
                        page.update_title_after_rename(&new_name);
                    }
                }),
            );
        }

        #[template_callback]
        fn delete_button_clicked_cb(&self) {
            let Some(songlist) = self.songlist.borrow().clone() else {
                return;
            };
            let Some(window) = self
                .obj()
                .root()
                .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
            else {
                return;
            };
            window.show_delete_playlist_dialog(songlist.id, songlist.name);
        }

        #[template_callback]
        fn like_button_clicked_cb(&self) {
            let page_type = &*self.page_type.borrow();
            if let Some(pt) = page_type {
                let sender = self.sender.get().unwrap();
                if let Some(songlist) = &*self.songlist.borrow() {
                    let s = glib::SendWeakRef::from(self.obj().downgrade());
                    let like = self.like.get();
                    let cb = Arc::new(move |_| {
                        if let Some(s) = s.upgrade() {
                            s.set_property("like", !like);
                        }
                    });
                    match pt {
                        DiscoverSubPage::SongList => sender
                            .send_blocking(Action::LikeSongList(songlist.id, !like, Some(cb)))
                            .unwrap(),
                        DiscoverSubPage::Album => sender
                            .send_blocking(Action::LikeAlbum(songlist.id, !like, Some(cb)))
                            .unwrap(),
                        DiscoverSubPage::Radio => sender
                            .send_blocking(Action::AddToast(gettext(
                                "Favorite radio stations are not supported!",
                            )))
                            .unwrap(),
                    }
                }
            }
        }
    }

    impl ObjectImpl for SonglistPage {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
            let obj = self.obj();
            self.songs_list.set_property("play-from-list", true);
            self.songs_list.connect_remove_requested(clone!(
                #[weak(rename_to = page)]
                obj,
                move |row| {
                    let imp = page.imp();
                    if !imp.owned_editable.get() {
                        return;
                    }
                    let Some(playlist_id) = imp.songlist.borrow().as_ref().map(|s| s.id) else {
                        return;
                    };
                    let Some(si) = row.get_song_info() else {
                        return;
                    };
                    let Some(sender) = imp.sender.get() else {
                        return;
                    };
                    let song_id = si.id;
                    let page_weak = SendWeakRef::from(page.downgrade());
                    let _ = sender.send_blocking(Action::RemoveSongFromUserPlaylist(
                        playlist_id,
                        si,
                        Arc::new(move |ok| {
                            if ok {
                                if let Some(p) = page_weak.upgrade() {
                                    p.on_song_removed(song_id);
                                }
                            }
                        }),
                    ));
                }
            ));

            let settings = Settings::new(crate::APP_ID);
            settings.connect_changed(
                Some("custom-bg-path"),
                clone!(
                    #[weak(rename_to = page)]
                    obj,
                    move |_, _| {
                        page.refresh_background();
                    }
                ),
            );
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

            self.sort_button
                .get()
                .bind_property("active", &self.sort_button.get(), "icon_name")
                .transform_to(|_, active: bool| {
                    Some(
                        (if active {
                            "view-sort-ascending-symbolic"
                        } else {
                            "view-sort-descending-symbolic"
                        })
                        .to_string(),
                    )
                })
                .sync_create()
                .build();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("like").readwrite().build(),
                    ParamSpecBoolean::builder("loading").readwrite().build(),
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
                "loading" => {
                    let loading = value.get().expect("The value needs to be of type `bool`.");
                    self.loading.replace(loading);
                    self.loading_spinner.get().set_spinning(loading);
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "like" => self.like.get().to_value(),
                "loading" => self.loading.get().to_value(),
                _ => unimplemented!(),
            }
        }
    }
    impl WidgetImpl for SonglistPage {}
    impl BoxImpl for SonglistPage {}
}

#[cfg(test)]
mod tests {
    use super::format_play_count;

    #[test]
    fn test_format_play_count() {
        assert_eq!(format_play_count(999), "999");
        assert_eq!(format_play_count(9_999), "9999");
        assert_eq!(format_play_count(32_162), "3.2万");
        assert_eq!(format_play_count(125_000), "12万");
        assert_eq!(format_play_count(150_000_000), "1.5亿");
    }
}
