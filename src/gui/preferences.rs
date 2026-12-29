//
// preferences.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//

use adw::prelude::ActionRowExt;
use async_channel::Sender;
use gettextrs::gettext;
use gio::Settings;
use glib::{clone, source::Priority};
use gtk::gio::SettingsBindFlags;
use gtk::{CompositeTemplate, gio, glib, prelude::*, subclass::prelude::*, *};
use once_cell::sync::OnceCell;
use std::path::Path;

use crate::application::Action;

glib::wrapper! {
    pub struct NeteaseCloudMusicGtk4Preferences(ObjectSubclass<imp::NeteaseCloudMusicGtk4Preferences>)
        @extends adw::PreferencesDialog, adw::Dialog, Widget,
        @implements Accessible, Buildable, ConstraintTarget, Native, Root, ShortcutManager;
}

impl NeteaseCloudMusicGtk4Preferences {
    pub fn new() -> Self {
        glib::Object::new()
    }

    fn setup_settings(&self) {
        let settings = Settings::new(crate::APP_ID);
        self.imp()
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    fn settings(&self) -> &Settings {
        self.imp().settings.get().expect("Could not get settings.")
    }

    fn bind_settings(&self) {
        let switch = self.imp().exit_switch.get();
        self.settings()
            .bind("exit-switch", &switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let mute_start_switch = self.imp().mute_start_switch.get();
        self.settings()
            .bind("mute-start", &mute_start_switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let not_ignore_grey_switch = self.imp().not_ignore_grey_switch.get();
        self.settings()
            .bind("not-ignore-grey", &not_ignore_grey_switch, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let entry = self.imp().proxy_entry.get();
        self.settings()
            .bind("proxy-address", &entry, "text")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let rate = self.imp().switch_rate.get();
        self.settings()
            .bind("music-rate", &rate, "selected")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let cache_clear = self.imp().cache_clear.get();
        self.settings()
            .bind("cache-clear", &cache_clear, "selected")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let desktop_lyrics = self.imp().desktop_lyrics.get();
        self.settings()
            .bind("desktop-lyrics", &desktop_lyrics, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let scrobble_history = self.imp().scrobble_history.get();
        self.settings()
            .bind("scrobble-history", &scrobble_history, "active")
            .flags(SettingsBindFlags::DEFAULT)
            .build();

        let bg_opacity_adj = self.imp().bg_opacity_adjustment.get();
        self.settings()
            .bind("custom-bg-opacity", &bg_opacity_adj, "value")
            .flags(SettingsBindFlags::DEFAULT)
            .build();
        let bg_val_label = self.imp().bg_opacity_value_label.get();
        bg_val_label.set_label(&format!("{}%", (bg_opacity_adj.value() * 100.0).round() as i32));
        bg_opacity_adj.connect_value_changed(clone!(
            #[weak]
            bg_val_label,
            move |adj| {
                bg_val_label.set_label(&format!("{}%", (adj.value() * 100.0).round() as i32));
            }
        ));

        let bg_blur_adj = self.imp().bg_blur_adjustment.get();
        self.settings()
            .bind("custom-bg-blur", &bg_blur_adj, "value")
            .flags(SettingsBindFlags::DEFAULT)
            .build();
        let bg_blur_label = self.imp().bg_blur_value_label.get();
        let format_blur = |v: f64| -> String { format!("{}px", v.round() as i32) };
        bg_blur_label.set_label(&format_blur(bg_blur_adj.value()));
        bg_blur_adj.connect_value_changed(clone!(
            #[weak]
            bg_blur_label,
            move |adj| {
                bg_blur_label.set_label(&format_blur(adj.value()));
            }
        ));

        self.refresh_custom_bg_row();
    }

    pub fn refresh_custom_bg_row(&self) {
        let imp = self.imp();
        let bg_path = self.settings().string("custom-bg-path");
        let path = Path::new(bg_path.as_str());
        let has_bg = !bg_path.is_empty() && path.is_file();
        imp.clear_bg_button.set_visible(!bg_path.is_empty());
        imp.custom_bg_blur_row.set_sensitive(has_bg);
        if has_bg {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(bg_path.as_str());
            imp.custom_bg_row.set_subtitle(name);
            imp.bg_preview_frame.set_visible(true);
            let pic_weak = imp.bg_preview_picture.downgrade();
            let frame_weak = imp.bg_preview_frame.downgrade();
            let expected = bg_path.to_string();
            let prefs_weak = self.downgrade();
            crate::utils::decode_texture_async(path.to_path_buf(), 160, 100, move |tex| {
                let (Some(prefs), Some(pic), Some(frame)) = (
                    prefs_weak.upgrade(),
                    pic_weak.upgrade(),
                    frame_weak.upgrade(),
                ) else {
                    return;
                };
                if prefs.settings().string("custom-bg-path").as_str() != expected {
                    return;
                }
                if let Some(t) = tex {
                    pic.set_paintable(Some(&t));
                    frame.set_visible(true);
                } else {
                    pic.set_paintable(Option::<&gdk::Texture>::None);
                    frame.set_visible(false);
                }
            });
        } else {
            imp.bg_preview_picture
                .set_paintable(Option::<&gdk::Texture>::None);
            imp.bg_preview_frame.set_visible(false);
            imp.custom_bg_row
                .set_subtitle(&gettext("Playing cover ambient glow"));
        }
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        let _ = self.imp().sender.set(sender);
    }

    pub fn set_cache_size_label(&self, size: f64, unit: String) {
        self.imp()
            .cache_size_row
            .get()
            .set_subtitle(&format!("{:.1} {}", size, unit));
    }

    pub fn refresh_cache_size(&self) {
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(crate::path::get_cache_size());
        });
        crate::MAINCONTEXT.spawn_local_with_priority(
            Priority::DEFAULT_IDLE,
            clone!(
                #[weak(rename_to = prefs)]
                self,
                async move {
                    if let Ok((size, unit)) = rx.recv().await {
                        prefs.set_cache_size_label(size, unit);
                    }
                }
            ),
        );
    }
}

impl Default for NeteaseCloudMusicGtk4Preferences {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use adw::subclass::prelude::*;

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/preferences.ui")]
    pub struct NeteaseCloudMusicGtk4Preferences {
        pub settings: OnceCell<Settings>,
        pub sender: OnceCell<Sender<Action>>,
        #[template_child]
        pub exit_switch: TemplateChild<Switch>,
        #[template_child]
        pub mute_start_switch: TemplateChild<Switch>,
        #[template_child]
        pub not_ignore_grey_switch: TemplateChild<Switch>,
        #[template_child]
        pub proxy_entry: TemplateChild<Entry>,
        #[template_child]
        pub switch_rate: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub cache_clear: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub cache_size_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub clear_cache_button: TemplateChild<Button>,
        #[template_child]
        pub desktop_lyrics: TemplateChild<Switch>,
        #[template_child]
        pub scrobble_history: TemplateChild<Switch>,
        #[template_child]
        pub custom_bg_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub bg_preview_frame: TemplateChild<Box>,
        #[template_child]
        pub bg_preview_picture: TemplateChild<Picture>,
        #[template_child]
        pub choose_bg_button: TemplateChild<Button>,
        #[template_child]
        pub clear_bg_button: TemplateChild<Button>,
        #[template_child]
        pub custom_bg_blur_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub bg_blur_scale: TemplateChild<Scale>,
        #[template_child]
        pub bg_blur_adjustment: TemplateChild<Adjustment>,
        #[template_child]
        pub bg_blur_value_label: TemplateChild<Label>,
        #[template_child]
        pub bg_opacity_scale: TemplateChild<Scale>,
        #[template_child]
        pub bg_opacity_adjustment: TemplateChild<Adjustment>,
        #[template_child]
        pub bg_opacity_value_label: TemplateChild<Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for NeteaseCloudMusicGtk4Preferences {
        const NAME: &'static str = "NeteaseCloudMusicGtk4Preferences";
        type Type = super::NeteaseCloudMusicGtk4Preferences;
        type ParentType = adw::PreferencesDialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl NeteaseCloudMusicGtk4Preferences {
        #[template_callback]
        fn choose_bg_clicked_cb(&self) {
            let filter = FileFilter::new();
            filter.set_name(Some(&gettext("Images")));
            filter.add_mime_type("image/png");
            filter.add_mime_type("image/jpeg");
            filter.add_mime_type("image/webp");
            let filters = gio::ListStore::new::<FileFilter>();
            filters.append(&filter);

            let dialog = FileDialog::builder()
                .title(gettext("Choose background image"))
                .modal(true)
                .filters(&filters)
                .build();

            let parent = self
                .obj()
                .root()
                .and_downcast::<Window>();
            let prefs = self.obj().clone();
            dialog.open(
                parent.as_ref(),
                gio::Cancellable::NONE,
                clone!(
                    #[weak]
                    prefs,
                    move |res| {
                        if let Ok(file) = res {
                            if let Some(path) = file.path() {
                                if let Some(path_str) = path.to_str() {
                                    let _ = prefs
                                        .settings()
                                        .set_string("custom-bg-path", path_str);
                                    prefs.refresh_custom_bg_row();
                                }
                            }
                        }
                    }
                ),
            );
        }

        #[template_callback]
        fn clear_bg_clicked_cb(&self) {
            let prefs = self.obj();
            let _ = prefs.settings().set_string("custom-bg-path", "");
            prefs.refresh_custom_bg_row();
        }

        #[template_callback]
        fn clear_cache_clicked_cb(&self) {
            let btn = self.clear_cache_button.get();
            btn.set_sensitive(false);
            let sender = self.sender.get().cloned();
            let (tx, rx) = async_channel::bounded(1);
            std::thread::spawn(move || {
                let res = crate::path::clear_cache();
                let size = crate::path::get_cache_size();
                let _ = tx.send_blocking((res.is_ok(), size));
            });
            let prefs = self.obj().clone();
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::DEFAULT_IDLE,
                clone!(
                    #[weak]
                    prefs,
                    #[weak]
                    btn,
                    async move {
                        if let Ok((ok, (size, unit))) = rx.recv().await {
                            prefs.set_cache_size_label(size, unit);
                            btn.set_sensitive(true);
                            if ok {
                                if let Some(sender) = sender {
                                    let _ = sender
                                        .send(Action::AddToast(gettext("Cache cleared.")))
                                        .await;
                                }
                            }
                        }
                    }
                ),
            );
        }
    }

    impl ObjectImpl for NeteaseCloudMusicGtk4Preferences {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();

            obj.setup_settings();
            obj.bind_settings();
        }
    }
    impl WidgetImpl for NeteaseCloudMusicGtk4Preferences {}
    impl AdwDialogImpl for NeteaseCloudMusicGtk4Preferences {}
    impl PreferencesDialogImpl for NeteaseCloudMusicGtk4Preferences {}
}
