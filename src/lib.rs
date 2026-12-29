#[cfg(test)]
mod accelerated_playback;
pub mod ai;
#[cfg(windows)]
mod audio_route;
pub mod auth;
pub mod avatars;
pub mod brand;
pub mod broadcast;
pub mod chat_pipeline;
pub mod core;
pub mod danmaku;
pub mod danmaku_douyin;
pub mod danmaku_douyu_emoticons;
pub mod danmaku_huya;
pub mod danmaku_rules;
pub mod diag;
pub mod douyin_guard;
pub mod favorites_transfer;
pub mod flv;
#[cfg(feature = "gui")]
pub mod gui;
pub mod hotkeys;
pub mod images;
pub mod login;
#[cfg(any(windows, test))]
mod mpv_audio;
#[cfg(feature = "gui")]
mod multiview;
pub mod network;
#[cfg(feature = "gui")]
pub mod overlay;
pub mod platforms;
pub mod playback;
pub mod playback_health;
mod playback_trace;
mod player_metrics;
mod potplayer_edge;
pub mod relay;
pub mod room_state;
pub mod search;
pub mod sessions;
mod startup;
pub mod window_policy;
