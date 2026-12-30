//
// mini_player.rs
// Compact draggable Mini Player floating card window synchronized with the main player.
//

use adw::{prelude::*, subclass::prelude::*};
use gettextrs::gettext;
use glib::{SendWeakRef, clone};
use gtk::{gdk, glib, pango, *};
use ncm_api::SongInfo;
use once_cell::sync::OnceCell;
use std::{
    cell::{Cell, RefCell},
    path::Path,
    sync::Arc,
    time::Instant,
};

use crate::{
    application::Action,
    gui::lyrics_effects::FluidAmbientBackground,
    path::CACHE,
    utils::{AmbientPalette, extract_ambient_palette, make_fluid_cover_texture},
    window::NeteaseCloudMusicGtk4Window,
};

const SEEK_GUARD_MS: u128 = 450;

pub(crate) fn format_mini_time(pos_usec: u64, dur_sec: u64) -> String {
    let pos_sec = pos_usec / 1_000_000;
    let clamped = if dur_sec > 0 {
        pos_sec.min(dur_sec)
    } else {
        pos_sec
    };
    if dur_sec > 0 {
        format!(
            "{:0>2}:{:0>2} / {:0>2}:{:0>2}",
            clamped / 60,
            clamped % 60,
            dur_sec / 60,
            dur_sec % 60
        )
    } else {
        format!("{:0>2}:{:0>2}", clamped / 60, clamped % 60)
    }
}

pub(crate) fn clamp_seek_usec(value: f64, dur_sec: u64) -> u64 {
    let max_usec = dur_sec.saturating_mul(1_000_000) as f64;
    if max_usec <= 0.0 || !value.is_finite() {
        return 0;
    }
    value.clamp(0.0, max_usec) as u64
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct MiniPlayerWindow {
        pub main_window: OnceCell<glib::WeakRef<NeteaseCloudMusicGtk4Window>>,
        pub fluid_bg: OnceCell<FluidAmbientBackground>,
        pub cover_stack: OnceCell<Stack>,
        pub cover_image: OnceCell<Image>,
        pub title_label: OnceCell<Label>,
        pub artist_label: OnceCell<Label>,
        pub play_button: OnceCell<Button>,
        pub like_button: OnceCell<Button>,
        pub time_label: OnceCell<Label>,
        pub seek_adjustment: OnceCell<Adjustment>,
        pub seek_scale: OnceCell<Scale>,
        pub current_song_id: Cell<u64>,
        pub current_album_id: Cell<u64>,
        pub duration_sec: Cell<u64>,
        pub last_sec: Cell<u64>,
        pub last_dur: Cell<u64>,
        pub liked: Cell<bool>,
        pub seeking: Cell<bool>,
        pub last_user_seek: Cell<Option<Instant>>,
        pub signals_bound: Cell<bool>,
        pub closing_for_quit: Cell<bool>,
        pub current_cover_path: RefCell<Option<std::path::PathBuf>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MiniPlayerWindow {
        const NAME: &'static str = "MiniPlayerWindow";
        type Type = super::MiniPlayerWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for MiniPlayerWindow {}
    impl WidgetImpl for MiniPlayerWindow {}
    impl WindowImpl for MiniPlayerWindow {}
    impl AdwWindowImpl for MiniPlayerWindow {}
}

glib::wrapper! {
    pub struct MiniPlayerWindow(ObjectSubclass<imp::MiniPlayerWindow>)
        @extends adw::Window, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget,
                    gtk::Native, gtk::Root, gtk::ShortcutManager;
}

impl MiniPlayerWindow {
    pub fn new(main_window: &NeteaseCloudMusicGtk4Window) -> Self {
        let obj: Self = glib::Object::builder()
            .property("title", gettext("Mini Player"))
            .property("default-width", 308)
            .property("default-height", 114)
            .property("width-request", 308)
            .property("height-request", 114)
            .property("resizable", false)
            .build();
        if let Some(app) = main_window.application() {
            obj.set_application(Some(&app));
        }
        obj.add_css_class("mini-player-window");
        let _ = obj.imp().main_window.set(main_window.downgrade());
        obj.build_ui(main_window);
        obj.bind_signals(main_window);
        obj.sync_from_main(main_window);
        obj
    }

    fn build_ui(&self, main_window: &NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();

        let overlay = Overlay::builder().hexpand(true).vexpand(true).build();

        let fluid_bg = FluidAmbientBackground::new();
        fluid_bg.set_hexpand(true);
        fluid_bg.set_vexpand(true);
        fluid_bg.set_can_target(false);
        fluid_bg.set_intensity(0.85);
        overlay.set_child(Some(&fluid_bg));

        let scrim = gtk::Box::builder()
            .hexpand(true)
            .vexpand(true)
            .can_target(false)
            .css_classes(["mini-player-scrim"])
            .build();
        overlay.add_overlay(&scrim);

        let root_vbox = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .spacing(0)
            .build();

        // 上半部分放入 WindowHandle：封面、歌名、空白处均可直接拖拽移动窗口
        let handle = WindowHandle::builder().hexpand(true).vexpand(true).build();
        let card = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(10)
            .margin_start(10)
            .margin_end(10)
            .margin_top(10)
            .margin_bottom(2)
            .valign(Align::Center)
            .hexpand(true)
            .build();

        // 左侧固定 72x72 封面图（点击返回主窗口）
        let cover_box = gtk::Box::builder()
            .width_request(72)
            .height_request(72)
            .halign(Align::Center)
            .valign(Align::Center)
            .hexpand(false)
            .vexpand(false)
            .overflow(Overflow::Hidden)
            .tooltip_text(gettext("Return to main window"))
            .css_classes(["mini-player-cover"])
            .build();
        let cover_stack = Stack::builder()
            .transition_type(StackTransitionType::Crossfade)
            .transition_duration(220)
            .width_request(72)
            .height_request(72)
            .hexpand(false)
            .vexpand(false)
            .build();
        let placeholder = Image::builder()
            .icon_name("audio-x-generic-symbolic")
            .pixel_size(26)
            .halign(Align::Center)
            .valign(Align::Center)
            .opacity(0.65)
            .build();
        let cover_image = Image::builder()
            .pixel_size(72)
            .width_request(72)
            .height_request(72)
            .halign(Align::Center)
            .valign(Align::Center)
            .build();
        cover_stack.add_named(&placeholder, Some("placeholder"));
        cover_stack.add_named(&cover_image, Some("image"));
        cover_stack.set_visible_child_name("placeholder");
        cover_box.append(&cover_stack);

        let cover_click = GestureClick::new();
        cover_click.connect_released(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_, _, _, _| {
                win.exit_mini_player();
            }
        ));
        cover_box.add_controller(cover_click);
        card.append(&cover_box);

        // 右侧：标题+角标同排 / 歌手全宽 / 播放控台
        let right = gtk::Box::builder()
            .orientation(Orientation::Vertical)
            .valign(Align::Center)
            .hexpand(true)
            .spacing(2)
            .build();

        let title_row = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(4)
            .valign(Align::Center)
            .hexpand(true)
            .build();
        let title_label = Label::builder()
            .label(gettext("Not playing"))
            .halign(Align::Start)
            .hexpand(true)
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["mini-player-title"])
            .build();
        let expand_btn = Button::builder()
            .icon_name("window-restore-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .width_request(24)
            .height_request(24)
            .valign(Align::Center)
            .tooltip_text(gettext("Return to main window"))
            .css_classes(["circular", "flat", "mini-player-corner-btn"])
            .build();
        expand_btn.connect_clicked(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_| {
                win.exit_mini_player();
            }
        ));
        let close_btn = Button::builder()
            .icon_name("window-close-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .width_request(24)
            .height_request(24)
            .valign(Align::Center)
            .tooltip_text(gettext("Close"))
            .css_classes(["circular", "flat", "mini-player-corner-btn"])
            .build();
        close_btn.connect_clicked(clone!(
            #[weak(rename_to = mini)]
            self,
            move |_| {
                mini.close();
            }
        ));
        title_row.append(&title_label);
        title_row.append(&expand_btn);
        title_row.append(&close_btn);
        right.append(&title_row);

        let artist_label = Label::builder()
            .label("")
            .halign(Align::Start)
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes(["mini-player-artist"])
            .build();
        right.append(&artist_label);

        let controls = gtk::Box::builder()
            .orientation(Orientation::Horizontal)
            .spacing(2)
            .margin_top(4)
            .valign(Align::Center)
            .build();

        let prev_btn = Button::builder()
            .icon_name("media-skip-backward-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .tooltip_text(gettext("Previous song"))
            .valign(Align::Center)
            .css_classes(["circular", "flat", "mini-player-icon-btn"])
            .build();
        prev_btn.connect_clicked(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_| {
                win.imp().player_controls.prev_song();
            }
        ));

        let play_btn = Button::builder()
            .icon_name("media-playback-start-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .width_request(30)
            .height_request(30)
            .valign(Align::Center)
            .tooltip_text(gettext("Play/Pause"))
            .css_classes(["circular", "mini-player-play-btn"])
            .build();
        play_btn.connect_clicked(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_| {
                win.toggle_play_pause();
            }
        ));

        let next_btn = Button::builder()
            .icon_name("media-skip-forward-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .tooltip_text(gettext("Next song"))
            .valign(Align::Center)
            .css_classes(["circular", "flat", "mini-player-icon-btn"])
            .build();
        next_btn.connect_clicked(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_| {
                win.imp().player_controls.next_song();
            }
        ));

        let like_btn = Button::builder()
            .icon_name("heart-outline-symbolic")
            .focusable(false)
            .focus_on_click(false)
            .tooltip_text(gettext("Like"))
            .valign(Align::Center)
            .css_classes(["circular", "flat", "song-like-btn", "mini-player-icon-btn"])
            .build();
        like_btn.connect_clicked(clone!(
            #[weak(rename_to = win)]
            main_window,
            move |_| {
                win.imp().player_controls.toggle_like();
            }
        ));

        let time_label = Label::builder()
            .label("00:00")
            .halign(Align::End)
            .hexpand(true)
            .margin_start(6)
            .valign(Align::Center)
            .css_classes(["mini-player-time"])
            .build();
        let attr_list = pango::AttrList::new();
        attr_list.insert(pango::AttrFontFeatures::new("tnum=1"));
        time_label.set_attributes(Some(&attr_list));

        controls.append(&prev_btn);
        controls.append(&play_btn);
        controls.append(&next_btn);
        controls.append(&like_btn);
        controls.append(&time_label);
        right.append(&controls);

        card.append(&right);
        handle.set_child(Some(&card));
        root_vbox.append(&handle);

        // 底部独立进度滑块区（位于 WindowHandle 之外，拖动进度绝不与拖拽窗口冲突）
        let seek_adjustment = Adjustment::new(0.0, 0.0, 1_000_000.0, 5_000_000.0, 15_000_000.0, 0.0);
        let seek_scale = Scale::builder()
            .orientation(Orientation::Horizontal)
            .adjustment(&seek_adjustment)
            .draw_value(false)
            .has_origin(true)
            .round_digits(-1)
            .focusable(false)
            .hexpand(true)
            .margin_start(10)
            .margin_end(10)
            .margin_bottom(6)
            .tooltip_text(gettext("Click or drag to seek"))
            .css_classes(["mini-player-scale"])
            .build();

        // 监听 GtkScale 内置点击与拖拽手势：拖动时实时预览时间、松手后一次性提交 seek
        for ctrl in seek_scale.observe_controllers().into_iter().flatten() {
            if let Ok(click) = ctrl.clone().downcast::<GestureClick>() {
                click.connect_pressed(clone!(
                    #[weak(rename_to = mini)]
                    self,
                    move |_, _, _, _| {
                        mini.imp().seeking.set(true);
                    }
                ));
                click.connect_released(clone!(
                    #[weak(rename_to = mini)]
                    self,
                    #[weak(rename_to = win)]
                    main_window,
                    move |_, _, _, _| {
                        mini.commit_user_seek(&win);
                    }
                ));
                click.connect_stopped(clone!(
                    #[weak(rename_to = mini)]
                    self,
                    move |_| {
                        mini.imp().seeking.set(false);
                    }
                ));
            } else if let Ok(drag) = ctrl.downcast::<GestureDrag>() {
                drag.connect_drag_begin(clone!(
                    #[weak(rename_to = mini)]
                    self,
                    move |_, _, _| {
                        mini.imp().seeking.set(true);
                    }
                ));
                drag.connect_drag_end(clone!(
                    #[weak(rename_to = mini)]
                    self,
                    #[weak(rename_to = win)]
                    main_window,
                    move |_, _, _| {
                        mini.commit_user_seek(&win);
                    }
                ));
            }
        }

        seek_scale.connect_change_value(clone!(
            #[weak(rename_to = mini)]
            self,
            #[weak(rename_to = win)]
            main_window,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, _, val| {
                let dur = mini.imp().duration_sec.get();
                if dur == 0 {
                    return glib::Propagation::Stop;
                }
                let target_usec = clamp_seek_usec(val, dur);
                if let Some(lbl) = mini.imp().time_label.get() {
                    lbl.set_label(&format_mini_time(target_usec, dur));
                }
                // 滚轮或非按住拖拽引发的变更立即生效
                if !mini.imp().seeking.get() {
                    mini.imp().last_user_seek.set(Some(Instant::now()));
                    win.imp().player_controls.seek_to(target_usec);
                }
                glib::Propagation::Proceed
            }
        ));

        root_vbox.append(&seek_scale);
        overlay.add_overlay(&root_vbox);

        self.set_content(Some(&overlay));

        // 聚焦时支持常用播放快捷键
        let key_ctrl = EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(
            #[weak(rename_to = win)]
            main_window,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, mods| {
                let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
                let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
                match key {
                    gdk::Key::Escape => {
                        win.exit_mini_player();
                        glib::Propagation::Stop
                    }
                    gdk::Key::M | gdk::Key::m if ctrl && shift => {
                        win.exit_mini_player();
                        glib::Propagation::Stop
                    }
                    gdk::Key::space => {
                        win.toggle_play_pause();
                        glib::Propagation::Stop
                    }
                    gdk::Key::n | gdk::Key::N if ctrl => {
                        win.imp().player_controls.next_song();
                        glib::Propagation::Stop
                    }
                    gdk::Key::b | gdk::Key::B if ctrl => {
                        win.imp().player_controls.prev_song();
                        glib::Propagation::Stop
                    }
                    gdk::Key::l | gdk::Key::L if ctrl => {
                        win.imp().player_controls.toggle_like();
                        glib::Propagation::Stop
                    }
                    gdk::Key::Right if ctrl => {
                        win.imp().player_controls.seek_by(5_000_000);
                        glib::Propagation::Stop
                    }
                    gdk::Key::Left if ctrl => {
                        win.imp().player_controls.seek_by(-5_000_000);
                        glib::Propagation::Stop
                    }
                    _ => glib::Propagation::Proceed,
                }
            }
        ));
        self.add_controller(key_ctrl);

        self.connect_close_request(clone!(
            #[weak(rename_to = win)]
            main_window,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |mini| {
                if mini.imp().closing_for_quit.get() {
                    return glib::Propagation::Proceed;
                }
                if win.hides_on_close() {
                    win.imp().player_controls.save_current_state();
                    mini.set_visible(false);
                    glib::Propagation::Stop
                } else if let Some(app) = win
                    .application()
                    .and_downcast::<crate::application::NeteaseCloudMusicGtk4Application>()
                {
                    app.graceful_quit();
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
        ));

        let _ = imp.fluid_bg.set(fluid_bg);
        let _ = imp.cover_stack.set(cover_stack);
        let _ = imp.cover_image.set(cover_image);
        let _ = imp.title_label.set(title_label);
        let _ = imp.artist_label.set(artist_label);
        let _ = imp.play_button.set(play_btn);
        let _ = imp.like_button.set(like_btn);
        let _ = imp.time_label.set(time_label);
        let _ = imp.seek_adjustment.set(seek_adjustment);
        let _ = imp.seek_scale.set(seek_scale);
    }

    fn commit_user_seek(&self, main_window: &NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();
        if !imp.seeking.replace(false) {
            return;
        }
        let dur = imp.duration_sec.get();
        if dur == 0 {
            return;
        }
        let Some(scale) = imp.seek_scale.get() else {
            return;
        };
        let target_usec = clamp_seek_usec(scale.value(), dur);
        imp.last_user_seek.set(Some(Instant::now()));
        imp.last_sec.set(target_usec / 1_000_000);
        if let Some(lbl) = imp.time_label.get() {
            lbl.set_label(&format_mini_time(target_usec, dur));
        }
        main_window.imp().player_controls.seek_to(target_usec);
    }

    fn bind_signals(&self, main_window: &NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();
        if imp.signals_bound.replace(true) {
            return;
        }
        main_window.connect_local(
            "current-song-changed",
            false,
            clone!(
                #[weak(rename_to = mini)]
                self,
                #[weak(rename_to = win)]
                main_window,
                #[upgrade_or]
                None,
                move |_| {
                    mini.sync_from_main(&win);
                    None
                }
            ),
        );
        main_window.connect_local(
            "playing-state-changed",
            false,
            clone!(
                #[weak(rename_to = mini)]
                self,
                #[upgrade_or]
                None,
                move |args| {
                    let is_playing = args[1].get::<bool>().unwrap_or(false);
                    mini.set_playing(is_playing);
                    None
                }
            ),
        );
        main_window.connect_local(
            "song-like-changed",
            false,
            clone!(
                #[weak(rename_to = mini)]
                self,
                #[upgrade_or]
                None,
                move |args| {
                    let id = args[1].get::<u64>().unwrap_or(0);
                    let liked = args[2].get::<bool>().unwrap_or(false);
                    if id != 0 && id == mini.imp().current_song_id.get() {
                        mini.set_liked(liked);
                    }
                    None
                }
            ),
        );
    }

    pub fn sync_from_main(&self, main_window: &NeteaseCloudMusicGtk4Window) {
        let is_playing = main_window.is_playing();
        self.set_playing(is_playing);

        let pc = main_window.imp().player_controls.get();
        let dur_sec: u64 = pc.property("duration");
        let pos_usec = pc.imp().seek_scale.value().max(0.0) as u64;
        self.imp().seeking.set(false);
        self.imp().last_user_seek.set(None);
        self.update_progress(pos_usec, dur_sec);

        if let Some(si) = main_window.current_song() {
            self.update_song(&si, main_window);
        } else {
            self.imp().current_song_id.set(0);
            self.imp().current_album_id.set(0);
            if let Some(lbl) = self.imp().title_label.get() {
                lbl.set_label(&gettext("Not playing"));
                lbl.set_tooltip_text(None);
            }
            if let Some(lbl) = self.imp().artist_label.get() {
                lbl.set_label("");
            }
            if let Some(stack) = self.imp().cover_stack.get() {
                stack.set_visible_child_name("placeholder");
            }
            if let Some(bg) = self.imp().fluid_bg.get() {
                bg.clear_cover_visual();
            }
            self.set_liked(false);
        }
    }

    fn update_song(&self, si: &SongInfo, main_window: &NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();
        imp.current_song_id.set(si.id);
        if let Some(lbl) = imp.title_label.get() {
            lbl.set_label(&si.name);
            lbl.set_tooltip_text(Some(&si.name));
        }
        let artist_text = if si.album.is_empty() {
            si.singer.clone()
        } else {
            format!("{} · {}", si.singer, si.album)
        };
        if let Some(lbl) = imp.artist_label.get() {
            lbl.set_label(&artist_text);
            lbl.set_tooltip_text(Some(&artist_text));
        }

        let liked = main_window.imp().user_like_song_contains(&si.id);
        self.set_liked(liked);

        if imp.current_album_id.get() == si.album_id && si.album_id != 0 {
            return;
        }
        imp.current_album_id.set(si.album_id);

        let candidates = if si.album_id != 0 {
            vec![
                CACHE.join(format!("{}-cover-600.jpg", si.album_id)),
                CACHE.join(format!("{}-songlist.jpg", si.album_id)),
                CACHE.join(format!("{}-thumb.jpg", si.album_id)),
            ]
        } else {
            vec![
                CACHE.join(format!("song-{}-cover-600.jpg", si.id)),
                CACHE.join(format!("song-{}-cover.jpg", si.id)),
                CACHE.join(format!("song-{}-thumb.jpg", si.id)),
            ]
        };

        if let Some(existing) = candidates.iter().find(|p| p.exists()) {
            self.apply_cover_from_file(existing);
            return;
        }

        if let Some(stack) = imp.cover_stack.get() {
            stack.set_visible_child_name("placeholder");
        }
        if let Some(bg) = imp.fluid_bg.get() {
            bg.clear_cover_visual();
        }
        if !si.pic_url.is_empty() {
            if let Some(sender) = main_window.imp().sender.get() {
                let target = if si.album_id != 0 {
                    CACHE.join(format!("{}-songlist.jpg", si.album_id))
                } else {
                    CACHE.join(format!("song-{}-cover.jpg", si.id))
                };
                let target_cb = target.clone();
                let mini_weak = SendWeakRef::from(self.downgrade());
                let expected_album = si.album_id;
                let expected_song = si.id;
                let _ = sender.send_blocking(Action::DownloadImage(
                    si.pic_url.clone(),
                    target,
                    320,
                    320,
                    Some(Arc::new(move |_| {
                        if let Some(mini) = mini_weak.upgrade() {
                            let same = if expected_album != 0 {
                                mini.imp().current_album_id.get() == expected_album
                            } else {
                                mini.imp().current_song_id.get() == expected_song
                            };
                            if same {
                                mini.apply_cover_from_file(&target_cb);
                            }
                        }
                    })),
                ));
            }
        }
    }

    fn apply_cover_from_file(&self, path: &Path) {
        let imp = self.imp();
        imp.current_cover_path.replace(Some(path.to_path_buf()));
        if let Ok(texture) = gdk::Texture::from_filename(path) {
            if let Some(img) = imp.cover_image.get() {
                img.set_paintable(Some(&texture));
            }
            if let Some(stack) = imp.cover_stack.get() {
                stack.set_visible_child_name("image");
            }
        }
        let palette = extract_ambient_palette(path).unwrap_or_else(AmbientPalette::default);
        let fluid_tex = make_fluid_cover_texture(path);
        if let Some(bg) = imp.fluid_bg.get() {
            bg.set_cover_visual(palette, fluid_tex);
        }
    }

    pub fn set_playing(&self, is_playing: bool) {
        if let Some(btn) = self.imp().play_button.get() {
            btn.set_icon_name(if is_playing {
                "media-playback-pause-symbolic"
            } else {
                "media-playback-start-symbolic"
            });
        }
        if let Some(bg) = self.imp().fluid_bg.get() {
            bg.set_playing(is_playing);
        }
    }

    pub fn set_liked(&self, liked: bool) {
        self.imp().liked.set(liked);
        if let Some(btn) = self.imp().like_button.get() {
            btn.set_icon_name(if liked {
                "heart-filled-symbolic"
            } else {
                "heart-outline-symbolic"
            });
            if liked {
                btn.add_css_class("liked");
            } else {
                btn.remove_css_class("liked");
            }
        }
    }

    pub fn update_progress(&self, pos_usec: u64, dur_sec: u64) {
        let imp = self.imp();
        imp.duration_sec.set(dur_sec);
        let dur_usec = dur_sec.saturating_mul(1_000_000);
        if let Some(adj) = imp.seek_adjustment.get() {
            let upper = if dur_usec > 0 {
                dur_usec as f64
            } else {
                1_000_000.0
            };
            if (adj.upper() - upper).abs() > 1.0 {
                adj.set_upper(upper);
            }
        }
        if imp.seeking.get() {
            return;
        }
        if let Some(ts) = imp.last_user_seek.get() {
            if ts.elapsed().as_millis() < SEEK_GUARD_MS {
                return;
            }
        }
        if let Some(scale) = imp.seek_scale.get() {
            let val = if dur_usec > 0 {
                pos_usec.min(dur_usec) as f64
            } else {
                0.0
            };
            scale.set_value(val);
        }
        let sec = pos_usec / 1_000_000;
        let sec_changed = imp.last_sec.replace(sec) != sec;
        let dur_changed = imp.last_dur.replace(dur_sec) != dur_sec;
        if sec_changed || dur_changed || dur_sec == 0 {
            if let Some(lbl) = imp.time_label.get() {
                lbl.set_label(&format_mini_time(pos_usec, dur_sec));
            }
        }
    }

    pub fn prepare_quit(&self) {
        self.imp().closing_for_quit.set(true);
        self.set_visible(false);
    }
}

#[cfg(test)]
mod tests {
    use super::{clamp_seek_usec, format_mini_time};

    #[test]
    fn test_format_mini_time() {
        assert_eq!(format_mini_time(0, 0), "00:00");
        assert_eq!(format_mini_time(65_000_000, 240), "01:05 / 04:00");
        assert_eq!(format_mini_time(999_000_000, 120), "02:00 / 02:00");
    }

    #[test]
    fn test_clamp_seek_usec() {
        assert_eq!(clamp_seek_usec(50_000_000.0, 0), 0);
        assert_eq!(clamp_seek_usec(-10.0, 200), 0);
        assert_eq!(clamp_seek_usec(100_000_000.0, 200), 100_000_000);
        assert_eq!(clamp_seek_usec(300_000_000.0, 200), 200_000_000);
        assert_eq!(clamp_seek_usec(f64::NAN, 200), 0);
    }
}
