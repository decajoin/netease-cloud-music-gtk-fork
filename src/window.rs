use crate::{
    application::{Action, NeteaseCloudMusicGtk4Application},
    audio::MprisController,
    gui::*,
    model::*,
    ncmapi::NcmClient,
};
use adw::{ColorScheme, StyleManager, Toast};
use async_channel::Sender;
use gettextrs::gettext;
use gio::{Settings, SimpleAction};
use glib::{
    ParamSpec, ParamSpecEnum, ParamSpecObject, ParamSpecUInt64, Value, clone, source::Priority,
    subclass::Signal,
};
use gtk::{
    CompositeTemplate,
    gio::{self, SettingsBindFlags},
    glib,
};
use log::*;
use ncm_api::{BannersInfo, LoginInfo, SongInfo, SongList, TopList};
use once_cell::sync::{Lazy, OnceCell};
use std::{
    cell::{Cell, RefCell},
    collections::LinkedList,
    path::PathBuf,
    sync::{Arc, Mutex},
};

mod imp {

    use super::*;

    #[derive(Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/window.ui")]
    pub struct NeteaseCloudMusicGtk4Window {
        #[template_child]
        pub toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub header_bar: TemplateChild<adw::HeaderBar>,
        #[template_child]
        pub gbox: TemplateChild<Box>,
        #[template_child]
        pub window_backdrop: TemplateChild<WindowAmbientBackdrop>,
        #[template_child]
        pub toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub base_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub back_button: TemplateChild<Button>,
        #[template_child]
        pub search_button: TemplateChild<ToggleButton>,
        #[template_child]
        pub search_bar: TemplateChild<SearchBar>,
        #[template_child]
        pub search_entry: TemplateChild<SearchEntry>,
        #[template_child]
        pub search_menu: TemplateChild<MenuButton>,
        #[template_child(id = "song")]
        pub search_song_btn: TemplateChild<Button>,
        #[template_child(id = "singer")]
        pub search_singer_btn: TemplateChild<Button>,
        #[template_child(id = "album")]
        pub search_album_btn: TemplateChild<Button>,
        #[template_child(id = "lyrics")]
        pub search_lyrics_btn: TemplateChild<Button>,
        #[template_child(id = "songlist")]
        pub search_songlist_btn: TemplateChild<Button>,
        #[template_child]
        pub primary_menu_button: TemplateChild<MenuButton>,
        #[template_child]
        pub switcher_title: TemplateChild<adw::ViewSwitcher>,
        #[template_child]
        pub label_title: TemplateChild<Label>,
        #[template_child]
        pub user_button: TemplateChild<MenuButton>,
        #[template_child]
        pub player_revealer: TemplateChild<Revealer>,
        #[template_child]
        pub player_controls: TemplateChild<PlayerControls>,
        #[template_child]
        pub toplist: TemplateChild<TopListView>,
        #[template_child]
        pub discover: TemplateChild<Discover>,
        #[template_child]
        pub my_stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub my_page: TemplateChild<MyPage>,

        pub playlist_lyrics_page: OnceCell<PlayListLyricsPage>,
        pub my_songlist_page: RefCell<Option<glib::WeakRef<SearchSongListPage>>>,
        pub mini_player: RefCell<Option<MiniPlayerWindow>>,

        pub user_menus: OnceCell<UserMenus>,
        pub popover_menu: OnceCell<PopoverMenu>,
        pub settings: OnceCell<Settings>,
        pub sender: OnceCell<Sender<Action>>,
        pub stack_child: Arc<Mutex<LinkedList<(String, String)>>>,
        pub page_stack: OnceCell<PageStack>,
        pub tray_handle: RefCell<crate::gui::TrayHandle>,
        pub graceful_quitting: Cell<bool>,

        search_type: Cell<SearchType>,
        toast: RefCell<Option<Toast>>,
        user_info: RefCell<UserInfo>,
        pub current_song_id: Cell<u64>,
        pub is_playing: Cell<bool>,
        pub loaded_bg_path: RefCell<String>,
    }

    impl NeteaseCloudMusicGtk4Window {
        pub fn user_like_song_contains(&self, id: &u64) -> bool {
            self.user_info.borrow().like_songs.contains(id)
        }
        pub fn user_like_song_add(&self, id: u64) {
            self.user_info.borrow_mut().like_songs.insert(id);
        }
        pub fn user_like_song_remove(&self, id: &u64) {
            self.user_info.borrow_mut().like_songs.remove(id);
        }
        pub fn clear_user_info(&self) {
            self.user_info.take();
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NeteaseCloudMusicGtk4Window {
        const NAME: &'static str = "NeteaseCloudMusicGtk4Window";
        type Type = super::NeteaseCloudMusicGtk4Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            WindowAmbientBackdrop::ensure_type();
            klass.bind_template();
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for NeteaseCloudMusicGtk4Window {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();
            ensure_songlist_css();

            self.page_stack
                .set(PageStack::new(self.base_stack.get()))
                .unwrap();

            self.playlist_lyrics_page
                .set(PlayListLyricsPage::new())
                .unwrap();

            if let Ok(mut stack_child) = self.stack_child.lock() {
                stack_child.push_back(("discover".to_owned(), "".to_owned()));
            }

            self.toast.replace(Some(Toast::new("")));

            obj.setup_settings();
            obj.bind_settings();

            // 窗口关闭时：若是最小化到托盘仅保存进度；若是真正退出则统一走 graceful_quit 完成补报与清理
            obj.connect_close_request(|window| {
                if !window.imp().graceful_quitting.get() {
                    if window.hides_on_close() {
                        window.imp().player_controls.save_current_state();
                    } else if let Some(app) = window
                        .application()
                        .and_downcast::<crate::application::NeteaseCloudMusicGtk4Application>()
                    {
                        app.graceful_quit();
                        return glib::Propagation::Stop;
                    } else {
                        window.imp().player_controls.save_current_state();
                        window.imp().tray_handle.borrow_mut().stop();
                    }
                }
                glib::Propagation::Proceed
            });
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecEnum::builder::<SearchType>("search-type")
                        .explicit_notify()
                        .build(),
                    ParamSpecObject::builder::<Toast>("toast").build(),
                    ParamSpecUInt64::builder("uid").build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "toast" => {
                    let toast = value.get().unwrap();
                    self.toast.replace(toast);
                }
                "search-type" => {
                    let input_type = value
                        .get()
                        .expect("The value needs to be of type `SearchType`.");
                    self.search_type.replace(input_type);
                }
                "uid" => {
                    let uid = value.get().unwrap();
                    self.user_info.borrow_mut().uid = uid;
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "toast" => self.toast.borrow().to_value(),
                "search-type" => self.search_type.get().to_value(),
                "uid" => self.user_info.borrow().uid.to_value(),
                _ => unimplemented!(),
            }
        }

        fn signals() -> &'static [Signal] {
            static SIGNALS: Lazy<Vec<Signal>> = Lazy::new(|| {
                vec![
                    Signal::builder("current-song-changed")
                        .param_types([u64::static_type()])
                        .build(),
                    Signal::builder("playing-state-changed")
                        .param_types([bool::static_type()])
                        .build(),
                    Signal::builder("song-like-changed")
                        .param_types([u64::static_type(), bool::static_type()])
                        .build(),
                ]
            });
            SIGNALS.as_ref()
        }
    }
    impl WidgetImpl for NeteaseCloudMusicGtk4Window {}
    impl WindowImpl for NeteaseCloudMusicGtk4Window {}
    impl ApplicationWindowImpl for NeteaseCloudMusicGtk4Window {}
    impl adw::subclass::prelude::AdwApplicationWindowImpl for NeteaseCloudMusicGtk4Window {}
}

glib::wrapper! {
    pub struct NeteaseCloudMusicGtk4Window(ObjectSubclass<imp::NeteaseCloudMusicGtk4Window>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl NeteaseCloudMusicGtk4Window {
    pub fn new<P: glib::object::IsA<gtk::Application>>(
        application: &P,
        sender: Sender<Action>,
    ) -> Self {
        let window: NeteaseCloudMusicGtk4Window = glib::Object::builder()
            .property("application", application)
            .build();

        window.imp().sender.set(sender).unwrap();
        window.setup_widget();
        window.setup_action();
        window.init_page_data();
        window
    }

    fn setup_settings(&self) {
        let settings = Settings::new(crate::APP_ID);
        self.imp()
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    pub fn settings(&self) -> &Settings {
        self.imp().settings.get().expect("Could not get settings.")
    }

    pub fn current_song_id(&self) -> u64 {
        self.imp().current_song_id.get()
    }

    pub fn current_song(&self) -> Option<SongInfo> {
        self.imp().player_controls.get().get_current_song()
    }

    pub fn seek_to(&self, position_usec: u64) {
        self.imp().player_controls.get().seek_to(position_usec);
    }

    pub fn is_playing(&self) -> bool {
        self.imp().is_playing.get()
    }

    pub fn mini_player_if_visible(&self) -> Option<MiniPlayerWindow> {
        self.imp()
            .mini_player
            .borrow()
            .as_ref()
            .filter(|w| w.is_visible())
            .cloned()
    }

    pub fn enter_mini_player(&self) {
        let mini = {
            let mut slot = self.imp().mini_player.borrow_mut();
            if let Some(existing) = slot.as_ref() {
                existing.sync_from_main(self);
                existing.clone()
            } else {
                let w = MiniPlayerWindow::new(self);
                *slot = Some(w.clone());
                w
            }
        };
        self.set_visible(false);
        mini.present();
        GtkWindowExt::set_focus(&mini, Option::<&Widget>::None);
    }

    pub fn exit_mini_player(&self) {
        if let Some(mini) = self.imp().mini_player.borrow().as_ref() {
            mini.set_visible(false);
        }
        self.set_visible(true);
        self.present();
    }

    pub fn toggle_mini_player(&self) {
        if self.mini_player_if_visible().is_some() {
            self.exit_mini_player();
        } else {
            self.enter_mini_player();
        }
    }

    pub fn close_mini_player_for_quit(&self) {
        if let Some(mini) = self.imp().mini_player.borrow().as_ref() {
            mini.prepare_quit();
        }
    }

    pub fn set_playing_state(&self, is_playing: bool) {
        self.imp().is_playing.set(is_playing);
        if let Some(page) = self.imp().playlist_lyrics_page.get() {
            page.set_playing(is_playing);
        }
        self.emit_by_name::<()>("playing-state-changed", &[&is_playing]);
    }

    fn setup_action(&self) {
        let imp = self.imp();
        let sender_ = imp.sender.get().unwrap().clone();
        // 监测用户菜单弹出
        let popover = imp.popover_menu.get().unwrap();
        let sender = sender_.clone();
        popover.connect_child_notify(move |_| {
            sender.send_blocking(Action::TryUpdateQrCode).unwrap();
        });
        let sender = sender_.clone();
        popover.connect_show(move |_| {
            sender.send_blocking(Action::TryUpdateQrCode).unwrap();
        });

        // 绑定设置与主题
        let action_style = self.settings().create_action("style-variant");
        self.add_action(&action_style);

        // 绑定搜索按钮和搜索栏
        let search_button = imp.search_button.get();
        // let search_bar = imp.search_bar.get();
        // search_button
        //     .bind_property("active", &search_bar, "search-mode-enabled")
        //     .flags(BindingFlags::BIDIRECTIONAL)
        //     .build();
        let search_entry = imp.search_entry.get();

        // 设置搜索动作：歌单/收藏单曲页优先聚焦页内搜索，其他页面切换全站搜索
        let action_search = SimpleAction::new("search-button", None);
        action_search.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            #[weak]
            search_button,
            move |_, _| {
                if !win.focus_current_page_search() {
                    search_button.emit_clicked();
                }
            }
        ));
        self.add_action(&action_search);

        // 全局搜索快捷键（Ctrl+Shift+F）：任意页面均直接唤起顶部全站搜索
        let action_global_search = SimpleAction::new("global-search", None);
        action_global_search.connect_activate(clone!(
            #[weak]
            search_button,
            #[weak]
            search_entry,
            move |_, _| {
                if search_button.is_active() {
                    search_entry.grab_focus();
                } else {
                    search_button.emit_clicked();
                }
            }
        ));
        self.add_action(&action_global_search);

        let search_bar = imp.search_bar.get();
        search_bar.connect_search_mode_enabled_notify(clone!(
            #[weak(rename_to = win)]
            self,
            #[weak]
            search_entry,
            move |bar| {
                win.sync_chrome_immersive();
                if bar.is_search_mode() {
                    // 清空搜索框
                    search_entry.set_text("");
                    // 使搜索框获取输入焦点
                    search_entry.grab_focus();
                }
            }
        ));

        // 播放与音量控制快捷键
        let action_seek_fwd = SimpleAction::new("seek-forward", None);
        action_seek_fwd.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().seek_by(5_000_000);
            }
        ));
        self.add_action(&action_seek_fwd);

        let action_seek_bwd = SimpleAction::new("seek-backward", None);
        action_seek_bwd.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().seek_by(-5_000_000);
            }
        ));
        self.add_action(&action_seek_bwd);

        let action_vol_up = SimpleAction::new("volume-up", None);
        action_vol_up.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().adjust_volume(0.05);
            }
        ));
        self.add_action(&action_vol_up);

        let action_vol_down = SimpleAction::new("volume-down", None);
        action_vol_down.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().adjust_volume(-0.05);
            }
        ));
        self.add_action(&action_vol_down);

        let action_mute = SimpleAction::new("toggle-mute", None);
        action_mute.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().toggle_mute();
            }
        ));
        self.add_action(&action_mute);

        let action_like = SimpleAction::new("toggle-like", None);
        action_like.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().toggle_like();
            }
        ));
        self.add_action(&action_like);

        let action_playlist = SimpleAction::new("toggle-playlist", None);
        action_playlist.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.imp().player_controls.get().toggle_playlist_lyrics();
            }
        ));
        self.add_action(&action_playlist);

        let action_mini = SimpleAction::new("toggle-mini-player", None);
        action_mini.connect_activate(clone!(
            #[weak(rename_to = win)]
            self,
            move |_, _| {
                win.toggle_mini_player();
            }
        ));
        self.add_action(&action_mini);

        // 设置返回键功能
        let action_back = SimpleAction::new("back-button", None);
        self.add_action(&action_back);

        let sender = sender_;
        action_back.connect_activate(move |_, _| {
            sender.send_blocking(Action::PageBack).unwrap();
        });
    }

    fn bind_settings(&self) {
        let style = StyleManager::default();
        self.settings()
            .bind("style-variant", &style, "color-scheme")
            .mapping(|themes, _| {
                let themes = themes
                    .get::<String>()
                    .expect("The variant needs to be of type `String`.");
                let scheme = match themes.as_str() {
                    "system" => ColorScheme::Default,
                    "light" => ColorScheme::ForceLight,
                    "dark" => ColorScheme::ForceDark,
                    _ => ColorScheme::Default,
                };
                Some(scheme.to_value())
            })
            .build();

        let sync_theme_class = |win: &Self, is_dark: bool| {
            if is_dark {
                win.remove_css_class("app-theme-light");
                win.add_css_class("app-theme-dark");
            } else {
                win.remove_css_class("app-theme-dark");
                win.add_css_class("app-theme-light");
            }
        };
        sync_theme_class(self, style.is_dark());
        style.connect_dark_notify(clone!(
            #[weak(rename_to = win)]
            self,
            move |mgr| {
                let is_dark = mgr.is_dark();
                if is_dark {
                    win.remove_css_class("app-theme-light");
                    win.add_css_class("app-theme-dark");
                } else {
                    win.remove_css_class("app-theme-dark");
                    win.add_css_class("app-theme-light");
                }
                win.refresh_window_backdrop();
            }
        ));

        self.settings()
            .bind("exit-switch", self, "hide-on-close")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        for key in ["custom-bg-path", "custom-bg-opacity", "custom-bg-blur"] {
            self.settings().connect_changed(
                Some(key),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| {
                        win.refresh_window_backdrop();
                    }
                ),
            );
        }
        self.refresh_window_backdrop();
    }

    pub fn refresh_window_backdrop(&self) {
        let imp = self.imp();
        let settings = self.settings();
        let opacity = settings.double("custom-bg-opacity").clamp(0.0, 1.0);
        let blur = settings.double("custom-bg-blur").clamp(0.0, 24.0);
        let bg_path = settings.string("custom-bg-path").to_string();

        let backdrop = imp.window_backdrop.get();
        backdrop.set_intensity(opacity);
        backdrop.set_blur_radius(blur);

        if *imp.loaded_bg_path.borrow() == bg_path {
            return;
        }
        imp.loaded_bg_path.replace(bg_path.clone());

        if bg_path.is_empty() {
            backdrop.set_custom_texture(None);
            return;
        }

        let path = PathBuf::from(&bg_path);
        if !path.is_file() {
            backdrop.set_custom_texture(None);
            return;
        }

        let win_weak = self.downgrade();
        let expected_path = bg_path;
        crate::utils::decode_texture_async(path, 2560, 1600, move |tex| {
            if let Some(win) = win_weak.upgrade() {
                if *win.imp().loaded_bg_path.borrow() == expected_path {
                    win.imp().window_backdrop.set_custom_texture(tex);
                }
            }
        });
    }

    fn update_backdrop_song_palette(&self, song: &SongInfo) {
        if song.id == 0 {
            return;
        }
        let cache = &*crate::path::CACHE;
        let candidates = if song.album_id != 0 {
            vec![
                cache.join(format!("{}-cover.jpg", song.album_id)),
                cache.join(format!("{}-thumb.jpg", song.album_id)),
                cache.join(format!("song-{}-cover.jpg", song.id)),
                cache.join(format!("song-{}-thumb.jpg", song.id)),
            ]
        } else {
            vec![
                cache.join(format!("song-{}-cover.jpg", song.id)),
                cache.join(format!("song-{}-thumb.jpg", song.id)),
            ]
        };

        for p in &candidates {
            if p.is_file() {
                if let Some(palette) = crate::utils::extract_ambient_palette(p) {
                    self.imp().window_backdrop.set_palette(palette);
                    return;
                }
            }
        }

        if song.pic_url.is_empty() {
            return;
        }
        let Some(sender) = self.imp().sender.get() else {
            return;
        };
        let dl_path = if song.album_id != 0 {
            cache.join(format!("{}-thumb.jpg", song.album_id))
        } else {
            cache.join(format!("song-{}-thumb.jpg", song.id))
        };
        let win_weak = glib::SendWeakRef::from(self.downgrade());
        let expected_id = song.id;
        let path_cb = dl_path.clone();
        let _ = sender.send_blocking(Action::DownloadImage(
            song.pic_url.clone(),
            dl_path,
            160,
            160,
            Some(Arc::new(move |_| {
                if let Some(win) = win_weak.upgrade() {
                    if win.current_song_id() == expected_id && path_cb.is_file() {
                        if let Some(palette) = crate::utils::extract_ambient_palette(&path_cb) {
                            win.imp().window_backdrop.set_palette(palette);
                        }
                    }
                }
            })),
        ));
    }

    fn setup_widget(&self) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        let primary_menu_button = imp.primary_menu_button.get();
        let popover = primary_menu_button.popover().unwrap();
        let popover = popover.downcast::<gtk::PopoverMenu>().unwrap();
        let theme = crate::gui::ThemeSelector::new();
        popover.add_child(&theme, "theme");

        let user_menus = UserMenus::new(sender.clone());

        let user_button = imp.user_button.get();
        let popover = user_button.popover().unwrap();
        let popover = popover.downcast::<PopoverMenu>().unwrap();
        popover.add_child(&user_menus.qrbox, "user_popover");

        imp.user_menus.set(user_menus).unwrap();
        imp.popover_menu.set(popover).unwrap();
    }

    pub fn get_uid(&self) -> u64 {
        self.property::<u64>("uid")
    }

    pub fn set_uid(&self, val: u64) {
        self.set_property("uid", val);
    }

    pub fn is_logined(&self) -> bool {
        self.get_uid() != 0u64
    }

    pub fn logout(&self) {
        let imp = self.imp();
        imp.clear_user_info();
        if let Some(user_menus) = imp.user_menus.get() {
            user_menus.clear_user_avatar();
        }
        let user_button = imp.user_button.get();
        user_button.set_icon_name("avatar-default-symbolic");
        user_button.remove_css_class("has-avatar");
        user_button.set_tooltip_text(None);
    }

    pub fn get_song_likes(&self, sis: &[SongInfo]) -> Vec<bool> {
        sis.iter()
            .map(|si| self.imp().user_like_song_contains(&si.id))
            .collect()
    }

    pub fn set_like_song(&self, id: u64, val: bool) {
        let imp = self.imp();
        if let Some(song) = imp.player_controls.get().get_current_song() {
            if song.id == id {
                imp.player_controls.get().set_property("like", val);
            }
        }

        if val {
            imp.user_like_song_add(id);
        } else {
            imp.user_like_song_remove(&id);
        }
        self.emit_by_name::<()>("song-like-changed", &[&id, &val]);
    }

    pub fn set_user_like_songs(&self, song_ids: &[u64]) {
        let imp = self.imp();
        song_ids
            .iter()
            .for_each(|id| imp.user_like_song_add(id.to_owned()));
        // 登录后同步刷新启动时从本地恢复的当前歌曲红心状态
        if let Some(song) = imp.player_controls.get().get_current_song() {
            let liked = imp.user_like_song_contains(&song.id);
            imp.player_controls.get().set_property("like", liked);
            self.emit_by_name::<()>("song-like-changed", &[&song.id, &liked]);
        }
    }

    pub fn set_user_qrimage(&self, path: PathBuf) {
        let user_menus = self.imp().user_menus.get().unwrap();
        user_menus.set_qrimage(path);
    }

    pub fn set_user_qrimage_timeout(&self) {
        let user_menus = self.imp().user_menus.get().unwrap();
        user_menus.set_qrimage_timeout();
    }

    pub fn is_user_menu_active(&self, menu: UserMenuChild) -> bool {
        self.imp().user_menus.get().unwrap().is_menu_active(menu)
    }

    pub fn switch_user_menu_to_phone(&self) {
        let popover = self.imp().popover_menu.get().unwrap();
        let user_menus = self.imp().user_menus.get().unwrap();
        user_menus.switch_menu(UserMenuChild::Phone, popover);
    }

    pub fn switch_user_menu_to_qr(&self) {
        let popover = self.imp().popover_menu.get().unwrap();
        let user_menus = self.imp().user_menus.get().unwrap();
        user_menus.switch_menu(UserMenuChild::Qr, popover);
    }

    pub fn switch_user_menu_to_user(&self, login_info: LoginInfo, _menu: UserMenuChild) {
        let imp = self.imp();
        let popover = imp.popover_menu.get().unwrap();
        let user_menus = imp.user_menus.get().unwrap();
        user_menus.switch_menu(UserMenuChild::User, popover);
        let display_name = if login_info.vip_type == 0 {
            login_info.nickname
        } else {
            format!("👑{}", login_info.nickname)
        };
        user_menus.set_user_name(display_name.clone());
        imp.user_button.set_tooltip_text(Some(&display_name));
    }

    fn apply_avatar_texture(&self, texture: &gtk::gdk::Texture) {
        let imp = self.imp();
        if let Some(user_menus) = imp.user_menus.get() {
            user_menus.set_user_avatar_texture(texture);
        }
        let user_button = imp.user_button.get();
        let avatar = adw::Avatar::new(26, None, false);
        avatar.set_halign(Align::Center);
        avatar.set_valign(Align::Center);
        avatar.set_custom_image(Some(texture));
        avatar.add_css_class("header-user-avatar");
        user_button.set_child(Some(&avatar));
        user_button.add_css_class("has-avatar");
    }

    pub fn set_avatar(&self, url: String, path: PathBuf) {
        let mut need_download = true;
        if let Ok(texture) = gtk::gdk::Texture::from_filename(&path) {
            self.apply_avatar_texture(&texture);
            if texture.width() >= 100 && texture.height() >= 100 {
                need_download = false;
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
        if !need_download {
            return;
        }
        if let Some(sender) = self.imp().sender.get() {
            let win_weak = glib::SendWeakRef::from(self.downgrade());
            let path_cb = path.clone();
            let _ = sender.send_blocking(Action::DownloadImage(
                url,
                path,
                128,
                128,
                Some(Arc::new(move |_| {
                    if let Some(win) = win_weak.upgrade() {
                        if let Ok(texture) = gtk::gdk::Texture::from_filename(&path_cb) {
                            win.apply_avatar_texture(&texture);
                        }
                    }
                })),
            ));
        }
    }

    pub fn add_toast(&self, mes: String) {
        let pre = self.property::<Toast>("toast");

        let toast = Toast::builder()
            .title(glib::markup_escape_text(&mes))
            .priority(adw::ToastPriority::High)
            .build();
        self.set_property("toast", &toast);
        self.imp().toast_overlay.add_toast(toast);

        // seems that dismiss will clear something used by animation
        // cause adw_animation_skip emit 'done' segfault on closure(https://github.com/gmg137/netease-cloud-music-gtk/issues/202)
        // delay to wait for animation skipped/done
        crate::MAINCONTEXT.spawn_local_with_priority(Priority::DEFAULT_IDLE, async move {
            glib::timeout_future(std::time::Duration::from_millis(500)).await;
            // removed from overlay toast queue by signal
            pre.dismiss();
        });
    }

    pub fn add_carousel(&self, banner: BannersInfo) {
        let discover = self.imp().discover.get();
        discover.add_carousel(banner);
    }

    pub fn setup_top_picks(&self, song_list: Vec<SongList>) {
        let discover = self.imp().discover.get();
        discover.setup_top_picks(song_list);
    }

    pub fn setup_new_albums(&self, song_list: Vec<SongList>) {
        let discover = self.imp().discover.get();
        discover.setup_new_albums(song_list);
    }

    pub fn add_play(&self, song_info: SongInfo) {
        let player_controls = self.imp().player_controls.get();
        player_controls.add_song(song_info);
    }

    pub fn add_play_next(&self, song_info: SongInfo) -> bool {
        let player_controls = self.imp().player_controls.get();
        let should_play = player_controls.add_play_next(song_info);
        if !should_play && self.page_cur_playlist_lyrics_page() {
            let sis = player_controls.get_list();
            let si = player_controls
                .get_current_song()
                .unwrap_or_else(crate::utils::empty_song_info);
            let page = self.imp().playlist_lyrics_page.get().unwrap();
            page.init_page(&sis, si, &self.get_song_likes(&sis));
            page.bind_current_song(self);
        }
        should_play
    }

    fn focus_current_page_search(&self) -> bool {
        let Some(stack) = self.imp().page_stack.get() else {
            return false;
        };
        if stack.len() <= 1 {
            return false;
        }
        let cur = stack.top_page().child();
        if let Some(page) = cur.downcast_ref::<SonglistPage>() {
            return page.focus_search();
        }
        if let Some(page) = cur.downcast_ref::<SearchSongPage>() {
            return page.focus_search();
        }
        if let Some(page) = cur.downcast_ref::<PlayRecordPage>() {
            return page.focus_search();
        }
        false
    }

    pub fn play_from_list(&self, sis: Vec<SongInfo>, song_info: SongInfo) {
        let player_controls = self.imp().player_controls.get();
        let target = player_controls.add_list_and_select(sis, song_info);
        let sender = self.imp().sender.get().unwrap();
        sender.send_blocking(Action::Play(target)).unwrap();
    }

    pub fn remove_from_playlist(&self, song_info: SongInfo) {
        let player_controls = self.imp().player_controls.get();
        player_controls.remove_song(song_info);

        let sis = player_controls.get_list();
        let si = player_controls.get_current_song().unwrap_or(crate::utils::empty_song_info());

        self.init_playlist_lyrics_page(sis, si.to_owned());

        if si.id == 0 {
            let player_revealer = self.imp().player_revealer.get();
            player_revealer.set_reveal_child(false);
            player_revealer.set_visible(false);
            player_revealer.set_reveal_child(false);
            let sender = self.imp().sender.get().unwrap();
            sender.send_blocking(Action::PageBack).unwrap();
        }
    }

    pub fn add_playlist(&self, sis: Vec<SongInfo>, is_play: bool) {
        let player_controls = self.imp().player_controls.get();
        player_controls.add_list(sis);
        let sender = self.imp().sender.get().unwrap();
        if is_play {
            sender.send_blocking(Action::PlayListStart).unwrap();
        }
    }

    // 追加歌曲到播放列表末尾，返回实际追加的歌曲（已过滤灰歌/去重）
    pub fn append_playlist(&self, list: &mut Vec<SongInfo>) -> Vec<SongInfo> {
        let player_controls = self.imp().player_controls.get();
        player_controls.append_list(list)
    }

    // 心动模式开启/关闭时同步按钮状态
    pub fn set_heartbeat_active(&self, active: bool) {
        let player_controls = self.imp().player_controls.get();
        player_controls.set_heartbeat_active(active);
    }

    // 私人 FM 开启/关闭时同步垃圾桶按钮可见性
    pub fn set_personal_fm_active(&self, active: bool) {
        let player_controls = self.imp().player_controls.get();
        player_controls.set_personal_fm_active(active);
    }

    // 私人 FM 跳过不喜欢歌曲并刷新播放列表页（若当前停留在列表页）
    pub fn fm_trash_current(&self, song: SongInfo) -> Option<SongInfo> {
        let player_controls = self.imp().player_controls.get();
        let next = player_controls.fm_trash_current(song);
        if self.page_cur_playlist_lyrics_page() {
            let sis = player_controls.get_list();
            let si = next
                .clone()
                .or_else(|| player_controls.get_current_song())
                .unwrap_or_else(crate::utils::empty_song_info);
            let page = self.imp().playlist_lyrics_page.get().unwrap();
            page.init_page(&sis, si, &self.get_song_likes(&sis));
            page.bind_current_song(self);
        }
        next
    }

    // 根据 song_id 定位播放位置（心动模式追加续播前使用）
    pub fn sync_playlist_position(&self, song_id: u64) {
        let player_controls = self.imp().player_controls.get();
        player_controls.sync_playlist_position(song_id);
    }

    pub fn playlist_position(&self) -> usize {
        let player_controls = self.imp().player_controls.get();
        player_controls.playlist_position()
    }

    // 从头播放列表第一首（心动模式列表循环追加失败时的回退）
    pub fn playlist_first_restart(&self) -> Option<SongInfo> {
        let player_controls = self.imp().player_controls.get();
        player_controls.playlist_first_restart()
    }

    pub fn playlist_start(&self) {
        let sender = self.imp().sender.get().unwrap();
        let player_controls = self.imp().player_controls.get();
        if let Some(song_info) = player_controls.get_current_song() {
            sender.send_blocking(Action::Play(song_info)).unwrap();
            return;
        }
        sender
            .send_blocking(Action::AddToast(gettext("No playable songs found！")))
            .unwrap();
    }

    pub fn play_next(&self) {
        let player_controls = self.imp().player_controls.get();
        player_controls.next_song();
    }

    pub fn play(&self, song_info: SongInfo) {
        let id = song_info.id;
        self.update_backdrop_song_palette(&song_info);
        let player_controls = self.imp().player_controls.get();
        player_controls.set_property("like", self.imp().user_like_song_contains(&id));
        player_controls.play(song_info);
        self.show_player_bar();
        self.imp().current_song_id.set(id);
        self.emit_by_name::<()>("current-song-changed", &[&id]);
    }

    pub fn init_page_data(&self) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();

        // 初始化我的页面
        let my_page = imp.my_page.get();
        my_page.set_sender(sender.clone());

        // 初始化播放栏
        let player_controls = imp.player_controls.get();
        player_controls.set_sender(sender.clone());

        // 恢复播放列表UI（如果有保存的播放列表）
        if player_controls.restore_playlist_ui() {
            if let Some(song) = player_controls.get_current_song() {
                imp.current_song_id.set(song.id);
                self.update_backdrop_song_palette(&song);
            }
            let player_revealer = imp.player_revealer.get();
            player_revealer.set_visible(true);
            player_revealer.set_reveal_child(true);
        }

        // 初始化发现页
        let discover = imp.discover.get();
        discover.set_sender(sender.clone());
        discover.init_page();

        // 初始化榜单
        sender.send_blocking(Action::GetToplist).unwrap();
        let toplist = imp.toplist.get();
        toplist.set_sender(sender.clone());

        // 初始化播放列表页
        let playlist_lyrics_page = imp.playlist_lyrics_page.get().unwrap();
        playlist_lyrics_page.set_sender(sender.clone());

        let page_stack = imp.page_stack.get().unwrap();
        page_stack.set_transition_type(StackTransitionType::Crossfade);
        page_stack.set_transition_duration(100); // default 200

        // 启动系统托盘
        imp.tray_handle.borrow_mut().start(sender.clone());

        // 初始化顶底栏融合与全局窗口氛围背景状态
        self.sync_chrome_immersive();
    }

    pub fn init_toplist(&self, list: Vec<TopList>) {
        let toplist = self.imp().toplist.get();
        toplist.init_sidebar(list);
    }

    pub fn update_toplist(&self, list: Vec<SongInfo>) {
        let toplist = self.imp().toplist.get();
        toplist.update_songs_list(
            &list,
            &list
                .iter()
                .map(|si| self.imp().user_like_song_contains(&si.id))
                .collect::<Vec<bool>>(),
        );
    }

    // page routing
    fn page_widget_switch(&self, need_back: bool) {
        let imp = self.imp();
        let switcher_title = imp.switcher_title.get();
        let label_title = imp.label_title.get();
        let back_button = imp.back_button.get();

        let visible = need_back;
        back_button.set_visible(visible);
        label_title.set_visible(visible);
        switcher_title.set_visible(!visible);
        self.sync_chrome_immersive();
    }

    /// 按当前页面类型切换顶栏/底栏沉浸穿透模式与全局窗口氛围背景：
    /// - 歌词页：全屏专属动态流体背景，顶底双穿透；
    /// - 歌单/专辑详情页：专属封面顶部氛围晕染，顶部穿透；
    /// - 其余常规浏览页（发现/榜单/我的/听歌排行/搜索/歌单网格等）：启用全局窗口背景（自定义图或当前曲封面微光）并融合透明顶底栏。
    /// 当全局搜索栏展开时暂时退出顶部穿透，防止搜索栏遮挡页面顶部内容。
    fn sync_chrome_immersive(&self) {
        let imp = self.imp();
        let Some(page_stack) = imp.page_stack.get() else {
            return;
        };
        let cur = page_stack.top_page().child();
        let tv = imp.toolbar_view.get();
        let backdrop = imp.window_backdrop.get();
        let searching = imp.search_bar.is_search_mode();
        tv.remove_css_class("chrome-immersive");
        tv.remove_css_class("chrome-top-immersive");
        tv.remove_css_class("chrome-bottom-immersive");
        tv.remove_css_class("chrome-browsing-top");
        tv.remove_css_class("chrome-browsing-bottom");

        if cur.is::<PlayListLyricsPage>() {
            backdrop.set_visible(false);
            tv.set_extend_content_to_top_edge(!searching);
            tv.set_extend_content_to_bottom_edge(true);
            if !searching {
                tv.add_css_class("chrome-immersive");
            } else {
                tv.add_css_class("chrome-bottom-immersive");
            }
        } else if cur.is::<SonglistPage>() {
            backdrop.set_visible(false);
            tv.set_extend_content_to_top_edge(!searching);
            tv.set_extend_content_to_bottom_edge(false);
            if !searching {
                tv.add_css_class("chrome-top-immersive");
            }
        } else {
            backdrop.set_visible(true);
            tv.set_extend_content_to_top_edge(!searching);
            tv.set_extend_content_to_bottom_edge(true);
            if !searching {
                tv.add_css_class("chrome-browsing-top");
            }
            tv.add_css_class("chrome-browsing-bottom");
        }
    }
    pub fn page_set_info(&self, title: &str) {
        let imp = self.imp();
        let label_title = imp.label_title.get();

        label_title.set_label(title);
    }
    // same name will clear old page
    pub fn page_new_with_name(
        &self,
        name: &str,
        page: &impl glib::object::IsA<Widget>,
        title: &str,
    ) {
        let imp = self.imp();
        let stack = imp.page_stack.get().unwrap();
        // stack.set_transition_type(StackTransitionType::SlideLeft);
        let stack_page = stack.new_page_with_name(page, name);
        stack_page.set_title(title);
        self.page_set_info(title);
        self.page_widget_switch(true);
    }
    pub fn page_new(&self, page: &impl glib::object::IsA<Widget>, title: &str, name: &str) {
        let imp = self.imp();
        let stack = imp.page_stack.get().unwrap();
        if stack.len() > 1 {
            let top_page = stack.top_page();
            if top_page.title().unwrap() == title {
                if let Some(n) = top_page.name() {
                    if n == name {
                        return;
                    }
                } else {
                    return;
                }
            }
        }
        // stack.set_transition_type(StackTransitionType::SlideLeft);
        let stack_page = stack.new_page(page);
        stack_page.set_title(title);
        stack_page.set_name(name);
        self.page_set_info(title);
        self.page_widget_switch(true);
    }
    pub fn page_back(&self) -> Option<Widget> {
        let imp = self.imp();
        let stack = imp.page_stack.get().unwrap();

        // stack.set_transition_type(StackTransitionType::UnderRight);
        stack.back_page();

        if stack.len() > 1 {
            let top_page = stack.top_page();
            self.page_set_info(top_page.title().unwrap().to_string().as_str());
            self.page_widget_switch(true);
        } else {
            self.page_widget_switch(false);
        }
        None
    }
    pub fn register_my_songlist_page(&self, page: &SearchSongListPage) {
        self.imp()
            .my_songlist_page
            .replace(Some(page.downgrade()));
    }

    pub fn get_my_songlist_page(&self) -> Option<SearchSongListPage> {
        self.imp()
            .my_songlist_page
            .borrow()
            .as_ref()
            .and_then(|w| w.upgrade())
    }

    pub fn update_top_page_title(&self, title: &str) {
        let imp = self.imp();
        if let Some(stack) = imp.page_stack.get() {
            if stack.len() > 1 {
                let top_page = stack.top_page();
                top_page.set_title(title);
                self.page_set_info(title);
            }
        }
    }

    pub fn show_create_playlist_dialog(
        &self,
        auto_add_song: Option<SongInfo>,
        on_created: Option<std::rc::Rc<dyn Fn(crate::ncmapi::UserPlaylistBrief)>>,
    ) {
        use adw::prelude::*;

        let Some(sender) = self.imp().sender.get().cloned() else {
            return;
        };

        let dialog = adw::Dialog::builder()
            .title(gettext("New Playlist"))
            .content_width(380)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        toolbar_view.add_top_bar(&header);

        let content_box = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(16)
            .margin_top(8)
            .margin_bottom(18)
            .margin_start(16)
            .margin_end(16)
            .build();

        let form_list = ListBox::builder()
            .selection_mode(SelectionMode::None)
            .build();
        form_list.add_css_class("boxed-list");

        let name_row = adw::EntryRow::builder()
            .title(gettext("Playlist name"))
            .build();
        let private_row = adw::SwitchRow::builder()
            .title(gettext("Private playlist"))
            .subtitle(gettext("Only visible to you"))
            .build();
        form_list.append(&name_row);
        form_list.append(&private_row);
        content_box.append(&form_list);

        if let Some(ref song) = auto_add_song {
            let note = Label::builder()
                .label(crate::utils::gettext_f(
                    "Will also add [{name}] after creation",
                    &[("name", &song.name)],
                ))
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            note.add_css_class("playlist-picker-section-hint");
            content_box.append(&note);
        }

        let btn_box = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .halign(Align::End)
            .margin_top(4)
            .build();

        let cancel_btn = Button::builder()
            .label(gettext("Cancel"))
            .build();
        cancel_btn.add_css_class("pill");

        let create_btn = Button::builder()
            .label(gettext("Create"))
            .sensitive(false)
            .build();
        create_btn.add_css_class("hero-play-btn");

        btn_box.append(&cancel_btn);
        btn_box.append(&create_btn);
        content_box.append(&btn_box);

        toolbar_view.set_content(Some(&content_box));
        dialog.set_child(Some(&toolbar_view));

        let create_btn_sync = create_btn.clone();
        name_row.connect_changed(move |row| {
            create_btn_sync.set_sensitive(!row.text().trim().is_empty());
        });

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });

        let submit: std::rc::Rc<dyn Fn()> = {
            let name_row = name_row.clone();
            let private_row = private_row.clone();
            let create_btn = create_btn.clone();
            let sender = sender.clone();
            let dialog_weak = glib::SendWeakRef::from(dialog.downgrade());
            let auto_add = auto_add_song.clone();
            let on_created = on_created.clone();
            std::rc::Rc::new(move || {
                let name = name_row.text().trim().to_string();
                if name.is_empty() || !create_btn.is_sensitive() {
                    return;
                }
                create_btn.set_sensitive(false);
                let is_private = private_row.is_active();
                let btn_weak = glib::SendWeakRef::from(create_btn.downgrade());
                let dlg_weak = dialog_weak.clone();
                let on_created_inner = on_created.clone();
                let (tx, rx) = async_channel::bounded::<Option<crate::ncmapi::UserPlaylistBrief>>(1);
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(res) = rx.recv().await {
                        if let Some(brief) = res {
                            if let Some(cb) = on_created_inner {
                                cb(brief);
                            }
                            if let Some(d) = dlg_weak.upgrade() {
                                d.close();
                            }
                        } else if let Some(btn) = btn_weak.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                });
                let _ = sender.send_blocking(Action::CreatePlaylist(
                    name,
                    is_private,
                    auto_add.clone(),
                    Arc::new(move |res| {
                        let _ = tx.send_blocking(res);
                    }),
                ));
            })
        };

        let submit_btn = submit.clone();
        create_btn.connect_clicked(move |_| submit_btn());
        let submit_enter = submit.clone();
        name_row.connect_entry_activated(move |_| submit_enter());

        dialog.present(Some(self));
        name_row.grab_focus();
    }

    pub fn show_rename_playlist_dialog(
        &self,
        playlist_id: u64,
        current_name: String,
        on_renamed: std::rc::Rc<dyn Fn(String)>,
    ) {
        use adw::prelude::*;

        let Some(sender) = self.imp().sender.get().cloned() else {
            return;
        };

        let dialog = adw::Dialog::builder()
            .title(gettext("Rename playlist"))
            .content_width(380)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        toolbar_view.add_top_bar(&header);

        let content_box = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(16)
            .margin_top(8)
            .margin_bottom(18)
            .margin_start(16)
            .margin_end(16)
            .build();

        let form_list = ListBox::builder()
            .selection_mode(SelectionMode::None)
            .build();
        form_list.add_css_class("boxed-list");

        let name_row = adw::EntryRow::builder()
            .title(gettext("Playlist name"))
            .text(&current_name)
            .build();
        form_list.append(&name_row);
        content_box.append(&form_list);

        let btn_box = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .halign(Align::End)
            .margin_top(4)
            .build();

        let cancel_btn = Button::builder()
            .label(gettext("Cancel"))
            .build();
        cancel_btn.add_css_class("pill");

        let save_btn = Button::builder()
            .label(gettext("Save"))
            .sensitive(false)
            .build();
        save_btn.add_css_class("hero-play-btn");

        btn_box.append(&cancel_btn);
        btn_box.append(&save_btn);
        content_box.append(&btn_box);

        toolbar_view.set_content(Some(&content_box));
        dialog.set_child(Some(&toolbar_view));

        let orig_name = current_name.clone();
        let save_btn_sync = save_btn.clone();
        name_row.connect_changed(move |row| {
            let t = row.text();
            let trimmed = t.trim();
            save_btn_sync.set_sensitive(!trimmed.is_empty() && trimmed != orig_name.trim());
        });

        let dlg_cancel = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(d) = dlg_cancel.upgrade() {
                d.close();
            }
        });

        let submit: std::rc::Rc<dyn Fn()> = {
            let name_row = name_row.clone();
            let save_btn = save_btn.clone();
            let sender = sender.clone();
            let dialog_weak = glib::SendWeakRef::from(dialog.downgrade());
            let on_renamed = on_renamed.clone();
            std::rc::Rc::new(move || {
                let new_name = name_row.text().trim().to_string();
                if new_name.is_empty() || !save_btn.is_sensitive() {
                    return;
                }
                save_btn.set_sensitive(false);
                let btn_weak = glib::SendWeakRef::from(save_btn.downgrade());
                let dlg_weak = dialog_weak.clone();
                let on_renamed_inner = on_renamed.clone();
                let name_cb = new_name.clone();
                let (tx, rx) = async_channel::bounded::<bool>(1);
                glib::MainContext::default().spawn_local(async move {
                    if let Ok(ok) = rx.recv().await {
                        if ok {
                            on_renamed_inner(name_cb);
                            if let Some(d) = dlg_weak.upgrade() {
                                d.close();
                            }
                        } else if let Some(btn) = btn_weak.upgrade() {
                            btn.set_sensitive(true);
                        }
                    }
                });
                let _ = sender.send_blocking(Action::RenamePlaylist(
                    playlist_id,
                    new_name,
                    Arc::new(move |ok| {
                        let _ = tx.send_blocking(ok);
                    }),
                ));
            })
        };

        let submit_btn = submit.clone();
        save_btn.connect_clicked(move |_| submit_btn());
        let submit_enter = submit.clone();
        name_row.connect_entry_activated(move |_| submit_enter());

        dialog.present(Some(self));
        name_row.grab_focus();
    }

    pub fn show_delete_playlist_dialog(&self, playlist_id: u64, playlist_name: String) {
        use adw::prelude::*;

        let Some(sender) = self.imp().sender.get().cloned() else {
            return;
        };

        let heading = gettext("Delete playlist?");
        let body = crate::utils::gettext_f(
            "Playlist [{name}] will be permanently deleted.",
            &[("name", &playlist_name)],
        );
        let alert = adw::AlertDialog::new(Some(&heading), Some(&body));
        alert.add_responses(&[
            ("cancel", &gettext("Cancel")),
            ("delete", &gettext("Delete")),
        ]);
        alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("cancel"));
        alert.set_close_response("cancel");

        alert.connect_response(None, move |_dlg, response| {
            if response == "delete" {
                let _ = sender.send_blocking(Action::DeletePlaylist(
                    playlist_id,
                    playlist_name.clone(),
                ));
            }
        });
        alert.present(Some(self));
    }

    pub fn show_add_to_playlist_dialog(&self, song: SongInfo) {
        use adw::prelude::*;

        let Some(sender) = self.imp().sender.get().cloned() else {
            return;
        };

        let dialog = adw::Dialog::builder()
            .title(gettext("Add to Playlist"))
            .content_width(420)
            .content_height(480)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();

        let refresh_btn = Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text(gettext("Refresh playlists"))
            .focusable(false)
            .build();
        refresh_btn.add_css_class("flat");
        header.pack_start(&refresh_btn);

        let new_pl_btn = Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(gettext("Create new playlist"))
            .focusable(false)
            .build();
        new_pl_btn.add_css_class("flat");
        header.pack_start(&new_pl_btn);
        toolbar_view.add_top_bar(&header);

        let content_box = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(10)
            .margin_top(6)
            .margin_bottom(12)
            .hexpand(true)
            .vexpand(true)
            .build();

        // Compact track summary bar
        let song_bar = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .margin_start(16)
            .margin_end(16)
            .valign(Align::Center)
            .build();
        song_bar.add_css_class("playlist-picker-song-bar");

        let song_icon_box = gtk::Box::builder()
            .width_request(36)
            .height_request(36)
            .halign(Align::Center)
            .valign(Align::Center)
            .overflow(Overflow::Hidden)
            .build();
        song_icon_box.add_css_class("playlist-picker-cover");
        let song_img = Image::builder()
            .icon_name("audio-x-generic-symbolic")
            .pixel_size(36)
            .halign(Align::Center)
            .valign(Align::Center)
            .build();
        let mut song_thumb = crate::path::CACHE.clone();
        if song.album_id != 0 {
            song_thumb.push(format!("{}-thumb.jpg", song.album_id));
        } else {
            song_thumb.push(format!("song-{}-thumb.jpg", song.id));
        }
        if let Ok(tex) = gdk::Texture::from_filename(&song_thumb) {
            song_img.set_paintable(Some(&tex));
        }
        song_icon_box.append(&song_img);
        song_bar.append(&song_icon_box);

        let song_meta = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(Align::Center)
            .build();
        let title_lbl = Label::builder()
            .label(&song.name)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        title_lbl.add_css_class("heading");
        let artist_lbl = Label::builder()
            .label(&song.singer)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .build();
        artist_lbl.add_css_class("dim-label");
        artist_lbl.add_css_class("caption");
        song_meta.append(&title_lbl);
        song_meta.append(&artist_lbl);
        song_bar.append(&song_meta);
        content_box.append(&song_bar);

        let hint_lbl = Label::builder()
            .label(gettext("Choose a playlist to add to"))
            .xalign(0.0)
            .margin_start(20)
            .margin_end(16)
            .margin_top(2)
            .build();
        hint_lbl.add_css_class("playlist-picker-section-hint");
        content_box.append(&hint_lbl);

        let overlay = Overlay::builder().hexpand(true).vexpand(true).build();
        let scroll = ScrolledWindow::builder()
            .hexpand(true)
            .vexpand(true)
            .hscrollbar_policy(PolicyType::Never)
            .build();
        scroll.add_css_class("songlist-scroll");

        let list_box = ListBox::builder()
            .selection_mode(SelectionMode::None)
            .valign(Align::Start)
            .margin_start(16)
            .margin_end(16)
            .margin_top(2)
            .margin_bottom(8)
            .build();
        list_box.add_css_class("boxed-list");
        scroll.set_child(Some(&list_box));
        overlay.set_child(Some(&scroll));

        let spinner = Spinner::builder()
            .halign(Align::Center)
            .valign(Align::Center)
            .width_request(36)
            .height_request(36)
            .spinning(true)
            .build();
        overlay.add_overlay(&spinner);

        let empty_lbl = Label::builder()
            .label(gettext("No created playlists found"))
            .halign(Align::Center)
            .valign(Align::Center)
            .visible(false)
            .build();
        empty_lbl.add_css_class("dim-label");
        overlay.add_overlay(&empty_lbl);

        content_box.append(&overlay);
        toolbar_view.set_content(Some(&content_box));
        dialog.set_child(Some(&toolbar_view));

        let populate: std::rc::Rc<dyn Fn(bool)> = {
            let sender = sender.clone();
            let list_box = list_box.clone();
            let spinner = spinner.clone();
            let empty_lbl = empty_lbl.clone();
            let dialog = dialog.clone();
            let song = song.clone();
            std::rc::Rc::new(move |force_refresh: bool| {
                while let Some(child) = list_box.last_child() {
                    list_box.remove(&child);
                }
                empty_lbl.set_visible(false);
                spinner.set_spinning(true);

                let list_box_weak = glib::SendWeakRef::from(list_box.downgrade());
                let spinner_weak = glib::SendWeakRef::from(spinner.downgrade());
                let empty_weak = glib::SendWeakRef::from(empty_lbl.downgrade());
                let dialog_weak = glib::SendWeakRef::from(dialog.downgrade());
                let sender_inner = sender.clone();
                let song_inner = song.clone();

                let _ = sender.send_blocking(Action::FetchUserCreatedPlaylists(
                    force_refresh,
                    Arc::new(move |playlists| {
                        let (Some(lb), Some(sp), Some(el)) = (
                            list_box_weak.upgrade(),
                            spinner_weak.upgrade(),
                            empty_weak.upgrade(),
                        ) else {
                            return;
                        };
                        sp.set_spinning(false);
                        let Some(pls) = playlists else {
                            el.set_visible(true);
                            return;
                        };
                        if pls.is_empty() {
                            el.set_visible(true);
                            return;
                        }
                        for pl in pls {
                            let row = adw::ActionRow::builder()
                                .title(glib::markup_escape_text(&pl.name))
                                .subtitle(crate::utils::gettext_f(
                                    "{num} songs",
                                    &[("num", &pl.track_count.to_string())],
                                ))
                                .tooltip_text(crate::utils::gettext_f(
                                    "Add to [{name}]",
                                    &[("name", &pl.name)],
                                ))
                                .activatable(true)
                                .build();
                            row.add_css_class("playlist-picker-row");

                            let cover_box = gtk::Box::builder()
                                .width_request(36)
                                .height_request(36)
                                .halign(Align::Center)
                                .valign(Align::Center)
                                .overflow(Overflow::Hidden)
                                .build();
                            cover_box.add_css_class("playlist-picker-cover");
                            let img = Image::builder()
                                .icon_name("folder-music-symbolic")
                                .pixel_size(36)
                                .halign(Align::Center)
                                .valign(Align::Center)
                                .build();
                            let mut path = crate::path::CACHE.clone();
                            path.push(format!("{}-songlist.jpg", pl.id));
                            if let Ok(tex) = gdk::Texture::from_filename(&path) {
                                img.set_paintable(Some(&tex));
                            }
                            if !pl.cover_img_url.is_empty()
                                && !crate::utils::is_cached_image_fresh(&path, &pl.cover_img_url)
                            {
                                let img_weak = glib::SendWeakRef::from(img.downgrade());
                                let path_cb = path.clone();
                                let _ = sender_inner.send_blocking(Action::RefreshImage(
                                    pl.cover_img_url.clone(),
                                    path,
                                    320,
                                    320,
                                    Some(Arc::new(move |_| {
                                        if let Some(img) = img_weak.upgrade() {
                                            if let Ok(tex) = gdk::Texture::from_filename(&path_cb) {
                                                img.set_paintable(Some(&tex));
                                            }
                                        }
                                    })),
                                ));
                            }
                            cover_box.append(&img);
                            row.add_prefix(&cover_box);

                            let add_pill = gtk::Box::builder()
                                .orientation(Orientation::Horizontal)
                                .spacing(4)
                                .valign(Align::Center)
                                .build();
                            add_pill.add_css_class("playlist-picker-add-pill");
                            let add_icon = Image::builder()
                                .icon_name("list-add-symbolic")
                                .pixel_size(12)
                                .build();
                            let add_lbl = Label::builder()
                                .label(gettext("Add"))
                                .single_line_mode(true)
                                .build();
                            add_pill.append(&add_icon);
                            add_pill.append(&add_lbl);
                            row.add_suffix(&add_pill);

                            let pl_id = pl.id;
                            let pl_name = pl.name.clone();
                            let pl_special = pl.special_type;
                            let song_click = song_inner.clone();
                            let sender_click = sender_inner.clone();
                            let dlg_weak = dialog_weak.clone();
                            row.connect_activated(move |_| {
                                let _ = sender_click.send_blocking(Action::AddSongToPlaylist(
                                    pl_id,
                                    pl_name.clone(),
                                    pl_special,
                                    song_click.clone(),
                                ));
                                if let Some(dlg) = dlg_weak.upgrade() {
                                    dlg.close();
                                }
                            });
                            lb.append(&row);
                        }
                    }),
                ));
            })
        };

        let populate_refresh = populate.clone();
        refresh_btn.connect_clicked(move |_| {
            populate_refresh(true);
        });

        let win_weak = self.downgrade();
        let song_for_new = song.clone();
        let dlg_for_new = dialog.downgrade();
        new_pl_btn.connect_clicked(move |_| {
            if let Some(win) = win_weak.upgrade() {
                if let Some(d) = dlg_for_new.upgrade() {
                    d.close();
                }
                win.show_create_playlist_dialog(Some(song_for_new.clone()), None);
            }
        });

        dialog.present(Some(self));
        populate(false);
    }

    pub fn persist_volume(&self, value: f64) {
        let imp = self.imp();
        imp.player_controls.persist_volume(value);
    }
    pub fn page_cur_playlist_lyrics_page(&self) -> bool {
        let imp = self.imp();
        let page = imp.playlist_lyrics_page.get().unwrap();
        let cur = &imp.page_stack.get().unwrap().top_page().child();
        cur == page
    }

    pub fn init_picks_songlist(&self) -> SearchSongListPage {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let page = SearchSongListPage::new();
        page.set_sender(sender);
        page.init_page(&gettext("all top picks"), SearchType::TopPicks);
        page
    }

    pub fn init_all_albums(&self) -> SearchSongListPage {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let page = SearchSongListPage::new();
        page.set_sender(sender);
        page.init_page(&gettext("all new albums"), SearchType::AllAlbums);
        page
    }

    pub fn init_search_song_page(&self, text: &str, search_type: SearchType) -> SearchSongPage {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let page = SearchSongPage::new();
        page.set_sender(sender);
        page.init_page(text, search_type);
        page
    }

    pub fn init_singer_songs_page(&self, singer: &ncm_api::SingerInfo) -> SearchSongPage {
        let page = self.init_search_song_page(&singer.name, SearchType::SingerSongs);
        page.set_singer_id(singer.id);
        page
    }

    pub fn init_search_songlist_page(
        &self,
        text: &str,
        search_type: SearchType,
    ) -> SearchSongListPage {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let page = SearchSongListPage::new();
        page.set_sender(sender);
        page.init_page(text, search_type);
        page
    }
    pub fn init_search_singer_page(&self, text: &str) -> SearchSingerPage {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let page = SearchSingerPage::new();
        page.set_sender(sender);
        page.init_page(text.to_string());
        page
    }

    pub fn init_songlist_page(&self, songlist: &SongList, is_album: bool) -> SonglistPage {
        let sender = self.imp().sender.get().unwrap().clone();
        let page = SonglistPage::new();
        page.set_sender(sender);
        page.init_songlist_info(songlist, is_album, self.is_logined());
        page
    }

    pub fn init_play_record_page(&self) -> PlayRecordPage {
        let sender = self.imp().sender.get().unwrap().clone();
        let page = PlayRecordPage::new();
        page.set_sender(sender);
        page
    }

    pub fn update_search_song_page(&self, page: SearchSongPage, sis: Vec<SongInfo>) {
        page.update_songs(&sis, &self.get_song_likes(&sis));
    }

    pub fn update_songlist_page(&self, page: SonglistPage, detail: &SongListDetail) {
        page.init_songlist(detail, &self.get_song_likes(detail.sis()));
    }

    pub fn switch_my_page_to_login(&self) {
        let imp = self.imp();
        imp.my_stack.set_visible_child_name("my_login");
    }

    pub fn switch_my_page_to_logout(&self) {
        let imp = self.imp();
        imp.my_stack.set_visible_child_name("my_no_login");
    }

    pub fn init_my_page(&self, sls: Vec<SongList>) {
        self.imp().my_page.init_page(sls);
    }

    pub fn init_playlist_lyrics_page(&self, sis: Vec<SongInfo>, si: SongInfo) {
        let imp = self.imp();
        let page = imp.playlist_lyrics_page.get().unwrap();
        page.init_page(&sis, si, &self.get_song_likes(&sis));

        self.page_new(page, &gettext("Play List&Lyrics"), "Play List&Lyrics");
        // 页面已挂载到窗口，订阅 current-song-changed 以同步 ▶️ 指示符。
        page.bind_current_song(self);
    }

    // 更新歌词内容，不调整位置
    pub fn update_lyrics(&self, lrc: Vec<(u64, String)>) {
        let imp = self.imp();
        let page = imp.playlist_lyrics_page.get().unwrap();
        page.update_lyrics(lrc);
    }

    pub fn lyrics_loaded_song_id(&self) -> u64 {
        self.imp()
            .playlist_lyrics_page
            .get()
            .unwrap()
            .loaded_song_id()
    }

    pub fn set_lyrics_loaded_song_id(&self, id: u64) {
        self.imp()
            .playlist_lyrics_page
            .get()
            .unwrap()
            .set_loaded_song_id(id);
    }

    // 强行更新歌词区文字，用于显示歌词加载提示
    pub fn update_lyrics_text(&self, text: &str) {
        let imp = self.imp();
        let page = imp.playlist_lyrics_page.get().unwrap();
        page.update_lyrics_text(text);
    }

    // 更新歌词高亮位置
    pub fn update_lyrics_timestamp(&self, time: u64) {
        let imp = self.imp();
        let page = imp.playlist_lyrics_page.get().unwrap();
        if self.page_cur_playlist_lyrics_page() {
            page.update_lyrics_highlight(time);
        }
    }

    pub fn set_song_url(&self, si: SongInfo) {
        self.imp().player_controls.get().set_song_url(si);
    }
    pub fn gst_duration_changed(&self, sec: u64) {
        self.imp().player_controls.get().gst_duration_changed(sec);
    }
    pub fn gst_state_changed(&self, state: gstreamer_play::PlayState) {
        self.imp().player_controls.get().gst_state_changed(state);
        use gstreamer_play::PlayState;
        let is_playing = matches!(state, PlayState::Playing);
        self.update_tray_playing(is_playing);
    }
    pub fn gst_volume_changed(&self, volume: f64) {
        self.imp().player_controls.get().gst_volume_changed(volume);
    }
    pub fn gst_cache_download_complete(&self, loc: String) {
        self.imp()
            .player_controls
            .get()
            .gst_cache_download_complete(loc);
    }
    pub fn scale_seek_update(&self, sec: u64) {
        self.imp().player_controls.get().scale_seek_update(sec);
    }
    pub fn scale_value_update(&self) {
        self.imp().player_controls.get().scale_value_update();
    }
    pub fn init_mpris(&self, mpris: MprisController) {
        self.imp().player_controls.get().init_mpris(mpris);
    }

    pub fn update_tray_playing(&self, playing: bool) {
        self.imp().tray_handle.borrow().update_playing(playing);
    }

    pub fn update_tray_song_title(&self, title: String, artist: String, album_id: u64) {
        self.imp()
            .tray_handle
            .borrow()
            .update_song_title(title, artist, album_id);
    }

    pub fn show_player_bar(&self) {
        let player_revealer = self.imp().player_revealer.get();
        if !player_revealer.reveals_child() {
            player_revealer.set_visible(true);
            player_revealer.set_reveal_child(true);
        }
    }

    pub fn toggle_play_pause(&self) {
        self.imp().player_controls.get().toggle_play_pause();
    }

    pub fn play_prev(&self) {
        self.imp().player_controls.get().prev_song();
    }

    pub async fn action_search(
        &self,
        ncmapi: NcmClient,
        text: String,
        search_type: SearchType,
        offset: u16,
        limit: u16,
    ) -> Option<SearchResult> {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let window = self;

        let res = match search_type {
            SearchType::Song => match ncmapi.client.search_song(text, offset, limit).await {
                Ok(mut res) => {
                    ncmapi.enrich_song_covers(&mut res).await;
                    debug!("搜索歌曲：{:?}", res);
                    let likes = window.get_song_likes(&res);
                    Ok(SearchResult::Songs(res, likes))
                }
                Err(err) => Err(err),
            },
            SearchType::Singer => {
                ncmapi
                    .client
                    .search_singer(text, offset, limit)
                    .await
                    .map(|res| {
                        debug!("搜索歌手：{:?}", res);
                        SearchResult::Singers(res)
                    })
            }
            SearchType::SingerSongs => match text.parse::<u64>() {
                Ok(singer_id) => match ncmapi
                    .client
                    .singer_all_songs(singer_id, "hot", offset, limit)
                    .await
                {
                    Ok(mut res) => {
                        ncmapi.enrich_song_covers(&mut res).await;
                        debug!("分页获取歌手全部单曲：{:?}", res);
                        let likes = window.get_song_likes(&res);
                        Ok(SearchResult::Songs(res, likes))
                    }
                    Err(err) => Err(err),
                },
                Err(err) => Err(anyhow::anyhow!("invalid singer_id: {err}")),
            },
            SearchType::Album => ncmapi
                .client
                .search_album(text, offset, limit)
                .await
                .map(|res| {
                    debug!("搜索专辑：{:?}", res);
                    SearchResult::SongLists(res)
                }),
            SearchType::Lyrics => match ncmapi.client.search_lyrics(text, offset, limit).await {
                Ok(mut res) => {
                    ncmapi.enrich_song_covers(&mut res).await;
                    debug!("搜索歌词：{:?}", res);
                    let likes = window.get_song_likes(&res);
                    Ok(SearchResult::Songs(res, likes))
                }
                Err(err) => Err(err),
            },
            SearchType::SongList => ncmapi
                .client
                .search_songlist(text, offset, limit)
                .await
                .map(|res| {
                    debug!("搜索歌单：{:?}", res);
                    SearchResult::SongLists(res)
                }),
            SearchType::TopPicks => ncmapi
                .client
                .top_song_list("全部", "hot", offset, limit)
                .await
                .map(|res| {
                    debug!("获取歌单：{:?}", res);
                    SearchResult::SongLists(res)
                }),
            SearchType::AllAlbums => {
                ncmapi
                    .client
                    .new_albums("ALL", offset, limit)
                    .await
                    .map(|res| {
                        debug!("获取专辑：{:?}", res);
                        SearchResult::SongLists(res)
                    })
            }
            SearchType::Radio => ncmapi
                .client
                .user_radio_sublist(offset, limit)
                .await
                .map(|res| {
                    debug!("获取电台：{:?}", res);
                    SearchResult::SongLists(res)
                }),
            SearchType::LikeAlbums => ncmapi.client.album_sublist(offset, limit).await.map(|res| {
                debug!("获取收藏的专辑：{:?}", res);
                SearchResult::SongLists(res)
            }),
            SearchType::LikeSongList => {
                let uid = window.get_uid();
                ncmapi
                    .client
                    .user_song_list(uid, offset, limit)
                    .await
                    .map(|res| {
                        debug!("获取收藏的歌单：{:?}", res);
                        SearchResult::SongLists(res)
                    })
            }
            _ => Err(anyhow::anyhow!("")),
        };
        if let Err(err) = &res {
            error!("{:?}", err);
            sender
                .send_blocking(Action::AddToast(gettext(
                    "Request for interface failed, please try again!",
                )))
                .unwrap();
        }
        res.ok()
    }
}

#[gtk::template_callbacks]
impl NeteaseCloudMusicGtk4Window {
    #[template_callback]
    fn stack_visible_child_cb(&self) {
        let imp = self.imp();
        let stack = imp.stack.get();
        let label = imp.label_title.get();
        if let Some(visible_child_name) = stack.visible_child_name() {
            let mut stack_child = LinkedList::new();
            if let Ok(sc) = imp.stack_child.lock() {
                stack_child = (*sc).clone();
            }
            if let Some(child) = stack_child.back() {
                if visible_child_name == child.0 {
                    return;
                }
            }
            if stack_child.len() == 1 {
                if visible_child_name == "discover"
                    || visible_child_name == "toplist"
                    || visible_child_name == "my"
                {
                    if let Ok(mut sc) = imp.stack_child.lock() {
                        sc.pop_back();
                        sc.push_back((visible_child_name.to_string(), "".to_owned()));
                    }
                } else if let Ok(mut sc) = imp.stack_child.lock() {
                    sc.push_back((visible_child_name.to_string(), label.text().to_string()));
                }
            } else if visible_child_name == "discover"
                || visible_child_name == "toplist"
                || visible_child_name == "my"
            {
                if let Ok(mut sc) = imp.stack_child.lock() {
                    sc.clear();
                    sc.push_back((visible_child_name.to_string(), "".to_owned()));
                }
            } else if let Ok(mut sc) = imp.stack_child.lock() {
                sc.push_back((visible_child_name.to_string(), label.text().to_string()));
            }
            self.sync_chrome_immersive();
        }
    }

    fn set_active_search_type(&self, search_type: SearchType, label: &str) {
        let imp = self.imp();
        imp.search_menu.set_label(label);
        for (btn, st) in [
            (imp.search_song_btn.get(), SearchType::Song),
            (imp.search_singer_btn.get(), SearchType::Singer),
            (imp.search_album_btn.get(), SearchType::Album),
            (imp.search_lyrics_btn.get(), SearchType::Lyrics),
            (imp.search_songlist_btn.get(), SearchType::SongList),
        ] {
            if st == search_type {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }
        self.set_property("search-type", search_type);
        imp.search_menu.popdown();
        imp.search_entry.grab_focus();
    }

    #[template_callback]
    fn login_prompt_clicked_cb(&self) {
        self.imp().user_button.popup();
    }

    #[template_callback]
    fn search_song_cb(&self) {
        self.set_active_search_type(SearchType::Song, &gettext("Songs"));
    }

    #[template_callback]
    fn search_singer_cb(&self) {
        self.set_active_search_type(SearchType::Singer, &gettext("Singer"));
    }

    #[template_callback]
    fn search_album_cb(&self) {
        self.set_active_search_type(SearchType::Album, &gettext("Album"));
    }

    #[template_callback]
    fn search_lyrics_cb(&self) {
        self.set_active_search_type(SearchType::Lyrics, &gettext("Lyrics"));
    }

    #[template_callback]
    fn search_songlist_cb(&self) {
        self.set_active_search_type(SearchType::SongList, &gettext("Song List"));
    }

    #[template_callback]
    fn search_entry_cb(&self, entry: SearchEntry) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap();
        let text = entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        imp.label_title.set_label(&text);
        imp.switcher_title.set_visible(false);
        imp.label_title.set_visible(true);
        imp.back_button.set_visible(true);

        let search_type = self.property::<SearchType>("search-type");

        let page = match search_type {
            SearchType::Lyrics | SearchType::Song => {
                let page = self.init_search_song_page(&text, search_type);
                Some(page.upcast::<Widget>())
            }
            SearchType::Singer => {
                let page = self.init_search_singer_page(&text);
                Some(page.upcast::<Widget>())
            }
            SearchType::Album | SearchType::SongList => {
                let page = self.init_search_songlist_page(&text, search_type);
                Some(page.upcast::<Widget>())
            }
            _ => None,
        };
        if let Some(page) = page {
            self.page_new_with_name("search", &page, text.as_str());
            let page = glib::SendWeakRef::from(page.downgrade());
            sender
                .send_blocking(Action::Search(
                    text,
                    search_type,
                    0,
                    50,
                    Arc::new(move |res| {
                        if let Some(page) = page.upgrade() {
                            match res {
                                SearchResult::Songs(sis, likes) => {
                                    page.downcast::<SearchSongPage>()
                                        .unwrap()
                                        .update_songs(&sis, &likes);
                                }
                                SearchResult::Singers(sgs) => {
                                    page.downcast::<SearchSingerPage>()
                                        .unwrap()
                                        .update_singer(sgs);
                                }
                                SearchResult::SongLists(sls) => {
                                    page.downcast::<SearchSongListPage>()
                                        .unwrap()
                                        .update_songlist(&sls);
                                }
                            };
                        }
                    }),
                ))
                .unwrap();
        }
    }
}

impl Default for NeteaseCloudMusicGtk4Window {
    fn default() -> Self {
        NeteaseCloudMusicGtk4Application::default()
            .active_window()
            .unwrap()
            .downcast()
            .unwrap()
    }
}
