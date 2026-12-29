//
// my_page.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//

use std::cell::{Cell, RefCell};

use async_channel::Sender;
use gtk::{CompositeTemplate, glib, prelude::*, subclass::prelude::*};
use ncm_api::SongList;
use once_cell::sync::OnceCell;

use crate::{
    application::Action,
    gui::{SongListGridItem, songlist_view::ensure_songlist_css},
};

glib::wrapper! {
    pub struct MyPage(ObjectSubclass<imp::MyPage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl MyPage {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
    }

    pub fn init_page(&self, song_list: Vec<SongList>) {
        let imp = self.imp();
        let rec_grid = imp.rec_grid.get();
        SongListGridItem::box_clear(rec_grid);
        self.setup_rec_grid(song_list);
    }

    fn setup_rec_grid(&self, song_list: Vec<SongList>) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        let top_picks = imp.rec_grid.get();

        SongListGridItem::box_update_songlist(top_picks.clone(), &song_list, 140, false, &sender);
        imp.rec_list.replace(song_list);

        if !imp.rec_connected.replace(true) {
            let page_weak = self.downgrade();
            top_picks.connect_child_activated(move |_, child| {
                let Some(page) = page_weak.upgrade() else {
                    return;
                };
                let index = child.index() as usize;
                let sl = page.imp().rec_list.borrow().get(index).cloned();
                if let Some(sl) = sl {
                    if let Some(sender) = page.imp().sender.get() {
                        let _ = sender.send_blocking(Action::ToSongListPage(sl));
                    }
                }
            });
        }
    }

    fn refresh_day_label(&self) {
        if let Ok(datetime) = glib::DateTime::now_local() {
            self.imp()
                .daily_rec_day_label
                .set_label(&format!("{:02}", datetime.day_of_month()));
        }
    }
}

impl Default for MyPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/my-page.ui")]
    pub struct MyPage {
        #[template_child]
        pub rec_grid: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub daily_rec_day_label: TemplateChild<gtk::Label>,

        pub sender: OnceCell<Sender<Action>>,
        pub rec_list: RefCell<Vec<SongList>>,
        pub rec_connected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MyPage {
        const NAME: &'static str = "MyPage";
        type Type = super::MyPage;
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
    impl MyPage {
        #[template_callback]
        fn daily_rec_cb(&self) {
            self.obj().refresh_day_label();
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageDailyRec).unwrap();
        }

        #[template_callback]
        fn personal_fm_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::StartPersonalFm).unwrap();
        }

        #[template_callback]
        fn heartbeat_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageHeartbeat).unwrap();
        }

        #[template_callback]
        fn play_record_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPagePlayRecord).unwrap();
        }

        #[template_callback]
        fn radio_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageRadio).unwrap();
        }

        #[template_callback]
        fn cloud_disk_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageCloudDisk).unwrap();
        }

        #[template_callback]
        fn collection_album_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageAlbums).unwrap();
        }

        #[template_callback]
        fn collection_songlist_cb(&self) {
            let sender = self.sender.get().unwrap();
            sender.send_blocking(Action::ToMyPageSonglist).unwrap();
        }
    }

    impl ObjectImpl for MyPage {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
            self.obj().refresh_day_label();
        }
    }
    impl WidgetImpl for MyPage {}
    impl BoxImpl for MyPage {}
}
