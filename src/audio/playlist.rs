//
// playlist.rs
// Copyright (C) 2022 gmg137 <gmg137 AT live.com>
// Distributed under terms of the GPL-3.0-or-later license.
//

use gtk::glib;
use log::*;
use mpris_server::LoopStatus;
use ncm_api::SongInfo;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::{OnceLock, mpsc};

use crate::path::CONFIG;

// 播放列表持久化数据
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct PlayListData {
    // 原始歌曲列表
    pub list: Vec<SongInfo>,
    // 随机播放顺序
    pub shuffle: Vec<SongInfo>,
    // 循环模式字符串（none/one/loop/shuffle）
    pub loops: String,
    // 播放状态（true=正在播放）
    pub play_state: bool,
    // 当前歌曲在列表中的索引
    pub position: usize,
    // 播放进度（微秒）
    pub play_position: u64,
    // 当前播放歌曲 ID，用于加载时精确定位
    pub current_song_id: u64,
}

impl Default for PlayListData {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            shuffle: Vec::new(),
            loops: "none".to_string(),
            play_state: false,
            position: 0,
            play_position: 0,
            current_song_id: 0,
        }
    }
}

// 播放列表保存文件路径
fn playlist_file_path() -> PathBuf {
    CONFIG.join("playlist.json")
}

// 原子写入文件，防止写入过程中崩溃导致数据损坏
fn atomic_write(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let tmp_path = path.with_extension("json.tmp");
    fs::write(&tmp_path, data)?;
    fs::rename(&tmp_path, path)?;
    Ok(())
}

fn write_playlist_snapshot(data: &PlayListData) {
    match serde_json::to_vec(data) {
        Ok(bytes) => {
            if let Err(e) = atomic_write(&playlist_file_path(), &bytes) {
                warn!("保存播放列表失败: {e:?}");
            }
        }
        Err(e) => {
            warn!("序列化播放列表数据失败: {e:?}");
        }
    }
}

fn async_playlist_writer() -> &'static mpsc::Sender<PlayListData> {
    static WRITER: OnceLock<mpsc::Sender<PlayListData>> = OnceLock::new();
    WRITER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<PlayListData>();
        let _ = std::thread::Builder::new()
            .name("ncm-playlist-save".to_string())
            .spawn(move || {
                while let Ok(mut latest) = rx.recv() {
                    // 合并短时间内的连续保存请求，仅落盘最新一份快照
                    while let Ok(newer) = rx.try_recv() {
                        latest = newer;
                    }
                    write_playlist_snapshot(&latest);
                }
            });
        tx
    })
}

#[derive(Debug)]
pub struct PlayList {
    // 播放列表
    list: Vec<SongInfo>,
    // 随机播放列表
    shuffle: Vec<SongInfo>,
    // 循环状态
    loops: LoopsState,
    // 播放状态
    play_state: bool,
    // 当前播放位置
    position: usize,
    // 当前播放进度（微秒）
    play_position: u64,
}

impl Default for PlayList {
    fn default() -> Self {
        Self::new()
    }
}

impl PlayList {
    pub fn new() -> Self {
        PlayList {
            list: Vec::new(),
            shuffle: Vec::new(),
            loops: LoopsState::None,
            play_state: false,
            position: 0,
            play_position: 0,
        }
    }

    // 从文件加载播放列表
    pub fn load_from_file() -> Self {
        let path = playlist_file_path();
        if !path.exists() {
            return Self::new();
        }
        match fs::read_to_string(&path) {
            Ok(json) => match serde_json::from_str::<PlayListData>(&json) {
                Ok(mut data) => {
                    // 清除保存的URL（会在播放时重新获取）
                    for song in &mut data.list {
                        song.song_url.clear();
                    }
                    for song in &mut data.shuffle {
                        song.song_url.clear();
                    }
                    let loops = LoopsState::from_str(&data.loops);
                    let mut shuffle = if loops == LoopsState::Shuffle {
                        data.shuffle
                    } else {
                        Vec::new()
                    };
                    // 校验 shuffle 与 list 集合一致性，不一致则以 list 为基准重建，避免残留损坏数据
                    if loops == LoopsState::Shuffle && !data.list.is_empty() {
                        let same_set = shuffle.len() == data.list.len()
                            && shuffle
                                .iter()
                                .all(|s| data.list.iter().any(|l| l.id == s.id));
                        if !same_set {
                            let mut list = data.list.clone();
                            fastrand::shuffle(&mut list);
                            shuffle = list;
                        }
                    }
                    // 约束 position 在有效范围内
                    let max_pos = if loops == LoopsState::Shuffle {
                        shuffle.len().saturating_sub(1)
                    } else {
                        data.list.len().saturating_sub(1)
                    };
                    let position = data.position.min(max_pos);
                    let mut playlist = PlayList {
                        list: data.list,
                        shuffle,
                        loops,
                        play_state: data.play_state,
                        position,
                        play_position: data.play_position,
                    };
                    if data.current_song_id > 0 {
                        playlist.sync_position_with_song_id(data.current_song_id);
                    }
                    playlist
                }
                Err(e) => {
                    warn!("解析播放列表数据失败: {e:?}");
                    Self::new()
                }
            },
            Err(e) => {
                warn!("读取播放列表文件失败: {e:?}");
                Self::new()
            }
        }
    }

    fn snapshot(&self) -> PlayListData {
        PlayListData {
            list: self.list.clone(),
            shuffle: self.shuffle.clone(),
            loops: self.loops.to_string(),
            play_state: self.play_state,
            position: self.position,
            play_position: self.play_position,
            current_song_id: self.current_song().map(|s| s.id).unwrap_or(0),
        }
    }

    // 同步保存播放列表到文件（用于程序退出时确保落盘不丢进度）
    pub fn save_to_file(&self) {
        let data = self.snapshot();
        write_playlist_snapshot(&data);
    }

    // 异步保存播放列表到文件（运行期切歌、改模式、定时保存均不阻塞 GTK 主线程）
    pub fn save_to_file_async(&self) {
        let data = self.snapshot();
        let _ = async_playlist_writer().send(data);
    }

    // 获取播放进度（微秒）
    pub fn get_play_position(&self) -> u64 {
        self.play_position
    }

    // 设置播放进度（微秒）
    pub fn set_play_position(&mut self, position: u64) {
        self.play_position = position;
    }

    // 获取原始歌曲列表（克隆）
    pub fn get_list(&self) -> Vec<SongInfo> {
        self.list.clone()
    }

    pub fn current_song(&self) -> Option<&SongInfo> {
        if let LoopsState::Shuffle = self.loops {
            if let Some(song) = self.shuffle.get(self.position) {
                return Some(song);
            } else {
                return None;
            }
        }
        if let Some(song) = self.list.get(self.position) {
            Some(song)
        } else {
            None
        }
    }

    pub fn add_song(&mut self, song: SongInfo) {
        if self.list.is_empty() {
            if let LoopsState::Shuffle = self.loops {
                self.shuffle.push(song.clone());
            }
            self.list.push(song);
            self.position = 0;
            return;
        }
        if !self.list.iter().any(|s| s.id == song.id) {
            if let LoopsState::Shuffle = self.loops {
                let shuffle_idx = (self.position + 1).min(self.shuffle.len());
                self.shuffle.insert(shuffle_idx, song.clone());
                self.list.push(song);
                self.position = shuffle_idx;
            } else {
                let list_idx = (self.position + 1).min(self.list.len());
                self.list.insert(list_idx, song);
                self.position = list_idx;
            }
        } else if let LoopsState::Shuffle = self.loops {
            if let Some(i) = self.shuffle.iter().position(|v| v.id == song.id) {
                self.position = i;
            } else {
                let shuffle_idx = (self.position + 1).min(self.shuffle.len());
                self.shuffle.insert(shuffle_idx, song);
                self.position = shuffle_idx;
            }
        } else if let Some(i) = self.list.iter().position(|v| v.id == song.id) {
            self.position = i;
        }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        match self.loops {
            LoopsState::Shuffle => self.shuffle.len(),
            _ => self.list.len(),
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn remove_song(&mut self, song: SongInfo) {
        if self.list.is_empty() || !self.list.iter().any(|s| s.id == song.id) {
            return;
        }

        let mut shuffle_index = None;
        let mut list_index = None;

        if let Some(idx) = self.shuffle.iter().position(|s| s.id == song.id) {
            self.shuffle.remove(idx);
            shuffle_index = Some(idx);
        }

        if let Some(idx) = self.list.iter().position(|s| s.id == song.id) {
            self.list.remove(idx);
            list_index = Some(idx);
        }

        if let LoopsState::Shuffle = self.loops {
            if let Some(idx) = shuffle_index {
                if self.position > idx {
                    self.position -= 1;
                }
            }
            if !self.shuffle.is_empty() && self.position >= self.shuffle.len() {
                self.position = self.shuffle.len() - 1;
            }
        } else {
            if let Some(idx) = list_index {
                if self.position > idx {
                    self.position -= 1;
                }
            }
            if !self.list.is_empty() && self.position >= self.list.len() {
                self.position = self.list.len() - 1;
            }
        }
    }

    pub fn add_list(&mut self, list: Vec<SongInfo>) {
        self.list = list;
        if let LoopsState::Shuffle = self.loops {
            let mut shuffled = self.list.clone();
            fastrand::shuffle(&mut shuffled);
            self.shuffle = shuffled;
        } else {
            self.shuffle.clear();
        }
        self.position = 0;
    }

    // 替换播放列表并定位到指定 song_id（随机模式下将其置为队首，其余洗牌）
    pub fn add_list_and_select(&mut self, list: Vec<SongInfo>, song_id: u64) {
        self.list = list;
        if let LoopsState::Shuffle = self.loops {
            let mut shuffled = self.list.clone();
            let selected = shuffled
                .iter()
                .position(|s| s.id == song_id)
                .map(|idx| shuffled.remove(idx));
            fastrand::shuffle(&mut shuffled);
            if let Some(song) = selected {
                shuffled.insert(0, song);
            }
            self.shuffle = shuffled;
            self.position = 0;
        } else {
            self.shuffle.clear();
            self.position = self
                .list
                .iter()
                .position(|s| s.id == song_id)
                .unwrap_or(0);
        }
    }

    // 插队到当前播放歌曲的下一位（不打断当前播放）。
    // 返回 true 表示队列原本为空，调用方应立即开始播放该曲目。
    pub fn insert_next(&mut self, song: SongInfo) -> bool {
        if self.list.is_empty() {
            if let LoopsState::Shuffle = self.loops {
                self.shuffle.push(song.clone());
            }
            self.list.push(song);
            self.position = 0;
            return true;
        }

        // 若插队曲目就是当前正在播放的歌曲，保持原位不动
        if self.current_song().map(|s| s.id) == Some(song.id) {
            return false;
        }

        if let LoopsState::Shuffle = self.loops {
            if let Some(old_idx) = self.shuffle.iter().position(|s| s.id == song.id) {
                self.shuffle.remove(old_idx);
                if old_idx < self.position {
                    self.position -= 1;
                }
            }
            let target_idx = (self.position + 1).min(self.shuffle.len());
            self.shuffle.insert(target_idx, song.clone());

            if !self.list.iter().any(|s| s.id == song.id) {
                self.list.push(song);
            }
        } else {
            if let Some(old_idx) = self.list.iter().position(|s| s.id == song.id) {
                self.list.remove(old_idx);
                if old_idx < self.position {
                    self.position -= 1;
                }
            }
            let target_idx = (self.position + 1).min(self.list.len());
            self.list.insert(target_idx, song);
        }
        false
    }

    // 追加歌曲列表到队尾（已存在的歌曲自动跳过），返回实际追加的歌曲
    pub fn append_list(&mut self, mut list: Vec<SongInfo>) -> Vec<SongInfo> {
        let old_len = self.list.len();
        list.retain(|si| !self.list.iter().any(|s| s.id == si.id));
        if !list.is_empty() {
            let appended = list.clone();
            self.list.append(&mut list);
            if let LoopsState::Shuffle = self.loops {
                let mut list = self.list[old_len..].to_vec();
                fastrand::shuffle(&mut list);
                self.shuffle.append(&mut list);
            }
            appended
        } else {
            vec![]
        }
    }

    pub fn set_song_url(&mut self, si: SongInfo) {
        if let Some(si_old) = self.list.iter_mut().find(|s| s.id == si.id) {
            si_old.song_url = si.song_url.clone();
            si_old.quality = si.quality.clone();
        }
        if let LoopsState::Shuffle = self.loops {
            if let Some(si_old) = self.shuffle.iter_mut().find(|s| s.id == si.id) {
                si_old.song_url = si.song_url;
                si_old.quality = si.quality;
            }
        }
    }

    // 设置播放状态
    pub fn set_play_state(&mut self, state: bool) {
        self.play_state = state;
    }

    // 获取播放状态（true=正在播放）
    pub fn get_play_state(&self) -> bool {
        self.play_state
    }

    pub fn get_loops(&self) -> LoopsState {
        self.loops
    }

    pub fn set_loops(&mut self, loops: LoopsState) {
        // 先按当前模式取出正在播放的歌曲，再切换到目标模式并保持当前歌曲对齐
        let current = self.current_song().cloned();
        match loops {
            LoopsState::Shuffle => {
                let mut list = self.list.clone();
                if let Some(song) = &current {
                    if let Some(idx) = list.iter().position(|s| s.id == song.id) {
                        list.remove(idx);
                    }
                }
                fastrand::shuffle(&mut list);
                if let Some(song) = current {
                    list.insert(0, song);
                }
                self.shuffle = list;
                self.position = 0;
            }
            _ => {
                if let Some(song) = &current {
                    if let Some(idx) = self.list.iter().position(|s| s.id == song.id) {
                        self.position = idx;
                    } else {
                        self.position = self.position.min(self.list.len().saturating_sub(1));
                    }
                } else {
                    self.position = self.position.min(self.list.len().saturating_sub(1));
                }
            }
        }
        self.loops = loops;
    }

    pub fn get_position(&self) -> usize {
        if let LoopsState::Shuffle = self.loops {
            if let Some(song) = self.current_song() {
                for (p, si) in self.list.iter().enumerate() {
                    if si.id == song.id {
                        return p;
                    }
                }
            }
        }
        self.position
    }

    pub fn set_position(&mut self, position: usize) {
        self.position = position;
    }

    // 根据 song_id 定位当前播放位置（防止歌单变更后位置偏移）
    pub fn sync_position_with_song_id(&mut self, song_id: u64) {
        let list = match self.loops {
            LoopsState::Shuffle => &self.shuffle,
            _ => &self.list,
        };
        if let Some(pos) = list.iter().position(|s| s.id == song_id) {
            self.position = pos;
        } else if let Some(pos) = self.list.iter().position(|s| s.id == song_id) {
            self.position = pos;
        }
    }

    // 查询下一曲
    pub fn get_next_song(&mut self) -> Option<&SongInfo> {
        match self.loops {
            LoopsState::Shuffle => {
                if let Some(song) = self.shuffle.get(self.position + 1) {
                    Some(song)
                } else {
                    self.shuffle.first()
                }
            }
            LoopsState::Playlist => {
                if let Some(song) = self.list.get(self.position + 1) {
                    Some(song)
                } else {
                    self.list.first()
                }
            }
            LoopsState::Track => self.list.get(self.position),
            LoopsState::None => {
                if let Some(song) = self.list.get(self.position + 1) {
                    Some(song)
                } else {
                    None
                }
            }
        }
    }

    // 获取下一曲
    pub fn next_song(&mut self) -> Option<&SongInfo> {
        match self.loops {
            LoopsState::Shuffle => {
                if let Some(song) = self.shuffle.get(self.position + 1) {
                    self.position += 1;
                    Some(song)
                } else {
                    self.position = 0;
                    self.shuffle.first()
                }
            }
            LoopsState::Playlist => {
                if let Some(song) = self.list.get(self.position + 1) {
                    self.position += 1;
                    Some(song)
                } else {
                    self.position = 0;
                    self.list.first()
                }
            }
            LoopsState::Track => self.list.get(self.position),
            LoopsState::None => {
                if let Some(song) = self.list.get(self.position + 1) {
                    self.position += 1;
                    Some(song)
                } else {
                    None
                }
            }
        }
    }

    // 获取上一曲
    pub fn prev_song(&mut self) -> Option<&SongInfo> {
        let position = if self.position == 0 {
            0
        } else {
            self.position - 1
        };
        match self.loops {
            LoopsState::Shuffle => {
                if let Some(song) = self.shuffle.get(position) {
                    self.position = position;
                    Some(song)
                } else {
                    None
                }
            }
            LoopsState::Playlist => {
                let position = if self.position == 0 {
                    self.list.len().saturating_sub(1)
                } else {
                    self.position - 1
                };
                if let Some(song) = self.list.get(position) {
                    self.position = position;
                    Some(song)
                } else {
                    self.position = 0;
                    self.list.first()
                }
            }
            LoopsState::Track => self.list.get(self.position),
            LoopsState::None => {
                if let Some(song) = self.list.get(position) {
                    self.position = position;
                    Some(song)
                } else {
                    None
                }
            }
        }
    }
}

#[allow(clippy::upper_case_acronyms)]
#[derive(Debug, Default, PartialEq, Eq, Clone, Copy, glib::Enum)]
#[enum_type(name = "LoopsState")]
pub enum LoopsState {
    // 随机
    Shuffle,
    // 列表循环
    Playlist,
    // 单曲循环
    Track,
    // 不循环
    #[default]
    None,
}

impl LoopsState {
    pub fn from_str(s: &str) -> Self {
        <Self as FromStr>::from_str(s).unwrap_or_default()
    }
}

impl FromStr for LoopsState {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "none" => Ok(LoopsState::None),
            "one" => Ok(LoopsState::Track),
            "loop" => Ok(LoopsState::Playlist),
            "shuffle" => Ok(LoopsState::Shuffle),
            _ => Err(()),
        }
    }
}

impl From<LoopStatus> for LoopsState {
    fn from(status: LoopStatus) -> Self {
        match status {
            LoopStatus::None => LoopsState::None,
            LoopStatus::Track => LoopsState::Track,
            LoopStatus::Playlist => LoopsState::Playlist,
        }
    }
}

impl std::fmt::Display for LoopsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoopsState::None => write!(f, "none"),
            LoopsState::Track => write!(f, "one"),
            LoopsState::Playlist => write!(f, "loop"),
            LoopsState::Shuffle => write!(f, "shuffle"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: u64) -> SongInfo {
        SongInfo {
            id,
            name: format!("song-{id}"),
            singer: format!("singer-{id}"),
            album: format!("album-{id}"),
            album_id: id,
            duration: 180_000,
            ..crate::utils::empty_song_info()
        }
    }

    #[test]
    fn test_switch_loops_preserves_current_song_and_order() {
        let mut pl = PlayList::new();
        pl.set_loops(LoopsState::Playlist);
        pl.add_list((1..=10).map(song).collect());
        pl.set_position(4); // id = 5
        assert_eq!(pl.current_song().unwrap().id, 5);

        // Playlist -> Shuffle: 当前歌曲保持 id=5 且排在 shuffle[0]
        pl.set_loops(LoopsState::Shuffle);
        assert_eq!(pl.current_song().unwrap().id, 5);
        assert_eq!(pl.len(), 10);

        // 在 Shuffle 下切一首随机歌
        let shuffled_next = pl.next_song().unwrap().id;
        assert_ne!(shuffled_next, 5);

        // Shuffle -> Track: 当前歌曲不变，且单曲循环下一首仍是同一首
        pl.set_loops(LoopsState::Track);
        assert_eq!(pl.current_song().unwrap().id, shuffled_next);
        assert_eq!(pl.next_song().unwrap().id, shuffled_next);

        // Track -> Playlist: 位置对齐到 list 中的真实下标，下一首为 list 顺序的下一首
        pl.set_loops(LoopsState::Playlist);
        assert_eq!(pl.current_song().unwrap().id, shuffled_next);
        let expected_next = if shuffled_next == 10 {
            1
        } else {
            shuffled_next + 1
        };
        assert_eq!(pl.next_song().unwrap().id, expected_next);
    }

    #[test]
    fn test_add_list_and_select_in_both_modes() {
        let mut pl = PlayList::new();
        pl.set_loops(LoopsState::Playlist);
        pl.add_list_and_select((1..=5).map(song).collect(), 3);
        assert_eq!(pl.current_song().unwrap().id, 3);
        assert_eq!(pl.next_song().unwrap().id, 4);

        // 随机模式下点击第 4 首：立即选中第 4 首，且包含全部 5 首歌
        pl.set_loops(LoopsState::Shuffle);
        pl.add_list_and_select((10..=14).map(song).collect(), 13);
        assert_eq!(pl.current_song().unwrap().id, 13);
        assert_eq!(pl.len(), 5);
        let next_id = pl.next_song().unwrap().id;
        assert!((10..=14).contains(&next_id) && next_id != 13);
    }

    #[test]
    fn test_add_list_in_non_shuffle_clears_stale_shuffle() {
        let mut pl = PlayList::new();
        pl.set_loops(LoopsState::Shuffle);
        pl.add_list((1..=20).map(song).collect());
        assert_eq!(pl.len(), 20);

        pl.set_loops(LoopsState::Playlist);
        pl.add_list((100..=102).map(song).collect());
        assert_eq!(pl.len(), 3);

        // 再次切回随机模式时，不能出现旧的 20 首歌
        pl.set_loops(LoopsState::Shuffle);
        assert_eq!(pl.len(), 3);
        for _ in 0..3 {
            let id = pl.current_song().unwrap().id;
            assert!((100..=102).contains(&id));
            pl.next_song();
        }
    }

    #[test]
    fn test_add_song_dedup_by_id_and_remove_last() {
        let mut pl = PlayList::new();
        pl.set_loops(LoopsState::Playlist);
        pl.add_list((1..=3).map(song).collect());
        pl.set_position(2); // id=3

        // song_url 不同但 id 相同，不应重复插入
        let mut s2 = song(2);
        s2.song_url = "https://example.com/2.mp3".to_string();
        pl.add_song(s2);
        assert_eq!(pl.len(), 3);
        assert_eq!(pl.current_song().unwrap().id, 2);

        // 删除队尾元素不越界
        pl.set_position(2);
        pl.remove_song(song(3));
        assert_eq!(pl.len(), 2);
        assert_eq!(pl.current_song().unwrap().id, 2);
    }

    #[test]
    fn test_insert_next_in_playlist_and_shuffle_modes() {
        // 空队列插队返回 true，立即可播
        let mut pl = PlayList::new();
        pl.set_loops(LoopsState::Playlist);
        assert!(pl.insert_next(song(1)));
        assert_eq!(pl.current_song().unwrap().id, 1);

        // 顺序模式：插新歌、提拔队前/队尾已有歌均不打断当前曲目
        pl.add_list((1..=5).map(song).collect());
        pl.set_position(2); // current = 3
        assert!(!pl.insert_next(song(99)));
        assert_eq!(pl.current_song().unwrap().id, 3);
        assert_eq!(pl.get_next_song().unwrap().id, 99);

        // 将排在当前歌前面的 song(1) 提拔到下一首
        assert!(!pl.insert_next(song(1)));
        assert_eq!(pl.current_song().unwrap().id, 3);
        assert_eq!(pl.next_song().unwrap().id, 1);
        assert_eq!(pl.next_song().unwrap().id, 99);

        // 随机模式：插队新歌与提拔已有歌，当前曲目保持不变，下一首必为插队歌
        pl.set_loops(LoopsState::Shuffle);
        let cur = pl.current_song().unwrap().id;
        assert!(!pl.insert_next(song(777)));
        assert_eq!(pl.current_song().unwrap().id, cur);
        assert_eq!(pl.next_song().unwrap().id, 777);
    }
}
