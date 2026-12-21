#![forbid(unsafe_code)]

//! In-process Web Audio API offline rendering and PCM mixing.
//!
//! Spec: W3C Web Audio API §1.4 (channel up/down-mixing), §1.6 (`AudioParam`
//! automation), §1.8 (`OfflineAudioContext`), §1.9 (`OscillatorNode`), §1.10
//! (`AudioBuffer`), §1.11 (`AudioBufferSourceNode`), §1.13 (`GainNode`), §1.15
//! (`DelayNode`), §1.19 (`StereoPannerNode`), and §1.20
//! (`ConstantSourceNode`). This crate renders graphs into memory; it does not
//! open an audio device.

mod offline;
mod param;

use std::fmt;

pub use offline::{AudioBuffer, AudioRender, NodeId, OfflineAudioContext, Waveform};
pub use param::{AudioParam, AutomationRate, ParamEvent};

/// Largest number of interleaved samples one graph may render.
pub const MAX_SAMPLES: usize = 1_048_576;

/// Highest channel count accepted by the mixer.
pub const MAX_CHANNELS: u16 = 8;

/// Largest number of nodes in one offline graph, including the destination.
pub const MAX_NODES: usize = 64;

/// A gain-and-sum or offline-graph failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioError {
    /// Sample rate was zero or above 384 kHz.
    SampleRate,
    /// Channel count was outside `1..=MAX_CHANNELS`.
    Channels,
    /// The graph asked for zero frames.
    Frames,
    /// A buffer's length did not match the destination.
    Length,
    /// A sample or gain was NaN or infinite.
    NonFinite,
    /// The destination would exceed [`MAX_SAMPLES`].
    Limit,
    /// A scheduled time was negative or not finite.
    Time,
    /// An automation curve or ramp was invalid.
    Param,
    /// Scheduled automation events overlap or repeat a time.
    Overlap,
    /// A graph edge would create a cycle.
    Cycle,
    /// A node id is not part of this graph.
    Node,
    /// The requested connection or node kind is not valid here.
    Connection,
    /// A node was started, stopped, or connected in the wrong state.
    State,
}

impl fmt::Display for AudioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SampleRate => formatter.write_str("audio sample rate is out of range"),
            Self::Channels => formatter.write_str("audio channel count is out of range"),
            Self::Frames => formatter.write_str("audio frame count must be non-zero"),
            Self::Length => formatter.write_str("PCM buffer length does not match the graph"),
            Self::NonFinite => formatter.write_str("audio sample or gain is not finite"),
            Self::Limit => formatter.write_str("audio buffer exceeds the sample limit"),
            Self::Time => formatter.write_str("audio time is negative or not finite"),
            Self::Param => formatter.write_str("audio parameter schedule is invalid"),
            Self::Overlap => formatter.write_str("audio parameter events overlap"),
            Self::Cycle => formatter.write_str("audio graph contains a cycle"),
            Self::Node => formatter.write_str("audio node id is not in this graph"),
            Self::Connection => formatter.write_str("audio node cannot be connected that way"),
            Self::State => formatter.write_str("audio node is in the wrong state"),
        }
    }
}

impl std::error::Error for AudioError {}

#[derive(Debug)]
struct Source {
    samples: Vec<f32>,
    gain: f32,
}

/// Destination bus that sums gain-scaled PCM inputs.
///
/// Gains are constant for the buffer. There is no automation curve and no device output.
#[derive(Debug)]
pub struct AudioGraph {
    sample_rate: u32,
    channels: u16,
    frames: usize,
    sources: Vec<Source>,
}

impl AudioGraph {
    /// Creates an empty destination of `frames` per channel.
    ///
    /// # Errors
    /// Returns [`AudioError`] when the rate, channel count, or frame count is out of range.
    pub fn new(sample_rate: u32, channels: u16, frames: usize) -> Result<Self, AudioError> {
        if sample_rate == 0 || sample_rate > 384_000 {
            return Err(AudioError::SampleRate);
        }
        if channels == 0 || channels > MAX_CHANNELS {
            return Err(AudioError::Channels);
        }
        if frames == 0 {
            return Err(AudioError::Frames);
        }
        let _samples = frames
            .checked_mul(usize::from(channels))
            .filter(|count| *count <= MAX_SAMPLES)
            .ok_or(AudioError::Limit)?;
        Ok(Self {
            sample_rate,
            channels,
            frames,
            sources: Vec::new(),
        })
    }

    /// Sample rate in hertz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Interleaved channel count.
    #[must_use]
    pub const fn channels(&self) -> u16 {
        self.channels
    }

    /// Frames per channel.
    #[must_use]
    pub const fn frames(&self) -> usize {
        self.frames
    }

    /// Adds an interleaved PCM buffer multiplied by `gain` during render.
    ///
    /// # Errors
    /// Returns [`AudioError`] when the buffer length mismatches the destination,
    /// or when `gain` or any sample is not finite.
    pub fn mix_buffer(&mut self, samples: &[f32], gain: f32) -> Result<(), AudioError> {
        let expected = self
            .frames
            .checked_mul(usize::from(self.channels))
            .ok_or(AudioError::Limit)?;
        if samples.len() != expected {
            return Err(AudioError::Length);
        }
        if !gain.is_finite() || samples.iter().any(|sample| !sample.is_finite()) {
            return Err(AudioError::NonFinite);
        }
        self.sources.push(Source {
            samples: samples.to_vec(),
            gain,
        });
        Ok(())
    }

    /// Sums every connected buffer into a new interleaved destination buffer.
    ///
    /// # Errors
    /// Returns [`AudioError::NonFinite`] when a product overflows to infinity.
    pub fn render(&self) -> Result<Vec<f32>, AudioError> {
        let len = self
            .frames
            .checked_mul(usize::from(self.channels))
            .ok_or(AudioError::Limit)?;
        let mut output = vec![0.0_f32; len];
        for source in &self.sources {
            for (slot, sample) in output.iter_mut().zip(&source.samples) {
                let mixed = *slot + (*sample * source.gain);
                if !mixed.is_finite() {
                    return Err(AudioError::NonFinite);
                }
                *slot = mixed;
            }
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_two_buffers_with_gain() -> Result<(), AudioError> {
        let mut graph = AudioGraph::new(48_000, 1, 2)?;
        graph.mix_buffer(&[0.5, 0.5], 0.5)?;
        graph.mix_buffer(&[0.25, 0.0], 2.0)?;
        let mixed = graph.render()?;
        assert_eq!(mixed.len(), 2);
        assert_eq!(
            mixed.first().copied().map(f32::to_bits),
            Some(0.75_f32.to_bits())
        );
        assert_eq!(
            mixed.get(1).copied().map(f32::to_bits),
            Some(0.25_f32.to_bits())
        );
        assert_eq!(graph.sample_rate(), 48_000);
        Ok(())
    }

    #[test]
    fn rejects_mismatched_and_non_finite_input() -> Result<(), AudioError> {
        let mut graph = AudioGraph::new(44_100, 2, 1)?;
        assert_eq!(graph.mix_buffer(&[0.0], 1.0), Err(AudioError::Length));
        assert_eq!(
            graph.mix_buffer(&[0.0, f32::NAN], 1.0),
            Err(AudioError::NonFinite)
        );
        assert_eq!(AudioGraph::new(0, 1, 1).err(), Some(AudioError::SampleRate));
        Ok(())
    }
}
