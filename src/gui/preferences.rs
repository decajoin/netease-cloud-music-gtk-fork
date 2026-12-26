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
use gtk::{glib, prelude::*, subclass::prelude::*, CompositeTemplate, *};
use once_cell::sync::OnceCell;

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
