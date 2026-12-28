//
// play_record_page.rs
// Copyright (C) 2026
// Distributed under terms of the GPL-3.0-or-later license.
//
use async_channel::Sender;
use gettextrs::gettext;
use glib::{ParamSpec, ParamSpecBoolean, Value};
pub(crate) use gtk::{CompositeTemplate, glib, prelude::*, subclass::prelude::*, *};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    sync::Arc,
};

use crate::{
    application::Action,
    gui::songlist_view::{SongListView, ensure_songlist_css},
    ncmapi::{PlayRecordItem, PlayRecordType},
    utils::*,
};

glib::wrapper! {
    pub struct PlayRecordPage(ObjectSubclass<imp::PlayRecordPage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl PlayRecordPage {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        let _ = self.imp().sender.set(sender.clone());
        self.imp().songs_list.set_sender(sender);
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

    pub fn load_record(&self, record_type: PlayRecordType, force: bool) {
        let imp = self.imp();
        imp.current_type.set(record_type);

        if !force {
            let cached = match record_type {
                PlayRecordType::Week => imp.week_cache.borrow().clone(),
                PlayRecordType::AllTime => imp.all_cache.borrow().clone(),
            };
            if let Some((items, likes)) = cached {
                self.render_items(&items, &likes);
                return;
            }
        }

        imp.empty_label.set_visible(false);
        imp.songs_list.clear_list();
        imp.num_label
            .set_label(&gettext_f("{num} songs", &[("num", "0")]));
        self.set_property("loading", true);

        let Some(sender) = imp.sender.get() else {
            self.set_property("loading", false);
            return;
        };
        let page_weak = glib::SendWeakRef::from(self.downgrade());
        let _ = sender.send_blocking(Action::FetchPlayRecord(
            record_type,
            Arc::new(move |result| {
                if let Some(page) = page_weak.upgrade() {
                    page.on_record_loaded(record_type, result);
                }
            }),
        ));
    }

    fn on_record_loaded(
        &self,
        record_type: PlayRecordType,
        result: Option<(Vec<PlayRecordItem>, Vec<bool>)>,
    ) {
        let imp = self.imp();
        let Some((items, likes)) = result else {
            if imp.current_type.get() == record_type {
                self.set_property("loading", false);
            }
            return;
        };
        match record_type {
            PlayRecordType::Week => {
                imp.week_cache.replace(Some((items.clone(), likes.clone())));
            }
            PlayRecordType::AllTime => {
                imp.all_cache.replace(Some((items.clone(), likes.clone())));
            }
        }
        // 仅当用户仍停留在该排行标签页时刷新界面，避免快速切换竞态覆盖
        if imp.current_type.get() == record_type {
            self.render_items(&items, &likes);
        }
    }

    fn render_items(&self, items: &[PlayRecordItem], likes: &[bool]) {
        let imp = self.imp();
        let songs_list = imp.songs_list.get();
        songs_list.clear_list();

        let records: Vec<_> = items
            .iter()
            .map(|it| (it.song.clone(), it.play_count, it.score))
            .collect();
        songs_list.init_new_list_with_counts(&records, likes);
        imp.total_count.set(items.len());
        imp.empty_label.set_visible(items.is_empty());
        self.apply_filter();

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
                let page_weak = self.downgrade();
                window.connect_local("song-like-changed", false, move |args| {
                    let id = args[1].get::<u64>().unwrap_or(0);
                    let liked = args[2].get::<bool>().unwrap_or(false);
                    if let Some(songs_list) = songs_list_weak.upgrade() {
                        songs_list.update_song_like(id, liked);
                    }
                    // 同步更新本地缓存里的红心状态，切换分页时不回退
                    if let Some(page) = page_weak.upgrade() {
                        page.sync_cached_like(id, liked);
                    }
                    None
                });
            }
            songs_list.update_playing_song(window.current_song_id());
        }

        self.set_property("loading", false);
    }

    fn sync_cached_like(&self, song_id: u64, liked: bool) {
        let imp = self.imp();
        for cache in [&imp.week_cache, &imp.all_cache] {
            if let Some((items, likes)) = cache.borrow_mut().as_mut() {
                for (it, lk) in items.iter().zip(likes.iter_mut()) {
                    if it.song.id == song_id {
                        *lk = liked;
                    }
                }
            }
        }
    }

    fn apply_filter(&self) {
        let imp = self.imp();
        let text = imp.search_entry.text();
        let (matched, total) = imp.songs_list.set_filter_text(&text);
        if text.trim().is_empty() {
            imp.num_label.set_label(&gettext_f(
                "{num} songs",
                &[("num", &imp.total_count.get().to_string())],
            ));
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

impl Default for PlayRecordPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {
    use super::*;

    #[derive(Debug, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/play-record-page.ui")]
    pub struct PlayRecordPage {
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub num_label: TemplateChild<Label>,
        #[template_child]
        pub week_button: TemplateChild<ToggleButton>,
        #[template_child]
        pub all_button: TemplateChild<ToggleButton>,
        #[template_child]
        pub search_entry: TemplateChild<SearchEntry>,
        #[template_child]
        pub songs_list: TemplateChild<SongListView>,
        #[template_child]
        pub empty_label: TemplateChild<Label>,
        #[template_child]
        pub loading_spinner: TemplateChild<Spinner>,

        pub sender: OnceCell<Sender<Action>>,
        pub current_type: Cell<PlayRecordType>,
        pub total_count: Cell<usize>,
        pub subscribed: Cell<bool>,
        pub loading: Cell<bool>,
        pub week_cache: RefCell<Option<(Vec<PlayRecordItem>, Vec<bool>)>>,
        pub all_cache: RefCell<Option<(Vec<PlayRecordItem>, Vec<bool>)>>,
    }

    impl Default for PlayRecordPage {
        fn default() -> Self {
            Self {
                title_label: Default::default(),
                num_label: Default::default(),
                week_button: Default::default(),
                all_button: Default::default(),
                search_entry: Default::default(),
                songs_list: Default::default(),
                empty_label: Default::default(),
                loading_spinner: Default::default(),
                sender: Default::default(),
                current_type: Cell::new(PlayRecordType::Week),
                total_count: Cell::new(0),
                subscribed: Cell::new(false),
                loading: Cell::new(false),
                week_cache: RefCell::new(None),
                all_cache: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayRecordPage {
        const NAME: &'static str = "PlayRecordPage";
        type Type = super::PlayRecordPage;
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
    impl PlayRecordPage {
        #[template_callback]
        fn week_toggled_cb(&self, btn: &ToggleButton) {
            if btn.is_active() {
                self.obj().load_record(PlayRecordType::Week, false);
            }
        }

        #[template_callback]
        fn all_toggled_cb(&self, btn: &ToggleButton) {
            if btn.is_active() {
                self.obj().load_record(PlayRecordType::AllTime, false);
            }
        }

        #[template_callback]
        fn play_button_clicked_cb(&self) {
            let Some(sender) = self.sender.get() else {
                return;
            };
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
        fn refresh_button_clicked_cb(&self) {
            self.obj().load_record(self.current_type.get(), true);
        }

        #[template_callback]
        fn search_changed_cb(&self) {
            self.obj().apply_filter();
        }

        #[template_callback]
        fn stop_search_cb(&self) {
            self.search_entry.set_text("");
        }
    }

    impl ObjectImpl for PlayRecordPage {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
            self.songs_list.set_property("play-from-list", true);
            self.songs_list.set_property("no-act-remove", true);
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> =
                Lazy::new(|| vec![ParamSpecBoolean::builder("loading").readwrite().build()]);
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "loading" => {
                    let loading: bool = value.get().unwrap();
                    self.loading.replace(loading);
                    self.loading_spinner.get().set_spinning(loading);
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "loading" => self.loading.get().to_value(),
                _ => unimplemented!(),
            }
        }
    }
    impl WidgetImpl for PlayRecordPage {}
    impl BoxImpl for PlayRecordPage {}
}
