use gettextrs::gettext;
use glib::{SourceId, timeout_add_seconds};
use gtk::{Label, gdk, gdk_pixbuf, glib, prelude::*};
use ncm_api::{SongCopyright, SongInfo, SongQualityState};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

/// Like `gettext`, but replaces named variables with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
/// 使用 xtr 生成 pot 文件时需添加参数: xtr -k gettext_f -k gettext -o NAME.pot src/main.rs
pub fn gettext_f(msgid: &str, args: &[(&str, &str)]) -> String {
    let s = gettext(msgid);
    freplace(s, args)
}

/// Replace variables in the given string with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
pub fn freplace(s: String, args: &[(&str, &str)]) -> String {
    let mut s = s;

    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }

    s
}

#[derive(Debug)]
pub struct Debounce {
    timer_id: Arc<Mutex<Option<SourceId>>>,
}

impl Debounce {
    pub fn new() -> Self {
        Self {
            timer_id: Arc::new(Mutex::new(None)),
        }
    }
    pub fn debounce<F>(&self, delay: u32, callback: F)
    where
        F: Fn() + 'static + Send,
    {
        let timer_id_clone = self.timer_id.clone();

        if let Some(source_id) = timer_id_clone.lock().unwrap().take() {
            source_id.remove();
        }

        let timer_id_closure = timer_id_clone.clone();
        let new_timer_id = timeout_add_seconds(delay, move || {
            callback();
            timer_id_closure.lock().unwrap().take();
            glib::ControlFlow::Break
        });

        let mut guard = timer_id_clone.lock().unwrap();
        *guard = Some(new_timer_id);
    }
}

impl Default for Debounce {
    fn default() -> Self {
        Self::new()
    }
}

pub fn empty_song_info() -> SongInfo {
    SongInfo {
        id: 0,
        name: String::new(),
        singer: String::new(),
        album: String::new(),
        album_id: 0,
        pic_url: String::new(),
        duration: 0,
        song_url: String::new(),
        quality: SongQualityState::default(),
        copyright: SongCopyright::Unknown,
    }
}

/// 仅当 `Label` 文本被省略号截断时，悬停才显示完整文本。
///
/// 用于列表行或页面顶部标题等可能被 `ellipsize` 截断的标签。
pub fn setup_ellipsis_tooltip(label: &Label) {
    label.set_has_tooltip(true);
    label.connect_query_tooltip(|label, _x, _y, _kb, tooltip| {
        if label.layout().is_ellipsized() {
            tooltip.set_text(Some(label.label().as_str()));
            true
        } else {
            false
        }
    });
}

/// 将封面图快速缩小并做 3 遍可分离盒式模糊，生成丝滑柔和的氛围光晕背景纹理。
pub fn make_blurred_ambient_texture(path: &Path) -> Option<gdk::Texture> {
    let pixbuf = gdk_pixbuf::Pixbuf::from_file_at_scale(path, 48, 48, false).ok()?;
    let w = pixbuf.width() as usize;
    let h = pixbuf.height() as usize;
    let ch = pixbuf.n_channels() as usize;
    let stride = pixbuf.rowstride() as usize;
    if w == 0 || h == 0 || (ch != 3 && ch != 4) {
        return None;
    }
    let src_bytes = pixbuf.read_pixel_bytes();
    let src = src_bytes.as_ref();
    let mut cur = vec![0u8; w * h * ch];
    for y in 0..h {
        let row_start = y * stride;
        let dst_start = y * w * ch;
        cur[dst_start..dst_start + w * ch].copy_from_slice(&src[row_start..row_start + w * ch]);
    }
    let mut tmp = vec![0u8; cur.len()];

    const R: isize = 3;
    for _ in 0..3 {
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                let mut cnt = 0u32;
                for dx in -R..=R {
                    let nx = (x as isize + dx).clamp(0, w as isize - 1) as usize;
                    let idx = (y * w + nx) * ch;
                    for c in 0..ch {
                        acc[c] += cur[idx + c] as u32;
                    }
                    cnt += 1;
                }
                let out = (y * w + x) * ch;
                for c in 0..ch {
                    tmp[out + c] = (acc[c] / cnt) as u8;
                }
            }
        }
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                let mut cnt = 0u32;
                for dy in -R..=R {
                    let ny = (y as isize + dy).clamp(0, h as isize - 1) as usize;
                    let idx = (ny * w + x) * ch;
                    for c in 0..ch {
                        acc[c] += tmp[idx + c] as u32;
                    }
                    cnt += 1;
                }
                let out = (y * w + x) * ch;
                for c in 0..ch {
                    cur[out + c] = (acc[c] / cnt) as u8;
                }
            }
        }
    }

    let blurred = gdk_pixbuf::Pixbuf::from_bytes(
        &glib::Bytes::from_owned(cur),
        gdk_pixbuf::Colorspace::Rgb,
        pixbuf.has_alpha(),
        8,
        w as i32,
        h as i32,
        (w * ch) as i32,
    );
    Some(gdk::Texture::for_pixbuf(&blurred))
}
