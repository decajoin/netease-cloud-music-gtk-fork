//
// search_singer_page.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use async_channel::Sender;
use gettextrs::gettext;
use glib::{ParamSpec, ParamSpecBoolean, ParamSpecInt, ParamSpecString, Value};
pub(crate) use gtk::{CompositeTemplate, glib, prelude::*, subclass::prelude::*, *};
use ncm_api::SingerInfo;
use once_cell::sync::{Lazy, OnceCell};

use crate::{
    application::Action,
    gui::songlist_view::ensure_songlist_css,
    model::{ImageDownloadImpl, SearchResult, SearchType},
    path::CACHE,
    utils::{gettext_f, setup_ellipsis_tooltip},
};
use std::cell::{Cell, RefCell};
use std::sync::Arc;

glib::wrapper! {
    pub struct SearchSingerPage(ObjectSubclass<imp::SearchSingerPage>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl SearchSingerPage {
    pub fn new() -> Self {
        let page: Self = glib::Object::new();
        setup_ellipsis_tooltip(&page.imp().title_label.get());
        page
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
    }

    pub fn init_page(&self, keyword: String) {
        let imp = self.imp();
        let singer_flow = imp.singer_flow.get();
        while let Some(child) = singer_flow.last_child() {
            singer_flow.remove(&child);
        }
        imp.singers.borrow_mut().clear();
        imp.has_more.set(true);
        imp.title_label.set_label(&keyword);
        imp.num_label.set_label("");
        imp.empty_label.set_visible(false);
        self.set_property("offset", 0i32);
        self.set_property("keyword", keyword);
        self.set_property("loading", true);
    }

    pub fn update_singer(&self, singers: Vec<SingerInfo>) {
        self.set_property("loading", false);
        self.set_property("update", true);
        let imp = self.imp();
        if singers.len() < 50 {
            imp.has_more.set(false);
        }
        let offset = self.property::<i32>("offset");
        let singer_len = singers.len();
        let sender = imp.sender.get().unwrap();
        let singer_flow = imp.singer_flow.get();

        for si in singers {
            let mut path = CACHE.clone();
            path.push(format!("{}-singer.jpg", si.id));
            let avatar = adw::Avatar::new(124, Some(&si.name), true);
            avatar.set_halign(Align::Center);
            avatar.add_css_class("singer-card-avatar");

            if let Ok(pixbuf) = gdk_pixbuf::Pixbuf::from_file(&path) {
                let paintable = gtk::gdk::Texture::for_pixbuf(&pixbuf);
                avatar.set_custom_image(Some(&paintable));
            } else if !si.pic_url.is_empty() {
                avatar.set_from_net(si.pic_url.to_owned(), path, (140, 140), sender);
            }

            let card = gtk::Box::builder()
                .orientation(Orientation::Vertical)
                .spacing(10)
                .halign(Align::Center)
                .valign(Align::Start)
                .margin_top(6)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .build();
            card.add_css_class("singer-card");
            card.append(&avatar);

            let label = gtk::Label::builder()
                .label(&si.name)
                .lines(2)
                .max_width_chars(14)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .justify(Justification::Center)
                .halign(Align::Center)
                .wrap(true)
                .tooltip_text(&si.name)
                .build();
            label.add_css_class("singer-card-name");
            card.append(&label);

            singer_flow.insert(&card, -1);
            imp.singers.borrow_mut().push(si);
        }

        let total = offset + singer_len as i32;
        self.set_property("offset", total);
        imp.num_label.set_label(&gettext_f(
            "{num} artists",
            &[("num", &total.to_string())],
        ));
        imp.empty_label.set_visible(total == 0);
    }
}

impl Default for SearchSingerPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/search-singer-page.ui")]
    pub struct SearchSingerPage {
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub num_label: TemplateChild<Label>,
        #[template_child]
        pub singer_flow: TemplateChild<FlowBox>,
        #[template_child]
        pub loading_spinner: TemplateChild<Spinner>,
        #[template_child]
        pub empty_label: TemplateChild<Label>,

        pub singers: RefCell<Vec<SingerInfo>>,
        pub has_more: Cell<bool>,
        update: Cell<bool>,
        loading: Cell<bool>,
        offset: Cell<i32>,
        keyword: RefCell<String>,

        pub sender: OnceCell<Sender<Action>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SearchSingerPage {
        const NAME: &'static str = "SearchSingerPage";
        type Type = super::SearchSingerPage;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SearchSingerPage {
        fn constructed(&self) {
            self.parent_constructed();
            ensure_songlist_css();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecBoolean::builder("update").build(),
                    ParamSpecBoolean::builder("loading").build(),
                    ParamSpecInt::builder("offset").build(),
                    ParamSpecString::builder("keyword").build(),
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
                    self.loading_spinner.set_spinning(loading);
                }
                "offset" => {
                    let offset = value.get().expect("The value needs to be of type `i32`.");
                    self.offset.replace(offset);
                }
                "keyword" => {
                    let keyword = value.get().unwrap();
                    self.keyword.replace(keyword);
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
                _ => unimplemented!(),
            }
        }
    }
    impl WidgetImpl for SearchSingerPage {}
    impl BoxImpl for SearchSingerPage {}
}

#[gtk::template_callbacks]
impl SearchSingerPage {
    #[template_callback]
    fn singer_activated_cb(&self, child: &FlowBoxChild) {
        let idx = child.index();
        if idx < 0 {
            return;
        }
        let imp = self.imp();
        if let Some(si) = imp.singers.borrow().get(idx as usize).cloned() {
            if let Some(sender) = imp.sender.get() {
                let _ = sender.send_blocking(Action::ToSingerSongsPage(si));
            }
        }
    }

    #[template_callback]
    fn scrolled_edge_cb(&self, position: PositionType) {
        let offset = self.property::<i32>("offset");
        if self.property("update") && self.imp().has_more.get() && offset > 0 && offset % 50 == 0 {
            let sender = self.imp().sender.get().unwrap();
            if position == gtk::PositionType::Bottom {
                self.set_property("update", false);
                let s = glib::SendWeakRef::from(self.downgrade());
                sender
                    .send_blocking(Action::Search(
                        self.property("keyword"),
                        SearchType::Singer,
                        offset as u16,
                        50,
                        Arc::new(move |sgs| {
                            if let Some(s) = s.upgrade() {
                                if let SearchResult::Singers(sgs) = sgs {
                                    s.update_singer(sgs);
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
}
