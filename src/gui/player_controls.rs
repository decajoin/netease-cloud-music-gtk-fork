//
// player_controls.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use async_channel::Sender;
use gettextrs::gettext;
use gio::Settings;
use glib::{
    ParamSpec, ParamSpecBoolean, ParamSpecDouble, ParamSpecEnum, ParamSpecUInt, ParamSpecUInt64,
    Value, clone, source::Priority,
};
use gst::{ClockTime, prelude::ObjectExt};
use gstreamer_play::{prelude::ElementExt, *};
use gtk::{CompositeTemplate, GestureClick, glib, prelude::*, subclass::prelude::*, *};
use log::*;
use mpris_server::PlaybackStatus;
use ncm_api::{SongInfo, SongList, SongQuality};
use once_cell::sync::*;

use crate::{
    application::{Action, HEARTBEAT_ACTIVE, HeartbeatExtendMode, PERSONAL_FM_ACTIVE},
    audio::*,
    model::ImageDownloadImpl,
    path::CACHE,
    utils::*,
};
use std::{
    cell::{Cell, RefCell},
    fs, path,
    rc::Rc,
    sync::{Arc, Mutex},
    thread,
    time::Instant,
};

glib::wrapper! {
    pub struct PlayerControls(ObjectSubclass<imp::PlayerControls>)
        @extends gtk::Widget, gtk::Box,
        @implements gtk::Accessible, gtk::Buildable,gtk::ConstraintTarget, gtk::Orientable;
}

impl PlayerControls {
    pub fn new() -> Self {
        let player_controls: PlayerControls = glib::Object::new();
        player_controls
    }

    pub fn set_sender(&self, sender: Sender<Action>) {
        self.imp().sender.set(sender).unwrap();
        self.connect_gst_signals();
        self.bind_click();
        self.setup_mpris();
    }

    fn setup_settings(&self) {
        let settings = Settings::new(crate::APP_ID);

        self.imp()
            .settings
            .set(settings)
            .expect("Could not set `Settings`.");
    }

    fn setup_volume_controls(&self) {
        let imp = self.imp();
        let vol_btn = imp.volume_button.get();
        let vol_popover = imp.volume_popover.get();

        // 在音量图标上滚动滚轮即可无极微调音量，无需打开弹窗
        let btn_scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        let obj_weak = self.downgrade();
        btn_scroll.connect_scroll(move |_, _, dy| {
            if let Some(obj) = obj_weak.upgrade() {
                let delta = scroll_volume_delta(dy);
                if delta.abs() > 0.0 {
                    obj.adjust_volume(delta);
                }
            }
            glib::Propagation::Stop
        });
        vol_btn.add_controller(btn_scroll);

        // 在音量弹窗任意区域滚动同样走统一平滑无极滚轮逻辑
        let pop_scroll = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        pop_scroll.set_propagation_phase(PropagationPhase::Capture);
        let obj_weak = self.downgrade();
        pop_scroll.connect_scroll(move |_, _, dy| {
            if let Some(obj) = obj_weak.upgrade() {
                let delta = scroll_volume_delta(dy);
                if delta.abs() > 0.0 {
                    obj.adjust_volume(delta);
                }
            }
            glib::Propagation::Stop
        });
        vol_popover.add_controller(pop_scroll);

        // 右键或中键点击底栏音量按钮直接一键静音/取消静音
        let click = GestureClick::new();
        click.set_button(0);
        let obj_weak = self.downgrade();
        click.connect_pressed(move |gesture, _, _, _| {
            let btn = gesture.current_button();
            if btn == 2 || btn == 3 {
                if let Some(obj) = obj_weak.upgrade() {
                    obj.toggle_mute();
                }
                gesture.set_state(EventSequenceState::Claimed);
            }
        });
        vol_btn.add_controller(click);
    }

    fn settings(&self) -> &Settings {
        self.imp().settings.get().expect("Could not get settings.")
    }

    fn load_settings(&self) {
        let settings = self.settings();
        let loop_state = settings.string("repeat-variant");
        let loop_state = LoopsState::from_str(loop_state.as_str());

        if self.property::<LoopsState>("loops") == loop_state {
            self.sync_loops_state(loop_state);
        } else {
            self.set_loops(loop_state);
        }
        let initial_vol = if settings.boolean("mute-start") {
            0.0
        } else {
            settings.double("volume").clamp(0.0, 1.0)
        };
        self.set_volume(initial_vol);
        self.sync_volume_ui(initial_vol);

        settings.bind("music-rate", self, "music-rate").build();
    }

    pub fn setup_mpris(&self) {
        let imp = self.imp();
        let sender = imp.sender.get().unwrap().clone();
        crate::MAINCONTEXT.spawn_local_with_priority(Priority::LOW, async move {
            if let Ok(mc) = MprisController::new().await {
                sender.send(Action::InitMpris(mc)).await.unwrap();
            }
        });
    }

    pub fn init_mpris(&self, mpris: MprisController) {
        let imp = self.imp();
        imp.mpris.set(Rc::new(mpris)).unwrap();

        if let Some(mpris) = imp.mpris.get() {
            mpris.setup_signals(self);

            // 如果有恢复的播放列表，同步状态到 MPRIS
            if imp.restored.get() {
                if let Some(song_info) = self.get_current_song() {
                    let play_position = self.get_play_position();
                    crate::MAINCONTEXT.spawn_local_with_priority(
                        Priority::LOW,
                        clone!(
                            #[weak]
                            mpris,
                            async move {
                                mpris.update_metadata(&song_info).await.ok();
                                mpris
                                    .set_playback_status(PlaybackStatus::Stopped)
                                    .await
                                    .ok();
                                mpris.set_position(play_position as i64);
                                mpris.seeked(play_position as i64).await.ok();
                            }
                        ),
                    );
                }
            }
        }
    }

    pub fn setup_debounce(&self) {
        let imp = self.imp();
        let debounce = Debounce::new();
        imp.debounce.set(debounce).unwrap();
    }

    pub fn setup_player(&self) {
        let imp = self.imp();
        let player = Play::new(None::<PlayVideoRenderer>);
        let player_signal = PlaySignalAdapter::new(&player);
        let mut config = player.config();
        config.set_user_agent(
            "User-Agent: Mozilla/5.0 (X11; Linux x86_64; rv:100.0) Gecko/20100101 Firefox/100.0",
        );
        config.set_position_update_interval(250);
        config.set_seek_accurate(true);
        player.set_config(config).unwrap();
        player.set_volume(0.0);

        let pipeline = player.pipeline();

        let flags = pipeline.property_value("flags");
        let flags_class = glib::FlagsClass::with_type(flags.type_()).unwrap();
        let flags = flags_class
            .builder_with_value(flags)
            .unwrap()
            .set_by_nick("download")
            .build()
            .unwrap();
        pipeline.set_property_from_value("flags", &flags);

        imp.player.set(player).unwrap();
        imp.player_signal.set(player_signal).unwrap();
    }

    pub fn play(&self, song_info: SongInfo) {
        let imp = self.imp();

        let sender = imp.sender.get().unwrap();
        // 切换新歌前结算上一首的实际收听时长，满足阈值则上报听歌记录
        if let Some(rec) = imp.scrobble.borrow_mut().start_track(
            song_info.id,
            song_info.album_id,
            song_info.duration / 1000,
            Instant::now(),
        ) {
            let _ = sender.send_blocking(Action::Scrobble(
                rec.song_id,
                rec.source_id,
                rec.played_secs,
            ));
        }
        let player = imp.player.get().unwrap();
        imp.prefetched_song_id.set(0);
        imp.last_progress_sec.set(u64::MAX);
        imp.last_saved_minute.set(0);
        player.stop();
        player.set_uri(Some(&song_info.song_url));
        player.set_volume(self.property("volume"));
        player.play();

        // 如果存在待执行的 seek 位置，在开始播放后立即定位
        let pending = imp.pending_seek_position.get();
        if pending > 0 {
            imp.pending_seek_position.set(0);
            player.seek(ClockTime::from_useconds(pending));
        }

        self.init_play_info(song_info);
    }

    pub fn next_song(&self) {
        let next_button = self.imp().next_button.get();
        next_button.emit_clicked();
    }

    pub fn prev_song(&self) {
        let prev_button = self.imp().prev_button.get();
        prev_button.emit_clicked();
    }

    pub fn toggle_play_pause(&self) {
        let play_button = self.imp().play_button.get();
        play_button.emit_clicked();
    }

    pub fn init_play_info(&self, song_info: SongInfo) {
        let imp = self.imp();
        let cover_image = imp.cover_image.get();
        let mut path_cover = CACHE.clone();
        path_cover.push(format!("{}-songlist.jpg", song_info.album_id));
        if path_cover.exists() {
            cover_image.set_from_file(Some(&path_cover));
        } else {
            cover_image.set_icon_name(Some("image-missing-symbolic"));
            let sender = imp.sender.get().unwrap().clone();
            cover_image.set_from_net(
                song_info.pic_url.to_owned(),
                path_cover.to_owned(),
                (140, 140),
                &sender,
            );
        }

        let title_label = imp.title_label.get();
        title_label.set_label(&song_info.name);
        title_label.set_tooltip_text(Some(&song_info.name));

        let artist_label = imp.artist_label.get();
        artist_label.set_label(&song_info.singer);

        self.update_quality_badge(song_info.quality.actual.or(song_info.quality.selected));

        let volume = self.property("volume");
        if let Some(mpris) = imp.mpris.get() {
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        if let Err(err) = mpris.update_metadata(&song_info).await {
                            warn!("设置 MPRIS metadata 失败: {err:?}");
                        }
                        if let Err(err) = mpris.set_playback_status(PlaybackStatus::Playing).await {
                            warn!("设置 MPRIS 播放状态失败: {err:?}");
                        }
                        if let Err(err) = mpris.set_volume(volume).await {
                            warn!("设置 MPRIS 音量失败: {err:?}");
                        }
                        mpris.set_position(0);
                        mpris.seeked(0).await.ok();
                    }
                ),
            );
        }
    }

    pub fn connect_gst_signals(&self) {
        let imp = self.imp();
        let sender_ = imp.sender.get().unwrap().clone();
        let player = imp.player.get().unwrap();
        let player_sig = imp.player_signal.get().unwrap();

        let sender = sender_.clone();
        // need gstplay's playbin bus
        let bus = player.pipeline().bus().unwrap();
        bus.connect_message(Some("element"), move |_, msg| {
            use gst::MessageView;
            if let MessageView::Element(ele) = msg.view() {
                if let Some(stu) = ele.structure() {
                    if "GstCacheDownloadComplete" == stu.name() {
                        if let Ok(loc) = stu.get::<String>("location") {
                            sender
                                .send_blocking(Action::GstCacheDownloadComplete(loc))
                                .unwrap();
                        }
                    }
                }
            }
        });

        let sender = sender_.clone();
        let old_msec: Cell<u64> = Cell::new(0);
        player_sig.connect_position_updated(move |_, clock| {
            if let Some(clock) = clock {
                // mseconds -> milliseconds
                // useconds -> microseconds
                let msec = clock.mseconds();
                if old_msec.get() / 500 != msec / 500 {
                    sender
                        .send_blocking(Action::ScaleSeekUpdate(clock.useconds()))
                        .unwrap();
                    old_msec.replace(msec);
                }
            }
        });

        let sender = sender_.clone();
        player_sig.connect_duration_changed(move |_, clock| {
            if let Some(clock) = clock {
                sender
                    .send_blocking(Action::GstDurationChanged(clock.useconds()))
                    .unwrap();
            }
        });

        let sender = sender_.clone();
        player_sig.connect_end_of_stream(move |_| {
            sender.send_blocking(Action::TrackEndOfStream).unwrap();
        });

        let sender = sender_.clone();
        player_sig.connect_error(move |_, e, _| {
            sender
                .send_blocking(Action::AddToast(gettext_f(
                    "Playback error:{err}",
                    &[("err", &e.to_string())],
                )))
                .unwrap();
            sender.send_blocking(Action::PlayNextSong).unwrap();
        });

        let sender = sender_.clone();
        player_sig.connect_state_changed(move |_, state| {
            sender
                .send_blocking(Action::GstStateChanged(state))
                .unwrap();
        });

        let sender = sender_.clone();
        player_sig.connect_volume_changed(move |_, volume| {
            sender
                .send_blocking(Action::GstVolumeChanged(volume))
                .unwrap();
        });

        // let sender = sender_.clone();
        // player_sig.connect_buffering(move |_, percent| {});
    }

    // msec -> microseconds
    pub fn scale_seek_update(&self, msec: u64) {
        let imp = self.imp();

        let seek_scale = imp.seek_scale.get();
        seek_scale.set_value(msec as f64);

        let sec = msec / 10u64.pow(6);
        // 仅在秒数真正变化时更新进度标签，避免每秒 2 次无意义字符串分配与文本重排
        if imp.last_progress_sec.replace(sec) != sec {
            let duration = format!("{:0>2}:{:0>2}", sec / 60, sec % 60);
            imp.progress_time_label.get().set_label(&duration);
        }

        // 定期保存播放进度（每分钟仅异步保存 1 次，避免 500ms 回调造成同分钟双写与主线程阻塞）
        let minute = sec / 60;
        if minute > 0 && imp.last_saved_minute.get() != minute {
            imp.last_saved_minute.set(minute);
            self.set_play_position(msec);
            self.save_playlist();
        }

        // 按 MPRIS2 规范，正常播放期间仅更新内存 Position，不每 500ms 误广播 Seeked D-Bus 信号
        if let Some(mpris) = self.imp().mpris.get() {
            mpris.set_position(msec as i64);
        }

        // 仅在停留在歌词页时直接同步更新高亮，省去每 500ms 克隆 SongInfo 与 channel/异步调度开销
        if let Some(win) = self
            .root()
            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
        {
            win.update_lyrics_timestamp(msec / 1000);
            if let Some(mini) = win.mini_player_if_visible() {
                let dur_sec: u64 = self.property("duration");
                mini.update_progress(msec, dur_sec);
            }
        }

        let sender = imp.sender.get().unwrap();
        // 有效连续播放满 3 秒后上报一次 startplay，写入网易云「最近播放」（避免快速切歌刷屏）
        if let Some((song_id, source_id)) = imp
            .scrobble
            .borrow_mut()
            .take_start_report_if_eligible(Instant::now())
        {
            let _ = sender.send_blocking(Action::ScrobbleStart(song_id, source_id));
        }

        // 当剩余 5 秒内时提前获取下首歌曲的播放链接（防止无符号减法下溢和重复请求）。
        let duration: u64 = self.property("duration");
        if duration > 5 && duration.saturating_sub(sec) <= 5 {
            if let Some(si) = self.get_next_song() {
                if imp.prefetched_song_id.get() != si.id {
                    imp.prefetched_song_id.set(si.id);
                    sender.send_blocking(Action::GetSongUrl(si)).unwrap();
                }
            }
        }
    }

    pub fn seek_to(&self, position_usec: u64) {
        let duration_sec: u64 = self.property("duration");
        let max_usec = duration_sec.saturating_mul(1_000_000);
        let target = if max_usec > 0 {
            position_usec.min(max_usec)
        } else {
            position_usec
        };
        self.gst_position_update(target);
        self.imp().seek_scale.set_value(target as f64);
        let sec = target / 1_000_000;
        self.imp()
            .progress_time_label
            .get()
            .set_label(&format!("{:0>2}:{:0>2}", sec / 60, sec % 60));

        if let Some(mpris) = self.imp().mpris.get() {
            mpris.set_position(target as i64);
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        mpris.seeked(target as i64).await.ok();
                    }
                ),
            );
        }
    }

    pub fn seek_by(&self, offset_usec: i64) {
        let current = self
            .imp()
            .player
            .get()
            .and_then(|p| p.position())
            .map(|p| p.useconds() as i64)
            .unwrap_or_else(|| self.imp().seek_scale.value() as i64);
        let target = (current + offset_usec).max(0) as u64;
        self.seek_to(target);
    }

    pub fn update_quality_badge(&self, quality: Option<SongQuality>) {
        let badge = self.imp().quality_badge.get();
        badge.remove_css_class("quality-hifi");
        badge.remove_css_class("quality-master");

        let Some(q) = quality else {
            badge.set_visible(false);
            return;
        };
        let (label, tooltip, extra_class) = quality_badge_meta(q);
        badge.set_label(&gettext(label));
        badge.set_tooltip_text(Some(tooltip));
        if let Some(cls) = extra_class {
            badge.add_css_class(cls);
        }
        badge.set_visible(true);
    }

    pub fn adjust_volume(&self, delta: f64) {
        let current: f64 = self.property("volume");
        let next = (current + delta).clamp(0.0, 1.0);
        self.set_volume(next);
    }

    pub fn toggle_mute(&self) {
        let imp = self.imp();
        let current: f64 = self.property("volume");
        if current > 0.001 {
            imp.mute_restore_volume.set(current);
            self.set_volume(0.0);
        } else {
            let restore = imp.mute_restore_volume.get();
            self.set_volume(if restore > 0.001 { restore } else { 0.4 });
        }
    }

    pub fn toggle_like(&self) {
        self.imp().like_button.get().emit_clicked();
    }

    pub fn toggle_playlist_lyrics(&self) {
        self.imp().playlist_lyrics_cb();
    }

    pub fn raise_window(&self) {
        if let Some(sender) = self.imp().sender.get() {
            let _ = sender.send_blocking(Action::ShowMainWindow);
        }
    }

    pub fn quit_app(&self) {
        if let Some(sender) = self.imp().sender.get() {
            let _ = sender.send_blocking(Action::Quit);
        }
    }

    pub fn scale_value_update(&self) {
        let value: f64 = self.property("scale-value");
        self.gst_position_update(value as u64);

        if let Some(mpris) = self.imp().mpris.get() {
            mpris.set_position(value as i64);
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        mpris.seeked(value as i64).await.ok();
                    }
                ),
            );
        }
    }

    // msec -> microseconds
    pub fn gst_position_update(&self, msec: u64) {
        let imp = self.imp();
        let player = imp.player.get().unwrap();
        player.seek(ClockTime::from_useconds(msec));
    }

    pub fn gst_duration_changed(&self, msec: u64) {
        let imp = self.imp();
        let sec = msec / 10u64.pow(6);

        let duration = format!("{:0>2}:{:0>2}", sec / 60, sec % 60);

        imp.seek_scale.set_range(0.0, msec as f64);
        imp.duration_label.get().set_label(&duration);

        self.set_property("duration", sec);
        imp.scrobble.borrow_mut().on_duration_updated(sec);

        if let Some(mpris) = imp.mpris.get() {
            if let Some(mut si) = self.get_current_song() {
                si.duration = msec / 1000;
                crate::MAINCONTEXT.spawn_local_with_priority(
                    Priority::LOW,
                    clone!(
                        #[weak]
                        mpris,
                        async move {
                            mpris.update_metadata(&si).await.ok();
                        }
                    ),
                );
            }
        }
    }

    pub fn flush_scrobble(&self, is_eos: bool) -> Option<ScrobbleRecord> {
        self.imp()
            .scrobble
            .borrow_mut()
            .take_report_if_eligible(is_eos, Instant::now())
    }

    pub fn stop_for_quit(&self) {
        if let Some(player) = self.imp().player.get() {
            player.stop();
        }
    }

    pub fn gst_state_changed(&self, state: PlayState) {
        let imp = self.imp();
        let play_button = imp.play_button.get();
        let now = Instant::now();
        match state {
            PlayState::Stopped => {
                play_button.set_icon_name("media-playback-start-symbolic");
                imp.scrobble.borrow_mut().on_state_changed(false, now);
                // 同步播放状态，确保保存时反映实际播放情况
                if let Ok(mut playlist) = imp.playlist.lock() {
                    playlist.set_play_state(false);
                }
                if let Some(win) = self
                    .root()
                    .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                {
                    win.set_playing_state(false);
                }
            }
            PlayState::Paused => {
                play_button.set_icon_name("media-playback-start-symbolic");
                imp.scrobble.borrow_mut().on_state_changed(false, now);
                if let Ok(mut playlist) = imp.playlist.lock() {
                    playlist.set_play_state(false);
                }
                if let Some(win) = self
                    .root()
                    .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                {
                    win.set_playing_state(false);
                }
            }
            PlayState::Playing => {
                play_button.set_icon_name("media-playback-pause-symbolic");
                imp.scrobble.borrow_mut().on_state_changed(true, now);
                if let Ok(mut playlist) = imp.playlist.lock() {
                    playlist.set_play_state(true);
                }
                if let Some(win) = self
                    .root()
                    .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                {
                    win.set_playing_state(true);
                }
            }
            _ => (),
        }
    }

    pub fn gst_volume_changed(&self, volume: f64) {
        let volume = volume.clamp(0.0, 1.0);
        let imp = self.imp();
        // 用户刚刚手动拖动/滚动音量条时忽略 GStreamer 的异步回声通知，防止滑块回弹抖动
        if let Some(ts) = imp.last_user_volume_change.get() {
            if ts.elapsed().as_millis() < 150 {
                return;
            }
        }
        let current: f64 = self.property("volume");
        if (current - volume).abs() < 0.005 {
            return;
        }
        self.set_property("volume", volume);
    }

    pub fn gst_cache_download_complete(&self, loc: String) {
        let duration: u64 = self.property("duration");
        // 不缓存小于 30 秒时长的乐曲(vip试听)
        if duration > 30 {
            if let Some(si) = self.get_current_song() {
                let rate = self.property::<u32>("music-rate");
                let src = path::PathBuf::from(loc);
                let dst = crate::path::get_music_cache_path(si.id, rate);
                thread::spawn(|| {
                    if let Err(err) = fs::copy(src, dst) {
                        log::error!("{:?}", err);
                    }
                });
            }
        }
    }

    pub fn bind_shortcut(&self) {
        // 播放按钮
        let play_button = self.imp().play_button.get();
        let controller = ShortcutController::new();
        let trigger = ShortcutTrigger::parse_string("<primary>space").unwrap();
        let action = ActivateAction::get();
        let shortcut = Shortcut::new(Some(trigger), Some(action));
        controller.add_shortcut(shortcut);
        controller.set_scope(ShortcutScope::Global);
        play_button.add_controller(controller);

        // 上一曲按钮
        let prev_button = self.imp().prev_button.get();
        let controller = ShortcutController::new();
        let trigger = ShortcutTrigger::parse_string("<primary>b").unwrap();
        let action = ActivateAction::get();
        let shortcut = Shortcut::new(Some(trigger), Some(action));
        controller.add_shortcut(shortcut);
        controller.set_scope(ShortcutScope::Global);
        prev_button.add_controller(controller);

        // 下一曲按钮
        let next_button = self.imp().next_button.get();
        let controller = ShortcutController::new();
        let trigger = ShortcutTrigger::parse_string("<primary>n").unwrap();
        let action = ActivateAction::get();
        let shortcut = Shortcut::new(Some(trigger), Some(action));
        controller.add_shortcut(shortcut);
        controller.set_scope(ShortcutScope::Global);
        next_button.add_controller(controller);
    }

    // 绑定拖动播放进度条结束时的事件
    pub fn bind_click(&self) {
        let mut gesture = GestureClick::new();
        let seek_scale = self.imp().seek_scale.get();
        seek_scale
            .observe_controllers()
            .into_iter()
            .for_each(|collection| {
                if let Ok(event) = collection {
                    if event.type_() == GestureClick::static_type() {
                        gesture = event.downcast::<GestureClick>().unwrap();
                    }
                }
            });
        let sender = self.imp().sender.get().unwrap().clone();
        gesture.connect_released(move |_, _, _, _| {
            sender.send_blocking(Action::ScaleValueUpdate).unwrap();
        });
    }

    fn playlist_length(&self) -> usize {
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.len()
        } else {
            0
        }
    }

    pub fn get_list(&self) -> Vec<SongInfo> {
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.get_list()
        } else {
            vec![]
        }
    }

    pub fn add_song(&self, song: SongInfo) {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.add_song(song);
        }
        // 用户选择了新歌曲，清除恢复时保存的播放进度
        self.imp().pending_seek_position.set(0);
        self.imp().restored.set(false);
        self.save_playlist();
    }

    pub fn add_play_next(&self, song: SongInfo) -> bool {
        let should_play = if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.insert_next(song)
        } else {
            false
        };
        // 重置预取状态，使当前曲目临近结束时能正确预取刚插队的新曲目
        self.imp().prefetched_song_id.set(0);
        if should_play {
            self.imp().pending_seek_position.set(0);
            self.imp().restored.set(false);
        }
        self.save_playlist();
        should_play
    }

    pub fn remove_song(&self, song: SongInfo) {
        if let Some(songinfo) = self.get_current_song() {
            if songinfo.id == song.id {
                if self.playlist_length() > 1 {
                    self.next_song();
                } else {
                    self.switch_stop();
                }
            }
            if let Ok(mut playlist) = self.imp().playlist.lock() {
                playlist.remove_song(song);
            }
            self.save_playlist();
        }
    }

    pub fn add_list(&self, list: Vec<SongInfo>) {
        let settings = self.settings();
        let not_ignore_grey = settings.get("not-ignore-grey");
        let list: Vec<SongInfo> = if not_ignore_grey {
            list
        } else {
            list.into_iter()
                .filter(|si| si.copyright.playable())
                .collect()
        };

        if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.add_list(list);
        }
        // 用户选择了新歌单，清除恢复时保存的播放进度
        self.imp().pending_seek_position.set(0);
        self.imp().restored.set(false);
        self.save_playlist();
    }

    pub fn add_list_and_select(&self, list: Vec<SongInfo>, song: SongInfo) -> SongInfo {
        let settings = self.settings();
        let not_ignore_grey: bool = settings.get("not-ignore-grey");
        let mut list: Vec<SongInfo> = if not_ignore_grey {
            list
        } else {
            list.into_iter()
                .filter(|si| si.copyright.playable() || si.id == song.id)
                .collect()
        };
        if !list.iter().any(|si| si.id == song.id) {
            list.push(song.clone());
        }

        let selected = if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.add_list_and_select(list, song.id);
            playlist.current_song().cloned().unwrap_or(song)
        } else {
            song
        };
        // 用户选择了新歌单，清除恢复时保存的播放进度
        self.imp().pending_seek_position.set(0);
        self.imp().restored.set(false);
        self.save_playlist();
        selected
    }

    // 心动模式开启/关闭时更新按钮状态（开启红心高亮）
    pub fn set_heartbeat_active(&self, active: bool) {
        if active {
            self.imp().moved_button.get().add_css_class("heartbeat-active");
        } else {
            self.imp()
                .moved_button
                .get()
                .remove_css_class("heartbeat-active");
        }
    }

    // 私人 FM 开启/关闭时同步垃圾桶按钮可见性
    pub fn set_personal_fm_active(&self, active: bool) {
        self.imp().fm_trash_button.get().set_visible(active);
    }

    // 私人 FM 跳过不喜欢歌曲：移除该曲并决定直接播下一首或请求续推
    pub fn fm_trash_current(&self, song: SongInfo) -> Option<SongInfo> {
        let mut next_to_play = None;
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            let cur_pos = playlist.get_position();
            let old_len = playlist.len();
            playlist.remove_song(song);
            // 若原位置后还有剩余曲目，直接定位并播当前位置的新曲目；否则返回 None 由上层拉取新一批 FM
            if !playlist.is_empty() && cur_pos + 1 < old_len {
                next_to_play = playlist.current_song().cloned();
            }
        }
        self.imp().prefetched_song_id.set(0);
        self.save_playlist();
        next_to_play
    }

    // 追加歌曲到播放列表末尾（过滤灰歌，去重），返回实际追加的歌曲
    pub fn append_list(&self, list: &mut Vec<SongInfo>) -> Vec<SongInfo> {
        let not_ignore_grey: bool = self.settings().get("not-ignore-grey");
        if !not_ignore_grey {
            list.retain(|si| si.copyright.playable());
        }
        let appending = std::mem::take(list);
        let appended = if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.append_list(appending)
        } else {
            vec![]
        };
        self.save_playlist();
        appended
    }

    // 根据 song_id 定位播放位置（心动模式追加续播前使用）
    pub fn sync_playlist_position(&self, song_id: u64) {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.sync_position_with_song_id(song_id);
        }
    }

    pub fn playlist_position(&self) -> usize {
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.get_position()
        } else {
            0
        }
    }

    // 从头播放列表第一首（心动模式列表循环追加失败时的回退）
    pub fn playlist_first_restart(&self) -> Option<SongInfo> {
        let first = if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.get_list().first().cloned()
        } else {
            None
        };
        if let Some(first) = first {
            self.sync_playlist_position(first.id);
            Some(first)
        } else {
            None
        }
    }

    pub fn set_song_url(&self, si: SongInfo) {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.set_song_url(si);
        }
    }

    pub fn save_playlist(&self) {
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.save_to_file_async();
        }
    }

    // 保存当前播放状态（包括播放进度）；程序退出时同步落盘确保不丢失
    pub fn save_current_state(&self) {
        // 先更新播放进度（如果 player 可用）
        if let Some(player) = self.imp().player.get() {
            if let Some(pos) = player.position() {
                self.set_play_position(pos.useconds());
            }
        }
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.save_to_file();
        }
    }

    pub fn set_play_position(&self, position: u64) {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            playlist.set_play_position(position);
        }
    }

    pub fn get_play_position(&self) -> u64 {
        if let Ok(playlist) = self.imp().playlist.lock() {
            playlist.get_play_position()
        } else {
            0
        }
    }

    pub fn get_next_song(&self) -> Option<SongInfo> {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            return playlist.get_next_song().map(|s| s.to_owned());
        }
        None
    }

    pub fn get_prev_song(&self) -> Option<SongInfo> {
        if let Ok(mut playlist) = self.imp().playlist.lock() {
            return playlist.prev_song().map(|s| s.to_owned());
        }
        None
    }

    pub fn get_current_song(&self) -> Option<SongInfo> {
        if let Ok(playlist) = self.imp().playlist.lock() {
            return playlist.current_song().map(|s| s.to_owned());
        }
        None
    }

    pub fn has_playlist(&self) -> bool {
        if let Ok(playlist) = self.imp().playlist.lock() {
            return !playlist.is_empty();
        }
        false
    }

    pub fn restore_playlist_ui(&self) -> bool {
        if let Some(song_info) = self.get_current_song() {
            self.imp().restored.set(true);
            self.init_play_info(song_info.clone());

            // 设置进度条范围和时长标签（使用保存的 duration，毫秒→微秒）
            if song_info.duration > 0 {
                let duration_usec = song_info.duration * 1000;
                self.imp().seek_scale.set_range(0.0, duration_usec as f64);
                let sec = duration_usec / 10u64.pow(6);
                let duration = format!("{:0>2}:{:0>2}", sec / 60, sec % 60);
                self.imp().duration_label.get().set_label(&duration);
                self.set_property("duration", sec);
            }

            let play_position = self.get_play_position();
            if play_position > 0 {
                // 直接更新UI，不调用 scale_seek_update（避免触发歌词更新、MPRIS通知等副作用）
                self.imp().seek_scale.set_value(play_position as f64);
                let sec = play_position / 10u64.pow(6);
                let duration = format!("{:0>2}:{:0>2}", sec / 60, sec % 60);
                self.imp().progress_time_label.get().set_label(&duration);

                // 保存待执行的seek位置（播放时再执行）
                self.imp().pending_seek_position.set(play_position);
            }

            return true;
        }
        false
    }

    // 尝试播放恢复的歌曲（URL已过期，需要重新获取）
    // 返回 true 表示已处理恢复情况，调用方应直接返回
    pub fn try_play_restored_song(&self) -> bool {
        let imp = self.imp();
        if imp.restored.replace(false) {
            if let Some(sender) = imp.sender.get() {
                if let Ok(playlist) = imp.playlist.lock() {
                    if let Some(song_info) = playlist.current_song() {
                        imp.play_button
                            .get()
                            .set_icon_name("media-playback-pause-symbolic");
                        if let Some(win) = self
                            .root()
                            .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                        {
                            win.set_playing_state(true);
                        }
                        sender
                            .send_blocking(Action::Play(song_info.to_owned()))
                            .unwrap();
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn switch_play(&self) {
        let imp = self.imp();

        // 从文件恢复的播放列表，URL已过期，需要重新获取
        if self.try_play_restored_song() {
            return;
        }

        let player = imp.player.get().unwrap();
        player.play();

        if let Some(mpris) = imp.mpris.get() {
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        if let Err(err) = mpris.set_playback_status(PlaybackStatus::Playing).await {
                            warn!("设置 MPRIS 播放状态失败: {err:?}");
                        }
                    }
                ),
            );
        }
    }

    pub fn switch_pause(&self) {
        let imp = self.imp();
        let player = imp.player.get().unwrap();
        player.pause();

        if let Some(mpris) = imp.mpris.get() {
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        if let Err(err) = mpris.set_playback_status(PlaybackStatus::Paused).await {
                            warn!("设置 MPRIS 播放状态失败: {err:?}");
                        }
                    }
                ),
            );
        }
    }

    pub fn switch_stop(&self) {
        let imp = self.imp();
        let player = imp.player.get().unwrap();
        imp.prefetched_song_id.set(0);
        imp.last_progress_sec.set(u64::MAX);
        imp.last_saved_minute.set(0);
        player.stop();

        if let Some(mpris) = imp.mpris.get() {
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        if let Err(err) = mpris.set_playback_status(PlaybackStatus::Stopped).await {
                            warn!("设置 MPRIS 播放状态失败: {err:?}");
                        }
                    }
                ),
            );
        }
    }

    // these set funcs will be called from mpris
    pub fn set_loops(&self, state: LoopsState) {
        if self.property::<LoopsState>("loops") != state {
            self.set_property("loops", state);
        }
    }

    pub fn set_shuffle(&self, shuffle: bool) {
        let imp = self.imp();
        match shuffle {
            true => self.set_loops(LoopsState::Shuffle),
            false => {
                if let Ok(status) = imp.mpris.get().unwrap().get_loop_status() {
                    self.set_loops(status);
                };
            }
        }
    }

    pub fn set_volume(&self, value: f64) {
        let value = value.clamp(0.0, 1.0);
        let old: f64 = self.property("volume");
        if (old - value).abs() > 1e-4 {
            self.imp().last_user_volume_change.set(Some(Instant::now()));
            self.set_property("volume", value);
            let player = self.imp().player.get().unwrap();
            player.set_volume(value);
            if self.imp().sender.get().is_none() {
                // if sender is not ready, just return
                return;
            }
            let debounce = self.imp().debounce.get().unwrap();
            let sender = self.imp().sender.get().unwrap().clone();
            debounce.debounce(1, move || {
                let _ = sender.send_blocking(Action::PersistVolume(value));
            });
        }
    }

    fn sync_volume_ui(&self, value: f64) {
        let imp = self.imp();
        let value = value.clamp(0.0, 1.0);
        let adj = imp.volume_adjustment.get();
        if (adj.value() - value).abs() > 1e-4 {
            imp.updating_volume_ui.set(true);
            adj.set_value(value);
            imp.updating_volume_ui.set(false);
        }

        let pct = (value * 100.0).round() as i32;
        let icon = volume_icon_name(value);
        let is_muted = value <= 0.001;

        let vol_btn = imp.volume_button.get();
        vol_btn.set_icon_name(icon);
        vol_btn.set_tooltip_text(Some(&gettext_f(
            "Volume {pct}%",
            &[("pct", &pct.to_string())],
        )));
        if is_muted {
            vol_btn.add_css_class("muted");
        } else {
            vol_btn.remove_css_class("muted");
        }

        let pct_lbl = imp.volume_percent_label.get();
        pct_lbl.set_label(&format!("{}%", pct));
        if is_muted {
            pct_lbl.add_css_class("muted");
        } else {
            pct_lbl.remove_css_class("muted");
        }

        let mute_btn = imp.volume_mute_button.get();
        mute_btn.set_icon_name(icon);
        if is_muted {
            mute_btn.add_css_class("muted");
        } else {
            mute_btn.remove_css_class("muted");
        }
    }

    pub fn persist_volume(&self, value: f64) {
        let settings = self.imp().settings.get().unwrap();
        settings.set_double("volume", value).unwrap();
    }

    pub fn setup_notify_connect(&self) {
        self.connect_notify(None, move |s, p| {
            s.property_changed(p.name(), p);
        });
    }

    fn property_changed(&self, name: &str, _: &ParamSpec) {
        let imp = self.imp();
        match name {
            "volume" => {
                let value = self.property::<f64>("volume").clamp(0.0, 1.0);
                self.sync_volume_ui(value);
                if let Some(mpris) = imp.mpris.get() {
                    crate::MAINCONTEXT.spawn_local_with_priority(
                        Priority::LOW,
                        clone!(
                            #[weak]
                            mpris,
                            async move {
                                if let Err(err) = mpris.set_volume(value).await {
                                    warn!("设置 MPRIS 音量失败: {err:?}");
                                }
                            }
                        ),
                    );
                }
            }
            "loops" => {
                let value = self.property::<LoopsState>("loops");
                self.sync_loops_state(value);
            }
            _ => (),
        }
    }

    fn sync_loops_state(&self, value: LoopsState) {
        let imp = self.imp();
        let icon_name = match value {
            LoopsState::Shuffle => "media-playlist-shuffle-symbolic",
            LoopsState::None => "media-playlist-consecutive-symbolic",
            LoopsState::Track => "media-playlist-repeat-song-symbolic",
            LoopsState::Playlist => "media-playlist-repeat-symbolic",
        };
        imp.repeat_image.set_icon_name(Some(icon_name));

        for (btn, state) in [
            (imp.none_button.get(), LoopsState::None),
            (imp.one_button.get(), LoopsState::Track),
            (imp.loop_button.get(), LoopsState::Playlist),
            (imp.shuffle_button.get(), LoopsState::Shuffle),
        ] {
            if state == value {
                btn.add_css_class("active");
            } else {
                btn.remove_css_class("active");
            }
        }

        if let Some(mpris) = imp.mpris.get() {
            crate::MAINCONTEXT.spawn_local_with_priority(
                Priority::LOW,
                clone!(
                    #[weak]
                    mpris,
                    async move {
                        if let Err(err) = mpris.set_loop_status(value).await {
                            warn!("设置 MPRIS 循环状态失败: {err:?}");
                        }
                    }
                ),
            );
        }

        if let Ok(mut playlist) = imp.playlist.lock() {
            playlist.set_loops(value);
        }

        self.settings()
            .set_string("repeat-variant", value.to_string().as_str())
            .unwrap();
        self.save_playlist();
    }
}

impl Default for PlayerControls {
    fn default() -> Self {
        Self::new()
    }
}

#[gtk::template_callbacks]
impl PlayerControls {
    #[template_callback]
    fn volume_cb(&self, adj: Adjustment) {
        if self.imp().updating_volume_ui.get() {
            return;
        }
        self.set_volume(adj.value());
    }

    #[template_callback]
    fn volume_mute_clicked_cb(&self) {
        self.toggle_mute();
    }

    #[template_callback]
    fn cover_clicked_cb(&self) {
        let sender = self.imp().sender.get().unwrap().clone();
        if let Some(songinfo) = self.get_current_song() {
            if songinfo.album_id != 0 {
                let songlist = SongList {
                    id: songinfo.album_id,
                    name: songinfo.album,
                    cover_img_url: songinfo.pic_url,
                    author: String::new(),
                    special_type: 0,
                };
                sender.send_blocking(Action::ToAlbumPage(songlist)).unwrap();
            } else {
                sender
                    .send_blocking(Action::AddToast(gettext("Album not found!")))
                    .unwrap();
            }
        }
    }

    #[template_callback]
    fn title_clicked_cb(&self) {
        if let Some(songinfo) = self.get_current_song() {
            let sender = self.imp().sender.get().unwrap().clone();
            let clipboard = self.clipboard();
            let share = gettext_f(
                "https://music.163.com/song?id={id}\nsong:{name}\nsinger:{singer}",
                &[
                    ("id", &songinfo.id.to_string()),
                    ("name", &songinfo.name),
                    ("singer", &songinfo.singer),
                ],
            );
            clipboard.set_text(&share);
            sender
                .send_blocking(Action::AddToast(gettext(
                    "Copied song information to the clipboard!",
                )))
                .unwrap();
        }
    }

    #[template_callback]
    fn artist_clicked_cb(&self) {
        if let Some(songinfo) = self.get_current_song() {
            if let Some(artist) = extract_primary_artist(&songinfo.singer) {
                let sender = self.imp().sender.get().unwrap().clone();
                sender
                    .send_blocking(Action::ToSingerByName(artist))
                    .unwrap();
            }
        }
    }
}

mod imp {

    use gst::glib::Propagation;

    use crate::utils::Debounce;

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/player-controls.ui")]
    pub struct PlayerControls {
        #[template_child]
        pub prev_button: TemplateChild<Button>,
        #[template_child]
        pub play_button: TemplateChild<Button>,
        #[template_child]
        pub next_button: TemplateChild<Button>,
        #[template_child]
        pub cover_image: TemplateChild<Image>,
        #[template_child]
        pub title_label: TemplateChild<Label>,
        #[template_child]
        pub artist_label: TemplateChild<Label>,
        #[template_child]
        pub quality_badge: TemplateChild<Label>,
        #[template_child]
        pub seek_scale: TemplateChild<Scale>,
        #[template_child]
        pub progress_time_label: TemplateChild<Label>,
        #[template_child]
        pub duration_label: TemplateChild<Label>,
        #[template_child]
        pub volume_button: TemplateChild<MenuButton>,
        #[template_child]
        pub volume_popover: TemplateChild<Popover>,
        #[template_child]
        pub volume_adjustment: TemplateChild<Adjustment>,
        #[template_child]
        pub volume_percent_label: TemplateChild<Label>,
        #[template_child]
        pub volume_mute_button: TemplateChild<Button>,

        #[template_child]
        pub repeat_menu_button: TemplateChild<MenuButton>,
        #[template_child]
        pub repeat_image: TemplateChild<Image>,
        #[template_child(id = "none")]
        pub none_button: TemplateChild<Button>,
        #[template_child(id = "one")]
        pub one_button: TemplateChild<Button>,
        #[template_child(id = "loop")]
        pub loop_button: TemplateChild<Button>,
        #[template_child(id = "shuffle")]
        pub shuffle_button: TemplateChild<Button>,
        #[template_child(id = "fm_trash_button")]
        pub fm_trash_button: TemplateChild<Button>,
        #[template_child(id = "moved_button")]
        pub moved_button: TemplateChild<Button>,
        #[template_child(id = "like_button")]
        pub like_button: TemplateChild<Button>,

        pub settings: OnceCell<Settings>,
        pub sender: OnceCell<Sender<Action>>,
        pub player: OnceCell<gstreamer_play::Play>,
        pub player_signal: OnceCell<gstreamer_play::PlaySignalAdapter>,
        pub playlist: Arc<Mutex<PlayList>>,
        pub mpris: OnceCell<Rc<MprisController>>,
        pub debounce: OnceCell<Debounce>,

        volume: Cell<f64>,
        loops: Cell<LoopsState>,
        music_rate: Cell<u32>,
        duration: Cell<u64>,

        like: Cell<bool>,

        // 播放条拖动结束时的值
        scale_value: Cell<f64>,

        // 是否从文件恢复播放列表（URL可能已过期），恢复后首次播放需重新获取URL
        pub restored: Cell<bool>,

        // 恢复时保存的播放位置（微秒），等播放开始后再执行 seek
        pub pending_seek_position: Cell<u64>,

        // 已提前预取 URL 的下一首歌曲 ID，避免重复请求
        pub prefetched_song_id: Cell<u64>,

        // 快捷键静音前记录的音量，用于再次按 Ctrl+M 恢复
        pub mute_restore_volume: Cell<f64>,

        // 防止程序同步音量滑块时触发重入回调与 GStreamer 回声抖动
        pub updating_volume_ui: Cell<bool>,
        pub last_user_volume_change: Cell<Option<Instant>>,

        // 避免每 500ms 重复刷新同一秒进度文本或同分钟重复保存播放列表
        pub last_progress_sec: Cell<u64>,
        pub last_saved_minute: Cell<u64>,

        // 听歌历史打卡状态追踪器（累计实际 Playing 时长，防止暂停/拖动虚增与重复上报）
        pub scrobble: RefCell<ScrobbleTracker>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayerControls {
        const NAME: &'static str = "PlayerControls";
        type Type = super::PlayerControls;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl PlayerControls {
        #[template_callback]
        fn prev_button_clicked_cb(&self) {
            let sender = self.sender.get().unwrap().clone();
            if let Ok(mut playlist) = self.playlist.lock() {
                if let Some(song_info) = playlist.prev_song() {
                    let song_info = song_info.to_owned();
                    sender
                        .send_blocking(Action::Play(song_info.to_owned()))
                        .unwrap();
                    return;
                }
            }
            sender
                .send_blocking(Action::AddToast(gettext("No more songs！")))
                .unwrap();
        }

        #[template_callback]
        fn play_button_clicked_cb(&self, button: Button) {
            let player = self.player.get().unwrap();
            if button
                .icon_name()
                .unwrap()
                .eq("media-playback-start-symbolic")
            {
                // 从文件恢复的播放列表，URL已过期，需要重新获取
                if self.obj().try_play_restored_song() {
                    return;
                }
                player.play();
                button.set_icon_name("media-playback-pause-symbolic");
                if let Some(win) = self
                    .obj()
                    .root()
                    .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                {
                    win.set_playing_state(true);
                }
                if let Some(mpris) = self.mpris.get() {
                    crate::MAINCONTEXT.spawn_local_with_priority(
                        Priority::LOW,
                        clone!(
                            #[weak]
                            mpris,
                            async move {
                                if let Err(err) =
                                    mpris.set_playback_status(PlaybackStatus::Playing).await
                                {
                                    warn!("设置 MPRIS 播放状态失败: {err:?}");
                                }
                            }
                        ),
                    );
                }
            } else {
                player.pause();
                button.set_icon_name("media-playback-start-symbolic");
                if let Some(win) = self
                    .obj()
                    .root()
                    .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
                {
                    win.set_playing_state(false);
                }
                if let Some(mpris) = self.mpris.get() {
                    crate::MAINCONTEXT.spawn_local_with_priority(
                        Priority::LOW,
                        clone!(
                            #[weak]
                            mpris,
                            async move {
                                if let Err(err) =
                                    mpris.set_playback_status(PlaybackStatus::Paused).await
                                {
                                    warn!("设置 MPRIS 播放状态失败: {err:?}");
                                }
                            }
                        ),
                    );
                }
            }
        }

        #[template_callback]
        fn next_button_clicked_cb(&self) {
            let sender = self.sender.get().unwrap().clone();
            let (loops, pos_before, len) = if let Ok(playlist) = self.playlist.lock() {
                (playlist.get_loops(), playlist.get_position(), playlist.len())
            } else {
                (LoopsState::None, 0, 0)
            };
            // 私人 FM 模式：播到队尾时自动拉取下一批私人 FM 推荐（单曲循环除外）
            if *PERSONAL_FM_ACTIVE.lock().unwrap()
                && loops != LoopsState::Track
                && (len == 0 || pos_before + 1 >= len)
            {
                sender.send_blocking(Action::PersonalFmExtend).unwrap();
                return;
            }
            // 心动模式 + 列表循环播到最后一首：不回绕，追加新的心动歌曲后继续播放
            if *HEARTBEAT_ACTIVE.lock().unwrap()
                && loops == LoopsState::Playlist
                && len > 0
                && pos_before + 1 == len
            {
                let si = {
                    if let Ok(playlist) = self.playlist.lock() {
                        playlist.current_song().map(|s| s.to_owned())
                    } else {
                        None
                    }
                };
                if let Some(si) = si {
                    sender
                        .send_blocking(Action::HeartbeatExtend(si, HeartbeatExtendMode::ListLoop))
                        .unwrap();
                    return;
                }
            }
            if let Ok(mut playlist) = self.playlist.lock() {
                if let Some(song_info) = playlist.next_song() {
                    let song_info = song_info.to_owned();
                    sender
                        .send_blocking(Action::Play(song_info.to_owned()))
                        .unwrap();
                    return;
                }
                if loops == LoopsState::None {
                    if let Some(si) = playlist.current_song().map(|s| s.to_owned()) {
                        // 不循环模式播完：追加心动歌曲并自动续播
                        sender
                            .send_blocking(Action::HeartbeatExtend(si, HeartbeatExtendMode::ListEnd))
                            .unwrap();
                        return;
                    }
                }
            }
            sender
                .send_blocking(Action::AddToast(gettext("No more songs！")))
                .unwrap();
        }

        #[template_callback]
        fn seek_scale_cb(&self, _: ScrollType, value: f64) -> Propagation {
            let sec = value as u64 / 10u64.pow(6);
            let duration = format!("{:0>2}:{:0>2}", sec / 60, sec % 60);
            self.progress_time_label.get().set_label(&duration);

            self.scale_value.set(value);

            Propagation::Proceed
        }

        #[template_callback]
        fn fm_trash_button_cb(&self) {
            let sender = self.sender.get().unwrap().clone();
            if let Ok(playlist) = self.playlist.lock() {
                if let Some(song_info) = playlist.current_song().cloned() {
                    sender.send_blocking(Action::FmTrash(song_info)).unwrap();
                }
            }
        }

        #[template_callback]
        fn moved_button_cb(&self) {
            let sender = self.sender.get().unwrap().clone();
            if let Ok(playlist) = self.playlist.lock() {
                if let Some(song_info) = playlist.current_song() {
                    sender
                        .send_blocking(Action::Moved(song_info.clone()))
                        .unwrap();
                    return;
                }
            }
            sender
                .send_blocking(Action::AddToast(gettext("Intelligent mode failure！")))
                .unwrap();
        }

        #[template_callback]
        fn like_button_cb(&self) {
            let sender = self.sender.get().unwrap().clone();
            if let Ok(playlist) = self.playlist.lock() {
                if let Some(song_info) = playlist.current_song() {
                    sender
                        .send_blocking(Action::LikeSong(song_info.id, !self.like.get(), None))
                        .unwrap();
                    return;
                }
            }
            sender
                .send_blocking(Action::AddToast(gettext("Collection failure！")))
                .unwrap();
        }

        #[template_callback]
        fn repeat_none_cb(&self) {
            self.obj().set_loops(LoopsState::None);
            self.repeat_menu_button.popdown();
        }

        #[template_callback]
        fn repeat_one_cb(&self) {
            self.obj().set_loops(LoopsState::Track);
            self.repeat_menu_button.popdown();
        }

        #[template_callback]
        fn repeat_loop_cb(&self) {
            self.obj().set_loops(LoopsState::Playlist);
            self.repeat_menu_button.popdown();
        }

        #[template_callback]
        fn repeat_shuffle_cb(&self) {
            self.obj().set_loops(LoopsState::Shuffle);
            self.repeat_menu_button.popdown();
        }

        #[template_callback]
        pub(super) fn playlist_lyrics_cb(&self) {
            if let Ok(playlist) = self.playlist.lock() {
                let current_song = playlist
                    .current_song()
                    .unwrap_or(&crate::utils::empty_song_info())
                    .to_owned();
                let sender = self.sender.get().unwrap().clone();
                sender
                    .send_blocking(Action::ToPlayListLyricsPage(
                        playlist.get_list(),
                        current_song,
                    ))
                    .unwrap();
            }
        }

        #[template_callback]
        fn mini_player_cb(&self) {
            if let Some(win) = self
                .obj()
                .root()
                .and_downcast::<crate::window::NeteaseCloudMusicGtk4Window>()
            {
                win.enter_mini_player();
            }
        }
    }

    impl ObjectImpl for PlayerControls {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();
            // 尝试从文件加载保存的播放列表（若无文件则创建空列表）
            *self.playlist.lock().unwrap() = PlayList::load_from_file();

            obj.setup_player();
            obj.setup_settings();
            obj.setup_volume_controls();

            obj.setup_notify_connect();

            obj.setup_debounce();

            obj.load_settings();
            obj.bind_shortcut();

            load_css();
            // 恢复心动模式按钮状态
            obj.set_heartbeat_active(*HEARTBEAT_ACTIVE.lock().unwrap());

            obj.bind_property("like", &self.like_button.get(), "icon_name")
                .transform_to(|_, v: bool| {
                    Some(
                        (if v {
                            "heart-filled-symbolic"
                        } else {
                            "heart-outline-symbolic"
                        })
                        .to_string(),
                    )
                })
                .build();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(|| {
                vec![
                    ParamSpecDouble::builder("volume").build(),
                    ParamSpecEnum::builder::<LoopsState>("loops").build(),
                    ParamSpecUInt::builder("music-rate").build(),
                    ParamSpecUInt64::builder("duration").build(),
                    ParamSpecBoolean::builder("like").readwrite().build(),
                    ParamSpecDouble::builder("scale-value").readwrite().build(),
                ]
            });
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, value: &Value, pspec: &ParamSpec) {
            match pspec.name() {
                "volume" => {
                    let input_number = value.get().expect("The value needs to be of type `f64`.");
                    self.volume.replace(input_number);
                }
                "loops" => {
                    let val = value.get().unwrap();
                    self.loops.replace(val);
                }
                "music-rate" => {
                    let val = value.get().unwrap();
                    self.music_rate.replace(val);
                }
                "duration" => {
                    let val = value.get().unwrap();
                    self.duration.replace(val);
                }
                "like" => {
                    let like: bool = value.get().expect("The value needs to be of type `bool`.");
                    self.like.replace(like);
                    let btn = self.like_button.get();
                    if like {
                        btn.add_css_class("liked");
                    } else {
                        btn.remove_css_class("liked");
                    }
                }
                "scale-value" => {
                    let scale_value = value.get().expect("The value needs to be of type `f64`.");
                    self.scale_value.replace(scale_value);
                }
                n => unimplemented!("{}", n),
            }
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            match pspec.name() {
                "volume" => self.volume.get().to_value(),
                "loops" => self.loops.get().to_value(),
                "music-rate" => self.music_rate.get().to_value(),
                "duration" => self.duration.get().to_value(),
                "like" => self.like.get().to_value(),
                "scale-value" => self.scale_value.get().to_value(),
                n => unimplemented!("{}", n),
            }
        }

        fn dispose(&self) {
            let obj = self.obj();
            obj.settings()
                .set_double("volume", obj.property("volume"))
                .unwrap();
            // 程序退出时保存当前播放状态（包括播放进度）
            obj.save_current_state();
        }
    }
    impl WidgetImpl for PlayerControls {}
    impl BoxImpl for PlayerControls {}
}

fn volume_icon_name(value: f64) -> &'static str {
    if value <= 0.001 {
        "audio-volume-muted-symbolic"
    } else if value < 0.34 {
        "audio-volume-low-symbolic"
    } else if value < 0.67 {
        "audio-volume-medium-symbolic"
    } else {
        "audio-volume-high-symbolic"
    }
}

fn scroll_volume_delta(dy: f64) -> f64 {
    if !dy.is_finite() || dy == 0.0 {
        return 0.0;
    }
    if dy.abs() > 2.0 {
        (-dy / 240.0).clamp(-0.08, 0.08)
    } else {
        (-dy * 0.02).clamp(-0.08, 0.08)
    }
}

fn extract_primary_artist(singer: &str) -> Option<String> {
    singer
        .split(['/', '、', ','])
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(str::to_string)
}

fn quality_badge_meta(quality: SongQuality) -> (&'static str, &'static str, Option<&'static str>) {
    match quality {
        SongQuality::Standard => ("128k", "Standard (标准)", None),
        SongQuality::Higher => ("192k", "Higher (较高)", None),
        SongQuality::Extreme => ("HQ", "Extreme (极高)", None),
        SongQuality::Lossless => ("SQ", "Lossless SQ (无损)", Some("quality-hifi")),
        SongQuality::HiRes => ("Hi-Res", "Hi-Res HR (高解析)", Some("quality-hifi")),
        SongQuality::Surround => ("SA", "Surround SA (高清臻音)", Some("quality-master")),
        SongQuality::AudioVivid => ("Vivid", "Audio Vivid (臻音全景声)", Some("quality-master")),
        SongQuality::Master => ("Master", "Master (超清母带)", Some("quality-master")),
    }
}

fn load_css() {
    // Load the CSS file and add it to the provider
    let provider = CssProvider::new();
    provider.load_from_resource("/com/gitee/gmg137/NeteaseCloudMusicGtk4/themes/heartbeat.css");

    // Add the provider to the default screen
    style_context_add_provider_for_display(
        &gdk::Display::default().expect("Could not connect to a display."),
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrobbleRecord {
    pub song_id: u64,
    pub source_id: u64,
    pub played_secs: u64,
}

#[derive(Debug, Default)]
pub struct ScrobbleTracker {
    song_id: u64,
    source_id: u64,
    duration_secs: u64,
    accumulated_ms: u64,
    playing_since: Option<Instant>,
    start_reported: bool,
    reported: bool,
}

impl ScrobbleTracker {
    pub fn start_track(
        &mut self,
        song_id: u64,
        source_id: u64,
        duration_secs: u64,
        now: Instant,
    ) -> Option<ScrobbleRecord> {
        let prev = self.take_report_if_eligible(false, now);
        self.song_id = song_id;
        self.source_id = source_id;
        self.duration_secs = duration_secs;
        self.accumulated_ms = 0;
        self.playing_since = None;
        self.start_reported = false;
        self.reported = false;
        prev
    }

    pub fn take_start_report_if_eligible(&mut self, now: Instant) -> Option<(u64, u64)> {
        if self.song_id == 0 || self.start_reported {
            return None;
        }
        let active_ms = self
            .playing_since
            .map(|since| now.saturating_duration_since(since).as_millis() as u64)
            .unwrap_or(0);
        if self.accumulated_ms.saturating_add(active_ms) < 3_000 {
            return None;
        }
        self.start_reported = true;
        Some((self.song_id, self.source_id))
    }

    pub fn on_state_changed(&mut self, is_playing: bool, now: Instant) {
        if is_playing {
            if self.playing_since.is_none() && self.song_id != 0 {
                self.playing_since = Some(now);
            }
        } else if let Some(since) = self.playing_since.take() {
            self.accumulated_ms = self
                .accumulated_ms
                .saturating_add(now.saturating_duration_since(since).as_millis() as u64);
        }
    }

    pub fn on_duration_updated(&mut self, duration_secs: u64) {
        if duration_secs > 0 {
            self.duration_secs = duration_secs;
        }
    }

    pub fn take_report_if_eligible(
        &mut self,
        is_eos: bool,
        now: Instant,
    ) -> Option<ScrobbleRecord> {
        if self.song_id == 0 || self.reported {
            return None;
        }
        if let Some(since) = self.playing_since.take() {
            self.accumulated_ms = self
                .accumulated_ms
                .saturating_add(now.saturating_duration_since(since).as_millis() as u64);
        }
        let played_secs = self.accumulated_ms / 1000;
        let eligible = if is_eos {
            played_secs >= 5
        } else {
            let half_threshold = if self.duration_secs > 0 {
                (self.duration_secs / 2).max(10)
            } else {
                30
            };
            played_secs >= 30 || played_secs >= half_threshold
        };
        if !eligible {
            return None;
        }
        self.reported = true;
        let clamped_secs = if self.duration_secs > 0 {
            played_secs.clamp(1, self.duration_secs)
        } else {
            played_secs.max(1)
        };
        Some(ScrobbleRecord {
            song_id: self.song_id,
            source_id: self.source_id,
            played_secs: clamped_secs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ScrobbleRecord, ScrobbleTracker, extract_primary_artist, scroll_volume_delta,
        volume_icon_name,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn test_volume_helpers() {
        assert_eq!(volume_icon_name(0.0), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon_name(0.0005), "audio-volume-muted-symbolic");
        assert_eq!(volume_icon_name(0.15), "audio-volume-low-symbolic");
        assert_eq!(volume_icon_name(0.5), "audio-volume-medium-symbolic");
        assert_eq!(volume_icon_name(0.85), "audio-volume-high-symbolic");

        // 向上滚轮增大音量，向下滚轮减小音量；触控板小幅度增量无极微调
        assert!((scroll_volume_delta(-1.0) - 0.02).abs() < 1e-6);
        assert!((scroll_volume_delta(1.0) + 0.02).abs() < 1e-6);
        assert!((scroll_volume_delta(-0.1) - 0.002).abs() < 1e-6);
        assert!((scroll_volume_delta(-12.0) - 0.05).abs() < 1e-6);
        assert_eq!(scroll_volume_delta(0.0), 0.0);
    }

    #[test]
    fn test_extract_primary_artist() {
        assert_eq!(extract_primary_artist("周杰伦"), Some("周杰伦".to_string()));
        assert_eq!(
            extract_primary_artist("周杰伦 / 费玉清"),
            Some("周杰伦".to_string())
        );
        assert_eq!(
            extract_primary_artist("Taylor Swift/Ed Sheeran"),
            Some("Taylor Swift".to_string())
        );
        assert_eq!(extract_primary_artist("   "), None);
    }

    #[test]
    fn test_scrobble_tracker_thresholds_and_pause() {
        let t0 = Instant::now();
        let mut tracker = ScrobbleTracker::default();
        assert_eq!(tracker.start_track(100, 10, 200, t0), None);
        tracker.on_state_changed(true, t0);
        // 播放不足 3 秒不上报 startplay，满 3 秒只上报一次
        assert_eq!(
            tracker.take_start_report_if_eligible(t0 + Duration::from_secs(2)),
            None
        );
        assert_eq!(
            tracker.take_start_report_if_eligible(t0 + Duration::from_secs(3)),
            Some((100, 10))
        );
        assert_eq!(
            tracker.take_start_report_if_eligible(t0 + Duration::from_secs(5)),
            None
        );
        // 播放 12 秒后暂停 60 秒再切歌：实际收听仅 12 秒，不达 30 秒也不达一半(100s)，不上报
        tracker.on_state_changed(false, t0 + Duration::from_secs(12));
        assert_eq!(
            tracker.start_track(200, 20, 40, t0 + Duration::from_secs(72)),
            None
        );

        // 第二首 40 秒，切歌后 startplay 标志重置，实际听 22 秒（超过一半 20s）后切歌 -> 应上报
        let t1 = t0 + Duration::from_secs(72);
        tracker.on_state_changed(true, t1);
        assert_eq!(
            tracker.take_start_report_if_eligible(t1 + Duration::from_secs(4)),
            Some((200, 20))
        );
        let rec = tracker.start_track(300, 30, 180, t1 + Duration::from_secs(22));
        assert_eq!(
            rec,
            Some(ScrobbleRecord {
                song_id: 200,
                source_id: 20,
                played_secs: 22,
            })
        );

        // 第三首自然播完且只上报一次（重复调用返回 None）
        let t2 = t1 + Duration::from_secs(22);
        tracker.on_state_changed(true, t2);
        let eos_rec = tracker.take_report_if_eligible(true, t2 + Duration::from_secs(180));
        assert_eq!(
            eos_rec,
            Some(ScrobbleRecord {
                song_id: 300,
                source_id: 30,
                played_secs: 180,
            })
        );
        assert_eq!(
            tracker.take_report_if_eligible(true, t2 + Duration::from_secs(185)),
            None
        );
    }
}
