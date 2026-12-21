//! Compatibility only. No external media library is loaded.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
fn input_limit() -> u64 {
    64 * 1024 * 1024
}
fn output_limit() -> u64 {
    128 * 1024 * 1024
}
fn pixel_limit() -> u64 {
    64 * 1024 * 1024
}
fn timeout() -> u64 {
    15_000
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DecoderConfig {
    pub library: PathBuf,
    pub sha256: String,
    #[serde(default = "input_limit")]
    pub max_input_bytes: u64,
    #[serde(default = "output_limit")]
    pub max_output_bytes: u64,
    #[serde(default = "pixel_limit")]
    pub max_pixels: u64,
    #[serde(default = "timeout")]
    pub timeout_ms: u64,
}

impl DecoderConfig {
    pub fn validate(&self) -> crate::domain::Result<()> {
        Err(super::error("E_DECODER_UNAVAILABLE", "config", "公开版不支持外部解码库", "请使用普通图片附件"))
    }
}
