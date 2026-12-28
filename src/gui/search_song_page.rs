//
// search_song_page.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use async_channel::Sender;
use glib::{
    ParamSpec, ParamSpecBoolean, ParamSpecEnum, ParamSpecInt, ParamSpecString, Value, clone,
};
pub(crate) use gtk::{CompositeTemplate, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::SongInfo;
use once_cell::sync::{Lazy, OnceCell};

use crate::{
    application::Action,
    gui::songlist_view::{SongListView, ensure_songlist_css},
    model::{SearchResult, SearchType},
    utils::*,
};
use gettextrs::gettext;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

glib::wrapper! {
    pub struct SearchSongPage(ObjectSubclass<imp::SearchSongPage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable,gtk::ConstraintTarget, gtk::Orientable;
}

impl SearchSongPage {
    pub fn new() -> Self {
        let page: SearchSongPage = glib::Object::new();
        setup_ellipsis_tooltip(&page.imp().title_label.get());
        page
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
    }

    pub fn focus_search(&self) -> bool {
        let imp = self.imp();
        if imp.title_clamp.is_visible() {
            imp.search_entry.grab_focus();
            true
        } else {
            false
        }
    }

    pub fn set_singer_id(&self, singer_id: u64) {
        self.imp().singer_id.set(singer_id);
    }

    pub fn init_page(&self, keyword: &str, search_type: SearchType) {
        let imp = self.imp();
        imp.playlist.replace(Vec::new());
        imp.singer_id.set(0);
        imp.has_more.set(true);
        imp.songs_list.set_property("no-act-remove", true);
        let title_clamp = imp.title_clamp.get();
        match search_type {
            SearchType::DailyRec
            | SearchType::Heartbeat
            | SearchType::CloudDisk
            | SearchType::SingerSongs
            | SearchType::Song
            | SearchType::Lyrics => {
                title_clamp.set_visible(true);
                imp.title_label.set_label(keyword);
            }
            _ => {
                title_clamp.set_visible(false);
            }
        }
        match search_type {
            SearchType::CloudDisk | SearchType::Radio => {
                imp.songs_list.set_property("no-act-like", true);
                imp.songs_list.set_property("no-act-album", true);
            }
            _ => {
                imp.songs_list.set_property("no-act-like", false);
                imp.songs_list.set_property("no-act-album", false);
            }
        }
        let play_from_list = matches!(
            search_type,
            SearchType::DailyRec
                | SearchType::Heartbeat
                | SearchType::CloudDisk
                | SearchType::SingerSongs
                | SearchType::Song
                | SearchType::Lyrics
        );
        imp.songs_list.set_property("play-from-list", play_from_list);

        self.set_property("offset", 0);
        self.set_property("keyword", keyword);
        self.set_property("search-type", search_type);

        imp.num_label.set_label("");
        imp.empty_label.set_visible(false);
        imp.search_entry.set_text("");
        imp.songs_list.set_filter_text("");
        imp.songs_list.get().clear_list();

        // 每日推荐/收藏单曲/云盘音乐/歌手作品/单曲歌词搜索页均显示加载动画
        let show_loading = matches!(
            search_type,
            SearchType::DailyRec
                | SearchType::Heartbeat
                | SearchType::CloudDisk
                | SearchType::SingerSongs
                | SearchType::Song
                | SearchType::Lyrics
        );
        self.set_property("loading", show_loading);
    }

    pub fn update_songs(&self, sis: &[SongInfo], likes: &[bool]) {
        // 首屏填充完成后隐藏加载动画
        self.set_property("loading", false);
        if sis.len() < 50 {
            self.imp().has_more.set(false);
        }
        self.set_property("update", true);
        let offset = self.property::<i32>("offset") + sis.len() as i32;
        self.set_property("offset", offset);
        let imp = self.imp();
        let mut playlist = Clone::clone(&sis).to_vec();
        (*imp.playlist).borrow_mut().append(&mut playlist);
        imp.num_label
            .get()
            .set_label(&gettext_f("{num} songs", &[("num", &offset.to_string())]));
        imp.empty_label.set_visible(offset == 0);

        let sender = imp.sender.get().unwrap();
        let songs_list = imp.songs_list.get();
        songs_list.set_sender(sender.clone());

        songs_list.init_new_list(sis, likes);
        self.apply_filter();

        // 订阅窗口当前播放歌曲与收藏状态变化，使 ▶️ 与红心实时同步。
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
    }

    fn apply_filter(&self) {
        let imp = self.imp();
        let text = imp.search_entry.text();
        let (matched, total) = imp.songs_list.set_filter_text(&text);
        if text.trim().is_empty() {
            let offset = self.property::<i32>("offset");
            imp.num_label
                .get()
                .set_label(&gettext_f("{num} songs", &[("num", &offset.to_string())]));
        } else {
            imp.num_label.get().set_label(&gettext_f(
                "Matched {matched} / {total} songs",
                &[
                    ("matched", &matched.to_string()),
                    ("total", &total.to_string()),
                ],
            ));
        }
    }
}

impl Default for SearchSongPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/search-song-page.ui")]
    pub struct SearchSongPage {
        #[template_child]
        pub title_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub num_label: TemplateChild<Label>,
        #[template_child(id = "search_entry")]
        pub search_entry: TemplateChild<SearchEntry>,

        #[template_child(id = "songs_list")]
        pub songs_list: TemplateChild<SongListView>,
        #[template_child(id = "loading_spinner")]
        pub loading_spinner: TemplateChild<Spinner>,
        #[template_child(id = "empty_label")]
        pub empty_label: TemplateChild<Label>,
        update: Cell<bool>,
        loading: Cell<bool>,
        pub subscribed: Cell<bool>,
        pub singer_id: Cell<u64>,
        pub has_more: Cell<bool>,
        offset: Cell<i32>,
        keyword: RefCell<String>,
        search_type: Cell<SearchType>,

        pub playlist: Rc<RefCell<Vec<SongInfo>>>,
        pub sender: OnceCell<Sender<Action>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SearchSongPage {
        const NAME: &'static str = "SearchSongPage";
        type Type = super::SearchSongPage;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SearchSongPage {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
            let obj = self.obj();

            // 加载状态由 set_property("loading") 直接驱动 Spinner 的旋转显示，
            // 不依赖属性绑定，避免手动 set_property 未触发 notify 导致动画不刷新。

            self.songs_list
                .imp()
                .scroll_win
                .connect_edge_overshot(clone!(
                    #[weak(rename_to = s)]
                    obj,
                    move |_, pos| {
                        s.scrolled_edge_cb(pos);
                    }
                ));
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("update").build(),
                    ParamSpecBoolean::builder("loading").build(),
                    ParamSpecInt::builder("offset").build(),
                    ParamSpecString::builder("keyword").build(),
                    ParamSpecEnum::builder::<SearchType>("search-type")
                        .explicit_notify()
                        .build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "update" => {
                    let update = value.get().expect("The value needs to be of type `bool`.");
                    self.update.replace(update);
                }
                "loading" => {
                    let loading = value.get().expect("The value needs to be of type `bool`.");
                    self.loading.replace(loading);
                    self.loading_spinner.get().set_spinning(loading);
                }
                "offset" => {
                    let offset = value.get().expect("The value needs to be of type `i32`.");
                    self.offset.replace(offset);
                }
                "keyword" => {
                    let keyword = value.get().unwrap();
                    self.keyword.replace(keyword);
                }
                "search-type" => {
                    let input_type = value
                        .get()
                        .expect("The value needs to be of type `SearchType`.");
                    self.search_type.replace(input_type);
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "update" => self.update.get().to_value(),
                "loading" => self.loading.get().to_value(),
                "offset" => self.offset.get().to_value(),
                "keyword" => self.keyword.borrow().to_value(),
                "search-type" => self.search_type.get().to_value(),
                _ => unimplemented!(),
            }
        }
    }
    impl WidgetImpl for SearchSongPage {}
    impl BoxImpl for SearchSongPage {}
}

#[gtk::template_callbacks]
impl SearchSongPage {
    #[template_callback]
    fn scrolled_edge_cb(&self, position: PositionType) {
        let search_type = self.property::<SearchType>("search-type");
        match search_type {
            SearchType::DailyRec | SearchType::Heartbeat | SearchType::CloudDisk => return,
            _ => (),
        }
        let offset = self.property::<i32>("offset");
        if self.property("update") && self.imp().has_more.get() && offset > 0 && offset % 50 == 0 {
            let sender = self.imp().sender.get().unwrap();
            if position == gtk::PositionType::Bottom {
                let query = if search_type == SearchType::SingerSongs {
                    let id = self.imp().singer_id.get();
                    if id == 0 {
                        return;
                    }
                    id.to_string()
                } else {
                    self.property::<String>("keyword")
                };
                self.set_property("update", false);
                let s = glib::SendWeakRef::from(self.downgrade());
                sender
                    .send_blocking(Action::Search(
                        query,
                        search_type,
                        offset as u16,
                        50,
                        Arc::new(move |sis| {
                            if let Some(s) = s.upgrade() {
                                if let SearchResult::Songs(sis, likes) = sis {
                                    s.update_songs(&sis, &likes);
                                }
                            }
                        }),
                    ))
                    .unwrap_or(());
                sender
                    .send_blocking(Action::AddToast(gettext("Loading more content...")))
                    .unwrap();
            }
        }
    }

    #[template_callback]
    fn search_changed_cb(&self) {
        self.apply_filter();
    }

    #[template_callback]
    fn stop_search_cb(&self) {
        self.imp().search_entry.set_text("");
    }

    #[template_callback]
    fn locate_button_clicked_cb(&self) {
        let current_id = self
            .root()
            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
            .map(|w| w.current_song_id())
            .unwrap_or(0);
        if !self.imp().songs_list.scroll_to_song(current_id) {
            if let Some(sender) = self.imp().sender.get() {
                let _ = sender.send_blocking(Action::AddToast(gettext(
                    "Current song is not in this list",
                )));
            }
        }
    }

    #[template_callback]
    fn play_button_clicked_cb(&self) {
        let sender = self.imp().sender.get().unwrap();
        let playlist = self.imp().songs_list.get_visible_songinfo_list();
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
}
