//
// playlist_lyrics.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//
use adw::subclass::prelude::BinImpl;
use async_channel::Sender;
use glib::{closure_local, ParamSpec, Value};
use gtk::{glib, prelude::*, subclass::prelude::*, CompositeTemplate, *};
use ncm_api::SongInfo;
use once_cell::sync::Lazy;
use once_cell::sync::OnceCell;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{
    application::Action,
    gui::{songlist_row::SonglistRow, songlist_view::SongListView},
};

glib::wrapper! {
    pub struct PlayListLyricsPage(ObjectSubclass<imp::PlayListLyricsPage>)
        @extends adw::Bin, Widget, Paned,
        @implements Accessible, Orientable, ConstraintTarget,Buildable;
}

impl PlayListLyricsPage {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_sender(&self, sender_: Sender<Action>) {
        let sender = sender_.clone();
        self.imp().sender.set(sender).unwrap();

        let sender = sender_;
        self.imp()
            .songs_list
            .get()
            .connect_row_activated(closure_local!(move |_: SongListView, row: SonglistRow| {
                if let Some(si) = row.get_song_info() {
                    sender.send_blocking(Action::UpdateLyrics(si, 0)).unwrap();
                }
            }));
    }

    pub fn init_page(&self, sis: &[SongInfo], si: SongInfo, likes: &[bool]) {
        let imp = self.imp();
        // 删除旧内容
        let songs_list = imp.songs_list.get();
        songs_list.clear_list();
        self.update_playlist(sis, si, likes);
    }

    pub fn loaded_song_id(&self) -> u64 {
        self.imp().loaded_song_id.get()
    }

    pub fn set_loaded_song_id(&self, id: u64) {
        self.imp().loaded_song_id.set(id);
    }

    fn setup_scroll_controller(&self) {
        let scroll_win = self.imp().scroll_lyrics_win.get();
        let scrolled = self.imp().scrolled.clone();

        let scroll_controller = EventControllerScroll::new(EventControllerScrollFlags::VERTICAL);
        scroll_controller.connect_scroll(move |_, _, _| {
            {
                let mut val = scrolled.lock().unwrap();
                *val += 1;
            }
            let scrolled = scrolled.clone();
            glib::timeout_add_seconds(3, move || {
                let mut val = scrolled.lock().unwrap();
                *val -= 1;
                glib::ControlFlow::Break
            });
            glib::Propagation::Proceed
        });
        scroll_win.add_controller(scroll_controller);
    }

    pub fn update_playlist(&self, sis: &[SongInfo], _current_song: SongInfo, likes: &[bool]) {
        let imp = self.imp();
        imp.playlist.replace(Clone::clone(&sis).to_vec());
        let sender = imp.sender.get().unwrap();
        let songs_list = imp.songs_list.get();
        songs_list.set_sender(sender.clone());
        songs_list.init_new_list(sis, likes);
    }

    // 在页面挂载到窗口后调用：订阅 current-song-changed / song-like-changed 并定位到当前曲目。
    pub fn bind_current_song(&self, window: &crate::window::NeteaseCloudMusicGtk4Window) {
        let imp = self.imp();
        if !imp.subscribed.get() {
            imp.subscribed.set(true);
            let songs_list = imp.songs_list.get().downgrade();
            window.connect_local("current-song-changed", false, move |args| {
                let id = args[1].get::<u64>().unwrap_or(0);
                if let Some(songs_list) = songs_list.upgrade() {
                    songs_list.update_playing_song(id);
                }
                None
            });
            let songs_list = imp.songs_list.get().downgrade();
            window.connect_local("song-like-changed", false, move |args| {
                let id = args[1].get::<u64>().unwrap_or(0);
                let liked = args[2].get::<bool>().unwrap_or(false);
                if let Some(songs_list) = songs_list.upgrade() {
                    songs_list.update_song_like(id, liked);
                }
                None
            });
        }
        let current_id = window.current_song_id();
        imp.songs_list.get().update_playing_song(current_id);
        imp.songs_list.get().scroll_to_song(current_id);
    }

    pub fn update_lyrics_text(&self, text: &str) {
        let imp = self.imp();
        imp.last_highlight.set(None);
        imp.current_lyrics.write().unwrap().clear();
        let buffer = imp.buffer.get();
        buffer.set_text(text);
    }

    pub fn update_lyrics(&self, lyrics: Vec<(u64, String)>) {
        let imp = self.imp();
        imp.last_highlight.set(None);
        let buffer = imp.buffer.get();
        buffer.set_text(
            &lyrics
                .iter()
                .map(|(_, x)| x.as_str())
                .collect::<String>(),
        );
        let mut current_lyrics = imp.current_lyrics.write().unwrap();
        *current_lyrics = lyrics;
    }

    pub fn update_lyrics_highlight(&self, time: u64) {
        let imp = self.imp();
        let playing_indexes = {
            let lyrics = imp.current_lyrics.read().unwrap();
            get_playing_indexes(&lyrics, time)
        };
        let Some((start, end)) = playing_indexes else {
            return;
        };
        // 高亮行未变化时直接跳过，避免每 500ms 重刷整个 TextBuffer 和创建 TextMark
        if imp.last_highlight.get() == Some((start, end)) {
            return;
        }
        imp.last_highlight.set(Some((start, end)));

        let center_mark = self.set_lyrics_highlight(start as i32, end as i32);

        if let Some(mark) = center_mark {
            if *(imp.scrolled.lock().unwrap()) == 0 {
                imp.lyrics_text_view
                    .get()
                    .scroll_to_mark(&mark, 0.0, true, 0.0, 0.5);
            }
        }
    }

    fn set_lyrics_highlight(&self, line_start: i32, line_end: i32) -> Option<TextMark> {
        let highlight_text_tag = self.imp().highlight_text_tag.get();
        let uttered_text_tag = self.imp().uttered_text_tag.get();
        let buffer = self.imp().buffer.get();

        let mut mark_to_return = None;
        buffer.remove_tag(
            &highlight_text_tag,
            &buffer.start_iter(),
            &buffer.end_iter(),
        );
        buffer.remove_tag(
            &uttered_text_tag,
            &buffer.start_iter(),
            &buffer.end_iter(),
        );
        // gtk doesn't seem to be happy to apply tags to a multi-line TextIter region after an immediate `remove_tag``, so we apply tags line by line
        for i in 0..line_start {
            let Some(start) = buffer.iter_at_line(i) else {
                continue;
            };
            let mut end = start;
            if !start.ends_line() {
                end.forward_to_line_end();
            }
            buffer.apply_tag(&uttered_text_tag, &start, &end);
        }
        for i in line_start..=line_end {
            let Some(start) = buffer.iter_at_line(i) else {
                continue;
            };
            if mark_to_return.is_none() {
                // 复用同一个命名 TextMark，避免每次高亮新建匿名 mark 造成内存泄露
                let mark = if let Some(existing) = buffer.mark("current-lyric") {
                    buffer.move_mark(&existing, &start);
                    existing
                } else {
                    buffer.create_mark(Some("current-lyric"), &start, true)
                };
                mark_to_return = Some(mark);
            }
            let mut end = start;
            if !start.ends_line() {
                end.forward_to_line_end();
            }
            buffer.apply_tag(&highlight_text_tag, &start, &end);
        }

        mark_to_return
    }

}

impl Default for PlayListLyricsPage {
    fn default() -> Self {
        Self::new()
    }
}

mod imp {

    use std::sync::{Arc, Mutex, RwLock};

    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/gitee/gmg137/NeteaseCloudMusicGtk4/gtk/playlist-lyrics-page.ui")]
    pub struct PlayListLyricsPage {
        #[template_child]
        pub songs_list: TemplateChild<SongListView>,
        #[template_child]
        pub scroll_lyrics_win: TemplateChild<ScrolledWindow>,
        #[template_child]
        pub lyrics_text_view: TemplateChild<TextView>,
        #[template_child]
        pub buffer: TemplateChild<TextBuffer>,
        #[template_child]
        pub highlight_text_tag: TemplateChild<TextTag>,
        #[template_child]
        pub uttered_text_tag: TemplateChild<TextTag>,
        pub(crate) scrolled: Arc<Mutex<usize>>,
        pub playlist: Rc<RefCell<Vec<SongInfo>>>,
        pub sender: OnceCell<Sender<Action>>,
        pub current_lyrics: Arc<RwLock<Vec<(u64, String)>>>,
        pub subscribed: Cell<bool>,
        pub last_highlight: Cell<Option<(usize, usize)>>,
        pub loaded_song_id: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PlayListLyricsPage {
        const NAME: &'static str = "PlayListLyricsPage";
        type Type = super::PlayListLyricsPage;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PlayListLyricsPage {
        fn constructed(&self) {
            let obj = self.obj();
            self.parent_constructed();
            // 仅在构造时注册一次滚动控制器，避免每次打开页面重复叠加
            obj.setup_scroll_controller();
        }

        fn properties() -> &'static [ParamSpec] {
            static PROPERTIES: Lazy<Vec<ParamSpec>> = Lazy::new(std::vec::Vec::new);
            PROPERTIES.as_ref()
        }

        fn set_property(&self, _id: usize, _value: &Value, pspec: &ParamSpec) {
            pspec.name();
            unimplemented!()
        }

        fn property(&self, _id: usize, pspec: &ParamSpec) -> Value {
            pspec.name();
            unimplemented!()
        }
    }
    impl WidgetImpl for PlayListLyricsPage {}
    impl BinImpl for PlayListLyricsPage {}
}

fn get_playing_indexes(lyrics: &[(u64, String)], time: u64) -> Option<(usize, usize)> {
    if lyrics.is_empty() {
        return None;
    }
    let len = lyrics.len();
    let mut idx = None;
    for (i, (ts, _)) in lyrics.iter().enumerate() {
        if time >= *ts {
            idx = Some(i);
        } else {
            break;
        }
    }
    let end = idx?;
    let target_ts = lyrics[end].0;
    let mut start = end;
    while start > 0 && lyrics[start - 1].0 == target_ts {
        start -= 1;
    }
    // 防御边界（正常情况下 start <= end < len）
    if end < len {
        Some((start, end))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::get_playing_indexes;

    #[test]
    fn test_get_playing_indexes_with_and_without_translation() {
        let lyrics = vec![
            (1_000, "line1\n".to_string()),
            (3_000, "line2\n".to_string()),
            (3_000, "line2-trans\n".to_string()),
            (6_000, "line3\n".to_string()),
        ];
        assert_eq!(get_playing_indexes(&lyrics, 500), None);
        assert_eq!(get_playing_indexes(&lyrics, 1_500), Some((0, 0)));
        assert_eq!(get_playing_indexes(&lyrics, 3_500), Some((1, 2)));
        assert_eq!(get_playing_indexes(&lyrics, 9_999), Some((3, 3)));
        assert_eq!(get_playing_indexes(&[], 1_000), None);
    }
}
