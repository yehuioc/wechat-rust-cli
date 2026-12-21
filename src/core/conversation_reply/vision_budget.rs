//! Grouping estimate for the pinned 32K Qwen3-VL service. File length is
//! still a separate transport bound. This cannot prove an indivisible
//! message is too large: let the service decide on that message alone.
use base64::{engine::general_purpose::STANDARD, read::DecoderReader};
use std::{
    io::{Cursor, Read},
    ops::{Add, AddAssign},
};

// Leave room for 3072 output tokens and the chat template. UTF-8 byte count
// bounds text tokens without loading a second tokenizer. The projector's
// GGUF specifies 16 px patches and a spatial merge of 2 in each direction.
const INPUT: usize = 32_768 - 3_072 - 1_024;
const STRIDE: usize = 16 * 2;
// Keep a large collection of tiny images from forming one visual request.
// This is a paging threshold, never a cap on evidence in the conversation.
const PAGE_IMAGES: usize = 16;

#[derive(Clone, Copy, Default)]
pub(in crate::core) struct Cost {
    images: usize,
    tokens: usize,
}

impl Cost {
    pub(in crate::core) fn image(data_url: &str) -> Self {
        let Some((_, encoded)) = data_url.split_once(";base64,") else {
            return Self::unknown();
        };
        // Only inspect headers. Most images need a few hundred bytes.
        // A long JPEG metadata segment must not incur a full pixel decode.
        let mut decoder = DecoderReader::new(encoded.as_bytes(), &STANDARD);
        let mut header = Vec::new();
        for limit in [1024, 64 * 1024] {
            if decoder
                .by_ref()
                .take(limit)
                .read_to_end(&mut header)
                .is_err()
            {
                break;
            }
            if let Some(cost) = Self::from_header(&header) {
                return cost;
            }
        }
        Self::unknown()
    }

    fn from_header(bytes: &[u8]) -> Option<Self> {
        let (w, h) = image::ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .ok()?
            .into_dimensions()
            .ok()?;
        if w == 0 || h == 0 {
            return None;
        }
        let tiles = (w as usize)
            .div_ceil(STRIDE)
            .saturating_mul((h as usize).div_ceil(STRIDE));
        // Include per-image delimiters and a margin for small-image scaling.
        Some(Self {
            images: 1,
            tokens: tiles.max(256).saturating_add(16),
        })
    }

    fn unknown() -> Self {
        Self {
            images: 1,
            tokens: INPUT,
        }
    }

    pub(in crate::core) fn fits(self, text_bytes: usize) -> bool {
        self.images <= PAGE_IMAGES && self.tokens.saturating_add(text_bytes) <= INPUT
    }
}

impl Add for Cost {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self {
            images: self.images.saturating_add(rhs.images),
            tokens: self.tokens.saturating_add(rhs.tokens),
        }
    }
}

impl AddAssign for Cost {
    fn add_assign(&mut self, rhs: Self) {
        *self = *self + rhs;
    }
}

pub(in crate::core) fn fits(text_bytes: usize, images: &[&str]) -> bool {
    let mut cost = Cost::default();
    for &url in images {
        cost += Cost::image(url);
        if !cost.fits(text_bytes) {
            return false;
        }
    }
    cost.fits(text_bytes)
}
