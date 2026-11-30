//! Audio player Service

use std::fmt::{Display, Formatter};

use serde::{Deserialize, Serialize};

/// The current volume levels
#[derive(Serialize, Deserialize, Clone, Debug, Eq, PartialEq)]
pub struct VolumeState {
    /// The volume level for music
    pub music: u8,
    /// The volume level for messages
    pub message: u8,
}

impl Default for VolumeState {
    fn default() -> Self {
        Self {
            music: 90,
            message: 90,
        }
    }
}

/// The current state of the audio player
#[derive(Serialize, Deserialize, Clone, Debug, Default, Eq, PartialEq)]
pub struct State {
    /// The current playlist
    pub play_list: Option<String>,
    /// The current message
    pub error: Option<String>,
    /// The current volume levels
    pub volume: VolumeState,
    /// Are messages enabled?
    pub messages_enabled: bool,
}

/// A command to play some music
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MusicCommand {
    /// The playlist to play.
    pub play_list: Option<String>,

    /// Should we stop playing music?
    pub stop: Option<bool>,
}

/// A command to change the volumes
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VolumeCommand {
    /// The music volume to set.
    pub music: Option<u8>,

    /// The message volume to set.
    pub message: Option<u8>,
}

/// An audio command
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AudioCommand {
    /// The music to play.
    pub music: Option<MusicCommand>,

    /// The volume to set.
    pub volume: Option<VolumeCommand>,
}

impl Display for AudioCommand {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        let music = &self.music;
        let play_list = music.as_ref().and_then(|music| music.play_list.as_ref());
        let music_stop = music.as_ref().and_then(|music| music.stop);
        let volume = &self.volume;
        let music_volume = volume.as_ref().and_then(|volume| volume.music);
        let message_volume = volume.as_ref().and_then(|volume| volume.message);
        let mut results = vec![];
        if let Some(volume) = message_volume {
            results.push(format!("set message volume {volume}"));
        }
        if let Some(music_stop) = music_stop {
            if music_stop {
                results.push("stop music".to_string());
            }
        }
        if let Some(volume) = music_volume {
            results.push(format!("set music volume {volume}"));
        }
        if let Some(play_list) = play_list {
            results.push(format!("play {play_list}"));
        }
        if results.is_empty() {
            write!(f, "unknown audio command")
        } else {
            write!(f, "{results}", results = results.join(", "))
        }
    }
}
