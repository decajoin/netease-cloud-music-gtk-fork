//
// songlist_view.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use gio::Settings;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{glib, CompositeTemplate, *};

use crate::{application::Action, gui::songlist_row::SonglistRow};
use async_channel::Sender;
use glib::{
    clone, subclass::Signal, ParamSpec, ParamSpecBoolean, ParamSpecInt, RustClosure,
    SignalHandlerId, Value,
};
use ncm_api::SongInfo;
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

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
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    pub fn init_new_list(&self, sis: &[SongInfo], likes: &[bool]) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().to_owned();
        let settings = imp.settings.get().unwrap();

        let listbox = imp.listbox.get();
        let no_act_like = self.property::<bool>("no-act-like");
        let no_act_album = self.property::<bool>("no-act-album");
        let no_act_remove = self.property::<bool>("no-act-remove");
        sis.iter().zip(likes.iter()).for_each(|(si, like)| {
            let sender = sender.clone();

            let row = SonglistRow::new(sender.clone(), si);
            row.set_property("like", like);
            row.set_like_button_visible(!no_act_like);
            row.set_album_button_visible(!no_act_album);
            row.set_remove_button_visible(!no_act_remove);

            let si = si.clone();
            row.connect_activate(clone!(
                #[weak(rename_to = s)]
                self,
                move |row| {
                    if row.is_activatable() || row.not_ignore_grey() {
                        row.switch_image(true);
                        if s.property::<bool>("play-from-list") {
                            let list = s.get_visible_songinfo_list();
                            if !list.is_empty() {
                                sender
                                    .send_blocking(Action::PlayFromList(list, si.clone()))
                                    .unwrap();
                            } else {
                                sender.send_blocking(Action::AddPlay(si.clone())).unwrap();
                            }
                        } else {
                            sender.send_blocking(Action::AddPlay(si.clone())).unwrap();
                        }
                        s.emit_row_activated(row);
                    }
                }
            ));

            settings
                .bind("not-ignore-grey", &row, "not-ignore-grey")
                .get_only()
                .build();
            listbox.append(&row);
        });
    }

    pub fn get_songinfo_list(&self) -> Vec<SongInfo> {
        let listbox = self.imp().listbox.get();
        let mut sis: Vec<SongInfo> = vec![];
        if let Some(mut child) = listbox.first_child() {
            loop {
                let row = child.clone().downcast::<SonglistRow>().unwrap();
                sis.push(row.get_song_info().unwrap());

                if let Some(next) = child.next_sibling() {
                    child = next;
                } else {
                    break;
                }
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
        self.imp().listbox.invalidate_filter();
        self.count_filtered_songs()
    }

    pub fn count_filtered_songs(&self) -> (usize, usize) {
        let tokens = self.imp().filter_tokens.borrow();
        let listbox = self.imp().listbox.get();
        let mut total = 0usize;
        let mut matched = 0usize;
        let mut child = listbox.first_child();
        while let Some(widget) = child {
            if let Ok(row) = widget.clone().downcast::<SonglistRow>() {
                total += 1;
                if tokens.is_empty()
                    || row
                        .get_song_info()
                        .map(|si| song_matches_tokens(&si, &tokens))
                        .unwrap_or(false)
                {
                    matched += 1;
                }
            }
            child = widget.next_sibling();
        }
        (matched, total)
    }

    pub fn get_visible_songinfo_list(&self) -> Vec<SongInfo> {
        let tokens = self.imp().filter_tokens.borrow();
        let listbox = self.imp().listbox.get();
        let mut sis: Vec<SongInfo> = vec![];
        let mut child = listbox.first_child();
        while let Some(widget) = child {
            if let Ok(row) = widget.clone().downcast::<SonglistRow>() {
                if let Some(si) = row.get_song_info() {
                    if tokens.is_empty() || song_matches_tokens(&si, &tokens) {
                        sis.push(si);
                    }
                }
            }
            child = widget.next_sibling();
        }
        sis
    }

    pub fn clear_list(&self) {
        let listbox = self.imp().listbox.get();
        while let Some(child) = listbox.last_child() {
            listbox.remove(&child);
        }
    }

    pub fn list_box(&self) -> ListBox {
        self.imp().listbox.get()
    }

    // 根据当前播放歌曲 id 更新指示符，使 ▶️ 始终指向正在播放的曲目。
    pub fn update_playing_song(&self, song_id: u64) {
        let listbox = self.list_box();
        let mut child = listbox.first_child();
        while let Some(row) = child {
            let row = row.downcast::<SonglistRow>().unwrap();
            let visible = row
                .get_song_info()
                .map(|si| si.id == song_id)
                .unwrap_or(false);
            row.switch_image(visible);
            child = row.next_sibling();
        }
    }

    // 跨页面同步单曲的红心/收藏状态
    pub fn update_song_like(&self, song_id: u64, liked: bool) {
        let listbox = self.list_box();
        let mut child = listbox.first_child();
        while let Some(widget) = child {
            if let Ok(row) = widget.clone().downcast::<SonglistRow>() {
                if row.get_song_info().map(|si| si.id == song_id).unwrap_or(false) {
                    row.set_property("like", liked);
                }
            }
            child = widget.next_sibling();
        }
    }

    // 滚动定位并高亮选中指定 song_id 的行（忽略当前被搜索过滤隐藏的行）
    pub fn scroll_to_song(&self, song_id: u64) -> bool {
        if song_id == 0 {
            return false;
        }
        let tokens = self.imp().filter_tokens.borrow();
        let listbox = self.list_box();
        let mut child = listbox.first_child();
        while let Some(widget) = child {
            if let Ok(row) = widget.clone().downcast::<SonglistRow>() {
                if let Some(si) = row.get_song_info() {
                    if si.id == song_id && (tokens.is_empty() || song_matches_tokens(&si, &tokens)) {
                        listbox.select_row(Some(&row));
                        let scroll_win = self.imp().scroll_win.get();
                        let listbox_weak = listbox.downgrade();
                        let row_weak = row.downgrade();
                        glib::idle_add_local_once(move || {
                            if let (Some(listbox), Some(row)) =
                                (listbox_weak.upgrade(), row_weak.upgrade())
                            {
                                if let Some(pt) =
                                    row.compute_point(&listbox, &graphene::Point::zero())
                                {
                                    let vadj = scroll_win.vadjustment();
                                    let page = vadj.page_size();
                                    let row_h = row.height() as f64;
                                    let target = (pt.y() as f64 + row_h / 2.0 - page / 2.0)
                                        .clamp(vadj.lower(), (vadj.upper() - page).max(vadj.lower()));
                                    vadj.set_value(target);
                                }
                            }
                        });
                        return true;
                    }
                }
            }
            child = widget.next_sibling();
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
        pub listbox: TemplateChild<ListBox>,

        pub sender: OnceCell<Sender<Action>>,
        pub settings: OnceCell<Settings>,
        pub filter_tokens: Rc<RefCell<Vec<String>>>,

        no_act_like: Cell<bool>,
        no_act_album: Cell<bool>,
        no_act_remove: Cell<bool>,
        play_from_list: Cell<bool>,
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
            let obj = self.obj();

            obj.setup_settings();

            let filter_tokens = self.filter_tokens.clone();
            self.listbox.set_filter_func(move |row| {
                let tokens = filter_tokens.borrow();
                if tokens.is_empty() {
                    return true;
                }
                if let Ok(song_row) = row.clone().downcast::<SonglistRow>() {
                    if let Some(si) = song_row.get_song_info() {
                        return super::song_matches_tokens(&si, &tokens);
                    }
                }
                true
            });

            // clear old actived row
            let old_select_row = Rc::new(RefCell::new(-1));
            self.listbox.connect_row_activated(move |list, row| {
                let index;
                {
                    index = *old_select_row.borrow();
                }
                *old_select_row.borrow_mut() = row.index();
                if index != -1 && index != row.index() {
                    if let Some(row) = list.row_at_index(index) {
                        let row = row.downcast::<SonglistRow>().unwrap();
                        row.switch_image(false);
                    }
                }
            });
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: Lazy<Vec<Signal>> = Lazy::new(|| {
                vec![Signal::builder("row-activated")
                    .param_types([SonglistRow::static_type()])
                    .build()]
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
                }
                "no-act-album" => {
                    let val = value.get().unwrap();
                    self.no_act_album.replace(val);
                }
                "no-act-remove" => {
                    let val = value.get().unwrap();
                    self.no_act_remove.replace(val);
                }
                "play-from-list" => {
                    let val = value.get().unwrap();
                    self.play_from_list.replace(val);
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
