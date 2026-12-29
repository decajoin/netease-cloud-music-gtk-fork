//
// songlist_view.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use gio::{ListStore, Settings};
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{CompositeTemplate, gdk, glib, *};

use crate::{
    application::Action,
    gui::songlist_row::SonglistRow,
    utils::{LruCache, decode_texture_async},
};
use async_channel::Sender;
use glib::{
    ParamSpec, ParamSpecBoolean, ParamSpecInt, RustClosure, SendWeakRef, SignalHandlerId, Value,
    clone, subclass::Signal,
};
use ncm_api::SongInfo;
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Once},
};

static SONGLIST_CSS_ONCE: Once = Once::new();

// 跨所有歌曲列表页共享的全局 LRU 缩略图纹理缓存（600 条 ≈ 15MB），切页/重开千首歌单秒级命中
thread_local! {
    static GLOBAL_THUMB_CACHE: RefCell<LruCache<PathBuf, gdk::Texture>> =
        RefCell::new(LruCache::new(600));
}

pub fn ensure_songlist_css() {
    SONGLIST_CSS_ONCE.call_once(|| {
        let provider = CssProvider::new();
        provider.load_from_resource("/com/gitee/gmg137/NeteaseCloudMusicGtk4/themes/songlist.css");
        if let Some(display) = gdk::Display::default() {
            style_context_add_provider_for_display(
                &display,
                &provider,
                STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
    });
}

mod song_item {
    use super::*;

    glib::wrapper! {
        pub struct SongItem(ObjectSubclass<imp::SongItem>);
    }

    impl SongItem {
        pub fn new(
            song: SongInfo,
            index: u32,
            liked: bool,
            playing: bool,
            play_count: u64,
            score: u32,
        ) -> Self {
            let obj: Self = glib::Object::new();
            let search_key = format!(
                "{}\0{}\0{}",
                song.name.to_lowercase(),
                song.singer.to_lowercase(),
                song.album.to_lowercase()
            );
            let imp = obj.imp();
            imp.song.replace(Some(song));
            imp.search_key.replace(search_key);
            imp.index.set(index);
            imp.liked.set(liked);
            imp.playing.set(playing);
            imp.play_count.set(play_count);
            imp.score.set(score);
            obj
        }

        pub fn play_count(&self) -> u64 {
            self.imp().play_count.get()
        }

        pub fn score(&self) -> u32 {
            self.imp().score.get()
        }

        pub fn song_info(&self) -> SongInfo {
            self.imp().song.borrow().clone().unwrap()
        }

        pub fn song_id(&self) -> u64 {
            self.imp().song.borrow().as_ref().map(|s| s.id).unwrap_or(0)
        }

        pub fn index(&self) -> u32 {
            self.imp().index.get()
        }

        pub fn set_index(&self, index: u32) {
            if self.imp().index.replace(index) != index {
                self.notify("index");
            }
        }

        pub fn liked(&self) -> bool {
            self.imp().liked.get()
        }

        pub fn set_liked(&self, liked: bool) {
            if self.imp().liked.replace(liked) != liked {
                self.notify("liked");
            }
        }

        pub fn playing(&self) -> bool {
            self.imp().playing.get()
        }

        pub fn set_playing(&self, playing: bool) {
            if self.imp().playing.replace(playing) != playing {
                self.notify("playing");
            }
        }

        pub fn matches_tokens(&self, tokens: &[String]) -> bool {
            if tokens.is_empty() {
                return true;
            }
            let key = self.imp().search_key.borrow();
            tokens.iter().all(|tok| key.contains(tok.as_str()))
        }
    }

    mod imp {
        use super::*;

        #[derive(Default)]
        pub struct SongItem {
            pub song: RefCell<Option<SongInfo>>,
            pub search_key: RefCell<String>,
            pub index: Cell<u32>,
            pub liked: Cell<bool>,
            pub playing: Cell<bool>,
            pub play_count: Cell<u64>,
            pub score: Cell<u32>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for SongItem {
            const NAME: &'static str = "NcmSongItem";
            type Type = super::SongItem;
        }

        impl ObjectImpl for SongItem {
            fn properties() -> &'static [ParamSpec] {
                static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                    vec![
                        ParamSpecBoolean::builder("liked").explicit_notify().build(),
                        ParamSpecBoolean::builder("playing").explicit_notify().build(),
                        glib::ParamSpecUInt::builder("index")
                            .explicit_notify()
                            .build(),
                    ]
                });
                PROPERTIES.as_ref()
            }

            fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
                match pspec.name() {
                    "liked" => self.liked.get().to_value(),
                    "playing" => self.playing.get().to_value(),
                    "index" => self.index.get().to_value(),
                    n => unimplemented!("{}", n),
                }
            }

            fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
                match pspec.name() {
                    "liked" => self.obj().set_liked(value.get().unwrap()),
                    "playing" => self.obj().set_playing(value.get().unwrap()),
                    "index" => self.obj().set_index(value.get().unwrap()),
                    n => unimplemented!("{}", n),
                }
            }
        }
    }
}

use song_item::SongItem;

glib::wrapper! {
    pub struct SongListView(ObjectSubclass<imp::SongListView>)
        @extends Widget, Box,
        @implements Accessible, Actionable, Buildable, ConstraintTarget;
}

impl Default for SongListView {
    fn default() -> Self {
        Self::new()
    }
}

impl SongListView {
    pub fn new() -> Self {
        glib::Object::builder().build()
    }

    pub fn set_sender(&self, _sender: Sender<Action>) {
        let sender = &self.imp().sender;
        if sender.get().is_none() {
            sender.set(_sender).unwrap();
        }
    }

    fn setup_settings(&self) {
        let settings = Settings::new(crate::APP_ID);
        self.imp()
            .not_ignore_grey
            .set(settings.boolean("not-ignore-grey"));
        settings.connect_changed(
            Some("not-ignore-grey"),
            clone!(
                #[weak(rename_to = view)]
                self,
                move |s, _| {
                    view.imp().not_ignore_grey.set(s.boolean("not-ignore-grey"));
                    view.sync_bound_row_options();
                }
            ),
        );
        self.imp()
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    fn setup_model(&self) {
        let imp = self.imp();
        let store = ListStore::new::<SongItem>();
        let filter_tokens = imp.filter_tokens.clone();
        let filter = CustomFilter::new(move |obj| {
            let tokens = filter_tokens.borrow();
            if tokens.is_empty() {
                return true;
            }
            obj.downcast_ref::<SongItem>()
                .map(|item| item.matches_tokens(&tokens))
                .unwrap_or(true)
        });
        let filter_model = FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let selection = SingleSelection::new(Some(filter_model.clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);

        let factory = SignalListItemFactory::new();

        factory.connect_setup(clone!(
            #[weak(rename_to = view)]
            self,
            move |_, list_item| {
                let list_item = list_item.downcast_ref::<ListItem>().unwrap();
                list_item.set_selectable(true);
                list_item.set_activatable(false);

                let sender = view.imp().sender.get().cloned();
                let row = if let Some(sender) = sender {
                    SonglistRow::new(sender)
                } else {
                    glib::Object::new()
                };
                row.connect_activated(clone!(
                    #[weak]
                    view,
                    move |row| {
                        view.on_row_activated(row);
                    }
                ));
                row.connect_remove_clicked(clone!(
                    #[weak]
                    view,
                    move |row| {
                        view.emit_by_name::<()>("remove-requested", &[&row]);
                    }
                ));
                list_item.set_child(Some(&row));
            }
        ));

        factory.connect_bind(clone!(
            #[weak(rename_to = view)]
            self,
            move |_, list_item| {
                let list_item = list_item.downcast_ref::<ListItem>().unwrap();
                let Some(item) = list_item.item().and_downcast::<SongItem>() else {
                    return;
                };
                let Some(row) = list_item.child().and_downcast::<SonglistRow>() else {
                    return;
                };
                // 若 setup 时 sender 尚未注入，此处兜底补充
                if let Some(sender) = view.imp().sender.get() {
                    let _ = row.imp().sender.set(sender.clone());
                }
                view.bind_row(&row, &item);
            }
        ));

        factory.connect_unbind(clone!(
            #[weak(rename_to = view)]
            self,
            move |_, list_item| {
                let list_item = list_item.downcast_ref::<ListItem>().unwrap();
                if let Some(row) = list_item.child().and_downcast::<SonglistRow>() {
                    row.clear_item_handlers();
                    row.set_cover_placeholder();
                    view.imp()
                        .bound_rows
                        .borrow_mut()
                        .retain(|w| w.upgrade().is_some_and(|r| r != row));
                }
            }
        ));

        let listview = imp.listview.get();
        listview.set_model(Some(&selection));
        listview.set_factory(Some(&factory));

        let _ = imp.store.set(store);
        let _ = imp.filter.set(filter);
        let _ = imp.filter_model.set(filter_model);
        let _ = imp.selection.set(selection);
    }

    fn bind_row(&self, row: &SonglistRow, item: &SongItem) {
        let imp = self.imp();
        let si = item.song_info();
        row.set_from_song_info(&si);
        row.set_index(item.index() as usize);
        row.set_play_record(item.play_count(), item.score());
        row.set_property("like", item.liked());
        row.set_playback_active(imp.playback_active.get());
        row.switch_image(item.playing());
        row.set_compact(imp.compact.get());
        row.set_like_button_visible(!imp.no_act_like.get());
        row.set_add_playlist_button_visible(!imp.no_act_like.get());
        row.set_album_button_visible(!imp.no_act_album.get());
        row.set_remove_button_visible(!imp.no_act_remove.get());
        row.set_custom_remove(
            imp.custom_remove.get(),
            imp.remove_tooltip.borrow().as_deref(),
        );
        row.set_not_ignore_grey(imp.not_ignore_grey.get());

        // 绑定 SongItem 的 liked / playing / index 变更通知到复用行
        let row_weak = row.downgrade();
        let h_like = item.connect_notify_local(Some("liked"), move |it, _| {
            if let Some(r) = row_weak.upgrade() {
                r.set_property("like", it.liked());
            }
        });
        let row_weak = row.downgrade();
        let h_play = item.connect_notify_local(Some("playing"), move |it, _| {
            if let Some(r) = row_weak.upgrade() {
                r.switch_image(it.playing());
            }
        });
        let row_weak = row.downgrade();
        let h_idx = item.connect_notify_local(Some("index"), move |it, _| {
            if let Some(r) = row_weak.upgrade() {
                r.set_index(it.index() as usize);
            }
        });
        row.store_item_handlers(
            item.upcast_ref::<glib::Object>().downgrade(),
            vec![h_like, h_play, h_idx],
        );

        {
            let mut bound = imp.bound_rows.borrow_mut();
            bound.retain(|w| w.upgrade().is_some());
            if !bound.iter().any(|w| w.upgrade().as_ref() == Some(row)) {
                bound.push(row.downgrade());
            }
        }

        // 仅对当前视口绑定中的行加载缩略封面（天然虚拟化懒加载 + 内存缓存 + 同专辑去重）
        if let Some((url, path)) = row.thumb_cache_info() {
            row.set_expected_cover_path(Some(path.clone()));
            if let Some(sender) = imp.sender.get() {
                self.request_row_thumb(row.clone(), url, path, sender);
            }
        } else {
            row.set_expected_cover_path(None);
            row.set_cover_placeholder();
        }
    }

    pub fn set_playback_active(&self, active: bool) {
        let imp = self.imp();
        imp.playback_active.set(active);
        let mut bound = imp.bound_rows.borrow_mut();
        bound.retain(|w| {
            if let Some(row) = w.upgrade() {
                row.set_playback_active(active);
                true
            } else {
                false
            }
        });
    }

    fn bind_window_playing_state(&self) {
        let imp = self.imp();
        if let Some((old_win_weak, old_id)) = imp.window_playing_handler.borrow_mut().take() {
            if let Some(old_win) = old_win_weak.upgrade() {
                old_win.disconnect(old_id);
            }
        }
        let Some(window) = self
            .root()
            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
        else {
            return;
        };
        self.set_playback_active(window.is_playing());
        let view_weak = self.downgrade();
        let id = window.connect_local("playing-state-changed", false, move |args| {
            let active = args[1].get::<bool>().unwrap_or(false);
            if let Some(view) = view_weak.upgrade() {
                view.set_playback_active(active);
            }
            None
        });
        imp.window_playing_handler
            .replace(Some((window.downgrade(), id)));
    }

    pub fn set_custom_remove(&self, enabled: bool, tooltip: Option<&str>) {
        let imp = self.imp();
        imp.custom_remove.set(enabled);
        imp.remove_tooltip.replace(tooltip.map(|s| s.to_string()));
        self.sync_bound_row_options();
    }

    pub fn connect_remove_requested<F: Fn(&SonglistRow) + 'static>(
        &self,
        f: F,
    ) -> SignalHandlerId {
        self.connect_local("remove-requested", false, move |args| {
            if let Ok(row) = args[1].get::<SonglistRow>() {
                f(&row);
            }
            None
        })
    }

    pub fn remove_song_by_id(&self, song_id: u64) -> Option<usize> {
        let imp = self.imp();
        let store = imp.store.get()?;
        let n = store.n_items();
        let mut removed = false;
        for i in 0..n {
            if let Some(item) = store.item(i).and_downcast::<SongItem>() {
                if item.song_id() == song_id {
                    store.remove(i);
                    removed = true;
                    break;
                }
            }
        }
        if !removed {
            return None;
        }
        let new_n = store.n_items();
        imp.next_index.set(new_n as usize + 1);
        for i in 0..new_n {
            if let Some(item) = store.item(i).and_downcast::<SongItem>() {
                item.set_index(i + 1);
            }
        }
        Some(new_n as usize)
    }

    fn sync_bound_row_options(&self) {
        let imp = self.imp();
        let compact = imp.compact.get();
        let no_like = imp.no_act_like.get();
        let no_album = imp.no_act_album.get();
        let no_remove = imp.no_act_remove.get();
        let custom_remove = imp.custom_remove.get();
        let remove_tip = imp.remove_tooltip.borrow().clone();
        let not_ignore = imp.not_ignore_grey.get();
        let mut bound = imp.bound_rows.borrow_mut();
        bound.retain(|w| {
            if let Some(row) = w.upgrade() {
                row.set_compact(compact);
                row.set_like_button_visible(!no_like);
                row.set_add_playlist_button_visible(!no_like);
                row.set_album_button_visible(!no_album);
                row.set_remove_button_visible(!no_remove);
                row.set_custom_remove(custom_remove, remove_tip.as_deref());
                row.set_not_ignore_grey(not_ignore);
                true
            } else {
                false
            }
        });
    }

    fn on_row_activated(&self, row: &SonglistRow) {
        if !row.is_playable() && !row.not_ignore_grey() {
            return;
        }
        let Some(si) = row.get_song_info() else {
            return;
        };
        let Some(sender) = self.imp().sender.get() else {
            return;
        };
        self.update_playing_song(si.id);
        if self.property::<bool>("play-from-list") {
            let list = self.get_visible_songinfo_list();
            if !list.is_empty() {
                sender
                    .send_blocking(Action::PlayFromList(list, si))
                    .unwrap();
            } else {
                sender.send_blocking(Action::AddPlay(si)).unwrap();
            }
        } else {
            sender.send_blocking(Action::AddPlay(si)).unwrap();
        }
        self.emit_row_activated(row);
    }

    pub fn init_new_list(&self, sis: &[SongInfo], likes: &[bool]) {
        let records: Vec<(SongInfo, u64, u32)> = sis.iter().map(|s| (s.clone(), 0, 0)).collect();
        self.init_new_list_with_counts(&records, likes);
    }

    pub fn init_new_list_with_counts(&self, sis: &[(SongInfo, u64, u32)], likes: &[bool]) {
        let imp = self.imp();
        let Some(store) = imp.store.get() else {
            return;
        };
        imp.header_like_label.set_visible(!imp.no_act_like.get());

        let current_playing = imp.current_playing_id.get();
        let mut next_idx = imp.next_index.get().max(1);
        let items: Vec<SongItem> = sis
            .iter()
            .zip(likes.iter())
            .map(|((si, play_count, score), &like)| {
                let idx = next_idx as u32;
                next_idx += 1;
                SongItem::new(
                    si.clone(),
                    idx,
                    like,
                    current_playing != 0 && si.id == current_playing,
                    *play_count,
                    *score,
                )
            })
            .collect();
        imp.next_index.set(next_idx);

        // 单次批量 splice 插入，仅触发 1 次模型变更，千首歌毫秒级渲染！
        store.splice(store.n_items(), 0, &items);
    }

    fn finish_row_thumb_decode(&self, path: PathBuf) {
        let view_weak = self.downgrade();
        let path_cb = path.clone();
        decode_texture_async(path, 80, 80, move |texture| {
            let Some(view) = view_weak.upgrade() else {
                return;
            };
            let waiters = view
                .imp()
                .pending_thumbs
                .borrow_mut()
                .remove(&path_cb)
                .unwrap_or_default();
            if let Some(texture) = texture {
                GLOBAL_THUMB_CACHE.with(|c| c.borrow_mut().insert(path_cb.clone(), texture.clone()));
                for w in waiters {
                    if let Some(r) = w.upgrade() {
                        if r.matches_cover_path(&path_cb) {
                            r.set_cover_texture(&texture);
                        }
                    }
                }
            }
        });
    }

    fn request_row_thumb(
        &self,
        row: SonglistRow,
        url: String,
        path: PathBuf,
        sender: &Sender<Action>,
    ) {
        if let Some(texture) = GLOBAL_THUMB_CACHE.with(|c| c.borrow_mut().get(&path).cloned()) {
            row.set_cover_texture(&texture);
            return;
        }

        let imp = self.imp();
        row.set_cover_placeholder();
        {
            let mut pending = imp.pending_thumbs.borrow_mut();
            if let Some(waiters) = pending.get_mut(&path) {
                waiters.push(SendWeakRef::from(row.downgrade()));
                return;
            }
            pending.insert(path.clone(), vec![SendWeakRef::from(row.downgrade())]);
        }

        // 磁盘已有缓存：走后台线程池解码，滚动千首歌单时不阻塞主线程
        if path.exists() {
            self.finish_row_thumb_decode(path);
            return;
        }

        let view_weak = SendWeakRef::from(self.downgrade());
        let path_cb = path.clone();
        let _ = sender.send_blocking(Action::DownloadImage(
            url,
            path,
            80,
            80,
            Some(Arc::new(move |_| {
                if let Some(view) = view_weak.upgrade() {
                    view.finish_row_thumb_decode(path_cb.clone());
                }
            })),
        ));
    }

    pub fn get_songinfo_list(&self) -> Vec<SongInfo> {
        let Some(store) = self.imp().store.get() else {
            return Vec::new();
        };
        let n = store.n_items();
        let mut sis = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Some(item) = store.item(i).and_downcast::<SongItem>() {
                sis.push(item.song_info());
            }
        }
        sis
    }

    pub fn set_filter_text(&self, text: &str) -> (usize, usize) {
        let tokens: Vec<String> = text
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect();
        *self.imp().filter_tokens.borrow_mut() = tokens;
        if let Some(filter) = self.imp().filter.get() {
            filter.changed(FilterChange::Different);
        }
        self.count_filtered_songs()
    }

    pub fn count_filtered_songs(&self) -> (usize, usize) {
        let total = self
            .imp()
            .store
            .get()
            .map(|s| s.n_items() as usize)
            .unwrap_or(0);
        let matched = self
            .imp()
            .filter_model
            .get()
            .map(|m| m.n_items() as usize)
            .unwrap_or(total);
        (matched, total)
    }

    pub fn get_visible_songinfo_list(&self) -> Vec<SongInfo> {
        let Some(model) = self.imp().filter_model.get() else {
            return Vec::new();
        };
        let n = model.n_items();
        let mut sis = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Some(item) = model.item(i).and_downcast::<SongItem>() {
                sis.push(item.song_info());
            }
        }
        sis
    }

    pub fn clear_list(&self) {
        let imp = self.imp();
        imp.next_index.set(1);
        imp.pending_thumbs.borrow_mut().clear();
        if let Some(store) = imp.store.get() {
            store.remove_all();
        }
    }

    // 根据当前播放歌曲 id 更新指示符，仅刷新受影响的 SongItem（O(N) 轻量整数比较，0 widget 重建）
    pub fn update_playing_song(&self, song_id: u64) {
        let imp = self.imp();
        imp.current_playing_id.set(song_id);
        let Some(store) = imp.store.get() else {
            return;
        };
        let n = store.n_items();
        for i in 0..n {
            if let Some(item) = store.item(i).and_downcast::<SongItem>() {
                let is_playing = song_id != 0 && item.song_id() == song_id;
                if item.playing() != is_playing {
                    item.set_playing(is_playing);
                }
            }
        }
    }

    // 跨页面同步单曲的红心/收藏状态
    pub fn update_song_like(&self, song_id: u64, liked: bool) {
        let Some(store) = self.imp().store.get() else {
            return;
        };
        let n = store.n_items();
        for i in 0..n {
            if let Some(item) = store.item(i).and_downcast::<SongItem>() {
                if item.song_id() == song_id {
                    item.set_liked(liked);
                }
            }
        }
    }

    // 滚动定位并高亮选中指定 song_id 的行（原生虚拟化定位，千首歌毫秒级直达）
    pub fn scroll_to_song(&self, song_id: u64) -> bool {
        if song_id == 0 {
            return false;
        }
        let imp = self.imp();
        let (Some(model), Some(selection)) = (imp.filter_model.get(), imp.selection.get()) else {
            return false;
        };
        let n = model.n_items();
        for pos in 0..n {
            if let Some(item) = model.item(pos).and_downcast::<SongItem>() {
                if item.song_id() == song_id {
                    selection.set_selected(pos);
                    let listview = imp.listview.get();
                    let listview_weak = listview.downgrade();
                    glib::idle_add_local_once(move || {
                        if let Some(lv) = listview_weak.upgrade() {
                            lv.scroll_to(pos, ListScrollFlags::NONE, None);
                        }
                    });
                    return true;
                }
            }
        }
        false
    }

    pub fn emit_row_activated(&self, row: &SonglistRow) {
        self.emit_by_name::<()>("row-activated", &[&row]);
    }

    pub fn connect_row_activated(&self, f: RustClosure) -> SignalHandlerId {
        self.connect_closure("row-activated", false, f)
    }
}

#[gtk::template_callbacks]
impl SongListView {}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/songlist-view.ui")]
    pub struct SongListView {
        #[template_child]
        pub scroll_win: TemplateChild<ScrolledWindow>,
        #[template_child]
        pub adw_clamp: TemplateChild<adw::Clamp>,
        #[template_child]
        pub header_bar: TemplateChild<Box>,
        #[template_child]
        pub header_album_label: TemplateChild<Label>,
        #[template_child]
        pub header_like_label: TemplateChild<Label>,
        #[template_child]
        pub listview: TemplateChild<ListView>,

        pub sender: OnceCell<Sender<Action>>,
        pub settings: OnceCell<Settings>,
        pub store: OnceCell<ListStore>,
        pub filter: OnceCell<CustomFilter>,
        pub filter_model: OnceCell<FilterListModel>,
        pub selection: OnceCell<SingleSelection>,

        pub filter_tokens: Rc<RefCell<Vec<String>>>,
        pub next_index: Cell<usize>,
        pub current_playing_id: Cell<u64>,
        pub playback_active: Cell<bool>,
        pub window_playing_handler: RefCell<
            Option<(
                glib::WeakRef<crate::window::NeteaseCloudMusicGtk4Window>,
                SignalHandlerId,
            )>,
        >,
        pub not_ignore_grey: Cell<bool>,
        pub bound_rows: RefCell<Vec<glib::WeakRef<SonglistRow>>>,
        pub pending_thumbs: RefCell<HashMap<PathBuf, Vec<SendWeakRef<SonglistRow>>>>,

        pub no_act_like: Cell<bool>,
        pub no_act_album: Cell<bool>,
        pub no_act_remove: Cell<bool>,
        pub custom_remove: Cell<bool>,
        pub remove_tooltip: RefCell<Option<String>>,
        play_from_list: Cell<bool>,
        pub compact: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SongListView {
        const NAME: &'static str = "SongListView";
        type Type = super::SongListView;
        type ParentType = Box;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
            klass.bind_template_callbacks();
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl SongListView {}

    impl ObjectImpl for SongListView {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
            let obj = self.obj();

            obj.setup_settings();
            self.next_index.set(1);
            obj.setup_model();
            obj.connect_root_notify(|view| {
                view.bind_window_playing_state();
            });
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: Lazy<Vec<Signal>> = Lazy::new(|| {
                vec![
                    Signal::builder("row-activated")
                        .param_types([SonglistRow::static_type()])
                        .build(),
                    Signal::builder("remove-requested")
                        .param_types([SonglistRow::static_type()])
                        .build(),
                ]
            });
            SIGNALS.as_ref()
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("no-act-like").build(),
                    ParamSpecBoolean::builder("no-act-album").build(),
                    ParamSpecBoolean::builder("no-act-remove").build(),
                    ParamSpecBoolean::builder("play-from-list").build(),
                    ParamSpecBoolean::builder("compact").build(),
                    ParamSpecInt::builder("clamp-margin-top").build(),
                    ParamSpecInt::builder("clamp-margin-bottom").build(),
                    ParamSpecInt::builder("clamp-maximum-size").build(),
                    ParamSpecInt::builder("clamp-tightening-threshold").build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "no-act-like" => {
                    let val = value.get().unwrap();
                    self.no_act_like.replace(val);
                    self.header_like_label.set_visible(!val);
                    self.obj().sync_bound_row_options();
                }
                "no-act-album" => {
                    let val = value.get().unwrap();
                    self.no_act_album.replace(val);
                    self.obj().sync_bound_row_options();
                }
                "no-act-remove" => {
                    let val = value.get().unwrap();
                    self.no_act_remove.replace(val);
                    self.obj().sync_bound_row_options();
                }
                "play-from-list" => {
                    let val = value.get().unwrap();
                    self.play_from_list.replace(val);
                }
                "compact" => {
                    let val: bool = value.get().unwrap();
                    self.compact.replace(val);
                    self.header_bar.set_visible(!val);
                    self.header_album_label.set_visible(!val);
                    self.obj().sync_bound_row_options();
                }
                "clamp-margin-top" => {
                    let val = value.get().unwrap();
                    self.adw_clamp.set_margin_top(val);
                }
                "clamp-margin-bottom" => {
                    let val = value.get().unwrap();
                    self.adw_clamp.set_margin_bottom(val);
                }
                "clamp-maximum-size" => {
                    let val = value.get().unwrap();
                    self.adw_clamp.set_maximum_size(val);
                }
                "clamp-tightening-threshold" => {
                    let val = value.get().unwrap();
                    self.adw_clamp.set_tightening_threshold(val);
                }
                n => unimplemented!("{}", n),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "no-act-like" => self.no_act_like.get().to_value(),
                "no-act-album" => self.no_act_album.get().to_value(),
                "no-act-remove" => self.no_act_remove.get().to_value(),
                "play-from-list" => self.play_from_list.get().to_value(),
                "compact" => self.compact.get().to_value(),
                "clamp-margin-top" => self.adw_clamp.margin_top().to_value(),
                "clamp-margin-bottom" => self.adw_clamp.margin_bottom().to_value(),
                "clamp-maximum-size" => self.adw_clamp.maximum_size().to_value(),
                "clamp-tightening-threshold" => self.adw_clamp.tightening_threshold().to_value(),
                n => unimplemented!("{}", n),
            }
        }
    }
    impl WidgetImpl for SongListView {}
    impl BoxImpl for SongListView {}
}

#[cfg(test)]
pub(crate) fn song_matches_tokens(si: &SongInfo, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let name = si.name.to_lowercase();
    let singer = si.singer.to_lowercase();
    let album = si.album.to_lowercase();
    tokens.iter().all(|tok| {
        name.contains(tok.as_str())
            || singer.contains(tok.as_str())
            || album.contains(tok.as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::song_matches_tokens;
    use ncm_api::SongInfo;

    fn mock_song(id: u64, name: &str, singer: &str, album: &str) -> SongInfo {
        SongInfo {
            id,
            name: name.to_string(),
            singer: singer.to_string(),
            album: album.to_string(),
            ..crate::utils::empty_song_info()
        }
    }

    #[test]
    fn test_song_matches_tokens() {
        let song = mock_song(1, "晴天 (Live)", "周杰伦", "叶惠美");
        assert!(song_matches_tokens(&song, &[]));
        assert!(song_matches_tokens(&song, &["晴天".into()]));
        assert!(song_matches_tokens(&song, &["周杰伦".into()]));
        assert!(song_matches_tokens(&song, &["叶惠美".into()]));
        assert!(song_matches_tokens(&song, &["live".into(), "周杰伦".into()]));
        assert!(!song_matches_tokens(&song, &["周杰伦".into(), "稻香".into()]));
    }
}
