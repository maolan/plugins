use std::path::Path;

use crate::common::oxideav;

#[derive(Debug, Clone)]
pub struct AudioFile {
    pub path: String,
    pub sample_rate: u32,
    pub data: Vec<f32>,
    pub channels: u16,
}

#[derive(Debug, thiserror::Error)]
pub enum LoadError {
    #[error("audio decode error: {0}")]
    Decode(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl AudioFile {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, LoadError> {
        let path = path.as_ref();
        let (data, channels, sample_rate) =
            oxideav::decode(path).map_err(|error| LoadError::Decode(error.to_string()))?;
        Ok(Self {
            path: path.display().to_string(),
            sample_rate,
            data,
            channels: channels as u16,
        })
    }

    pub fn frame(&self, pos: usize) -> &[f32] {
        let start = pos * self.channels as usize;
        let end = start + self.channels as usize;
        &self.data[start.min(self.data.len())..end.min(self.data.len())]
    }

    pub fn num_frames(&self) -> usize {
        self.data.len() / self.channels as usize
    }
}
