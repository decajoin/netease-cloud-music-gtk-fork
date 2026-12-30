//
// toplist.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use crate::{
    application::Action,
    gui::{
        lyrics_effects::BottomFadeBin,
        songlist_view::{SongListView, ensure_songlist_css},
    },
    model::ImageDownloadImpl,
    path::CACHE,
    utils::*,
};
use adw::{ActionRow, prelude::ActionRowExt, subclass::prelude::BinImpl};
use async_channel::Sender;
use gettextrs::gettext;
use gio::Settings;
use glib::{SendWeakRef, clone};
use gtk::{CompositeTemplate, gdk, gio, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::{SongInfo, TopList};
use once_cell::sync::OnceCell;
use std::{
    cell::{Cell, RefCell},
    path::Path,
    rc::Rc,
    sync::Arc,
};

glib::wrapper! {
    pub struct TopListView(ObjectSubclass<imp::TopListView>)
        @extends adw::Bin, Widget, Paned,
        @implements Accessible, Orientable, ConstraintTarget, Buildable;
}

impl Default for TopListView {
    fn default() -> Self {
        Self::new()
    }
}

impl TopListView {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
    }

    pub fn refresh_background(&self) {
        let imp = self.imp();
        let Some(settings) = imp.settings.get() else {
            return;
        };
        let bg_path = settings.string("custom-bg-path");
        let has_wallpaper = !bg_path.is_empty() && Path::new(bg_path.as_str()).is_file();
        let opacity = settings.double("custom-bg-opacity").clamp(0.0, 1.0);
        let is_dark = adw::StyleManager::default().is_dark();
        // When a custom global wallpaper is active, keep the right pane clean and let the wallpaper shine through
        imp.ambient_box.set_visible(!has_wallpaper && opacity > 0.004);
        let ambient_opacity = if is_dark {
            (opacity * 0.62).clamp(0.0, 0.52)
        } else {
            (opacity * 0.28).clamp(0.0, 0.24)
        };
        imp.ambient_picture.set_opacity(ambient_opacity);
    }

    fn apply_cover_from_file(&self, path: &Path) {
        let imp = self.imp();
        if let Ok(texture) = gdk::Texture::from_filename(path) {
            imp.cover_image.set_paintable(Some(&texture));
        }
        if let Some(blurred) = make_blurred_ambient_texture(path) {
            imp.ambient_picture.set_paintable(Some(&blurred));
        }
    }

    pub fn init_sidebar(&self, list: Vec<TopList>) {
        let imp = self.imp();
        let sidebar = imp.sidebar.get();
        let sender = imp.sender.get().unwrap();

        let mut select = false;
        for t in &list {
            let action = ActionRow::builder()
                .activatable(true)
                .focus_on_click(false)
                .title(glib::markup_escape_text(&t.name))
                .title_lines(1)
                .subtitle(glib::markup_escape_text(&t.update))
                .build();
            let mut path = CACHE.clone();
            path.push(format!("{}-toplist.jpg", t.id));
            let image = gtk::Image::from_icon_name("audio-x-generic-symbolic");
            image.set_pixel_size(38);

            if !path.exists() {
                image.set_from_net(t.cover.to_owned(), path, (140, 140), sender);
            } else {
                image.set_from_file(Some(&path));
            }

            let cover_box = gtk::Box::builder()
                .width_request(38)
                .height_request(38)
                .halign(Align::Center)
                .valign(Align::Center)
                .overflow(Overflow::Hidden)
                .css_classes(["toplist-sidebar-cover"])
                .build();
            cover_box.append(&image);
            action.add_prefix(&cover_box);
            sidebar.append(&action);
            if !select {
                sidebar.select_row(Some(&action));
                select = true;
            }
        }
        imp.data.set(list).unwrap();
        imp.update_toplist_info(0);
    }

    pub fn update_songs_list(&self, sis: &[SongInfo], likes: &[bool]) {
        let imp = self.imp();
        imp.loading_spinner.set_spinning(false);

        imp.playlist.replace(Clone::clone(&sis).to_vec());
        imp.num_label.get().set_label(&gettext_f(
            "{num} songs",
            &[("num", &sis.len().to_string())],
        ));
        let sender = imp.sender.get().unwrap();
        let songs_list = imp.songs_list.get();
        songs_list.set_sender(sender.clone());
        songs_list.init_new_list(sis, likes);
        songs_list.set_property("no-act-remove", true);
        songs_list.set_property("play-from-list", true);

        // 订阅窗口当前播放歌曲与收藏状态变化，使指示符和红心实时同步。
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
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/toplist.ui")]
    pub struct TopListView {
        #[template_child]
        pub sidebar: TemplateChild<ListBox>,
        #[template_child]
        pub ambient_box: TemplateChild<BottomFadeBin>,
        #[template_child]
        pub ambient_picture: TemplateChild<Picture>,
        #[template_child]
        pub cover_image: TemplateChild<Image>,
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub update_label: TemplateChild<Label>,
        #[template_child]
        pub meta_dot_label: TemplateChild<Label>,
        #[template_child]
        pub num_label: TemplateChild<Label>,
        #[template_child]
        pub play_button: TemplateChild<Button>,

        #[template_child]
        pub songs_list: TemplateChild<SongListView>,
        #[template_child]
        pub loading_spinner: TemplateChild<Spinner>,

        pub playlist: Rc<RefCell<Vec<SongInfo>>>,
        pub data: OnceCell<Vec<TopList>>,
        pub sender: OnceCell<Sender<Action>>,
        pub settings: OnceCell<Settings>,

        pub subscribed: Cell<bool>,
        pub active_toplist_id: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TopListView {
        const NAME: &'static str = "TopListView";
        type Type = super::TopListView;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            BottomFadeBin::ensure_type();
            Self::bind_template(klass);
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl TopListView {
        #[template_callback]
        fn sidebar_cb(&self, row: &ListBoxRow) {
            let index = row.index();
            self.update_toplist_info(index);
        }

        #[template_callback]
        fn play_button_clicked_cb(&self) {
            let sender = self.sender.get().unwrap();
            if !self.playlist.borrow().is_empty() {
                let playlist = &*self.playlist.borrow();
                sender
                    .send_blocking(Action::AddPlayList(playlist.clone(), true))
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

        pub fn update_toplist_info(&self, index: i32) {
            let songs_list = self.songs_list.get();
            songs_list.set_property("no-act-remove", true);
            songs_list.clear_list();
            self.loading_spinner.set_spinning(true);

            let data = self.data.get().unwrap();
            if let Some(info) = data.get(index as usize) {
                let toplist_id = info.id;
                self.active_toplist_id.set(toplist_id);

                let sender = self.sender.get().unwrap();
                sender
                    .send_blocking(Action::GetToplistSongsList(toplist_id))
                    .unwrap();

                let mut path = CACHE.clone();
                path.push(format!("{}-toplist.jpg", toplist_id));
                if path.exists() {
                    self.obj().apply_cover_from_file(&path);
                } else {
                    self.cover_image
                        .set_icon_name(Some("audio-x-generic-symbolic"));
                    self.ambient_picture
                        .set_paintable(Option::<&gdk::Texture>::None);
                }
                if !info.cover.is_empty() && !is_cached_image_fresh(&path, &info.cover) {
                    let view_weak = SendWeakRef::from(self.obj().downgrade());
                    let path_cb = path.clone();
                    let _ = sender.send_blocking(Action::RefreshImage(
                        info.cover.to_owned(),
                        path,
                        280,
                        280,
                        Some(Arc::new(move |_| {
                            if let Some(view) = view_weak.upgrade() {
                                if view.imp().active_toplist_id.get() == toplist_id {
                                    view.apply_cover_from_file(&path_cb);
                                }
                            }
                        })),
                    ));
                }

                self.title_label.set_label(&info.name);
                let has_update = !info.update.is_empty();
                if has_update {
                    self.update_label.set_label(&info.update);
                }
                self.update_label.set_visible(has_update);
                self.meta_dot_label.set_visible(has_update);
            }
        }
    }

    impl ObjectImpl for TopListView {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();
            ensure_songlist_css();
            setup_ellipsis_tooltip(&self.title_label.get());

            let settings = Settings::new(crate::APP_ID);
            for key in ["custom-bg-opacity", "custom-bg-path"] {
                settings.connect_changed(
                    Some(key),
                    clone!(
                        #[weak(rename_to = view)]
                        obj,
                        move |_, _| {
                            view.refresh_background();
                        }
                    ),
                );
            }
            adw::StyleManager::default().connect_dark_notify(clone!(
                #[weak(rename_to = view)]
                obj,
                move |_| {
                    view.refresh_background();
                }
            ));
            let _ = self.settings.set(settings);
            obj.refresh_background();
        }
    }
    impl WidgetImpl for TopListView {}
    impl BinImpl for TopListView {}
}
