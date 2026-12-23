use std::{collections::VecDeque, sync::Arc};

use maolan_widgets::app::options::PianoScale;
use pitch_detection::detector::{PitchDetector, mcleod::McLeodDetector};
use rustfft::{Fft, FftPlanner, num_complex::Complex32};

pub const BLOCK_SIZE: usize = 4096;
pub const LATENCY_SAMPLES: u32 = BLOCK_SIZE as u32;
const FORMANT_ENVIRONMENT_RADIUS: usize = 16;

#[derive(Debug, Clone, Copy)]
pub struct CorrectParams {
    pub scale: PianoScale,
    pub root: u8,
    pub strength: f32,
    pub response_ms: f32,
    pub formant_correction: bool,
    pub reference_hz: f32,
    pub clarity_threshold: f32,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct CorrectionResult {
    pub detected: bool,
    pub detected_note: f32,
    pub target_note: f32,
    pub cents: f32,
    pub shift_semitones: f32,
    pub clarity: f32,
}

pub fn nearest_scale_note(note: f32, root: u8, scale: PianoScale) -> f32 {
    if !note.is_finite() {
        return 0.0;
    }
    let octave = (note / 12.0).floor() as i32;
    let mut nearest = note.round();
    let mut distance = f32::INFINITY;
    for candidate_octave in octave - 1..=octave + 1 {
        for &interval in scale.intervals() {
            let candidate = candidate_octave * 12 + i32::from(root) + i32::from(interval);
            let candidate = candidate.clamp(0, 127) as f32;
            let candidate_distance = (note - candidate).abs();
            if candidate_distance < distance {
                nearest = candidate;
                distance = candidate_distance;
            }
        }
    }
    nearest
}

struct FormantPreserver {
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    original_spectrum: Vec<Complex32>,
    shifted_spectrum: Vec<Complex32>,
    filtered_spectrum: Vec<Complex32>,
    original_envelope: Vec<f32>,
    shifted_envelope: Vec<f32>,
    gains: Vec<f32>,
    window: Vec<f32>,
    fft_scratch: Vec<Complex32>,
    ifft_scratch: Vec<Complex32>,
}

impl FormantPreserver {
    fn new() -> Self {
        let mut planner = FftPlanner::<f32>::new();
        let fft = planner.plan_fft_forward(BLOCK_SIZE);
        let ifft = planner.plan_fft_inverse(BLOCK_SIZE);
        let fft_scratch = vec![Complex32::ZERO; fft.get_inplace_scratch_len()];
        let ifft_scratch = vec![Complex32::ZERO; ifft.get_inplace_scratch_len()];
        let window = (0..BLOCK_SIZE)
            .map(|index| {
                0.5 - 0.5
                    * (2.0 * std::f32::consts::PI * index as f32 / (BLOCK_SIZE - 1) as f32).cos()
            })
            .collect();
        Self {
            fft,
            ifft,
            original_spectrum: vec![Complex32::ZERO; BLOCK_SIZE],
            shifted_spectrum: vec![Complex32::ZERO; BLOCK_SIZE],
            filtered_spectrum: vec![Complex32::ZERO; BLOCK_SIZE],
            original_envelope: vec![0.0; BLOCK_SIZE / 2 + 1],
            shifted_envelope: vec![0.0; BLOCK_SIZE / 2 + 1],
            gains: vec![1.0; BLOCK_SIZE / 2 + 1],
            window,
            fft_scratch,
            ifft_scratch,
        }
    }

    fn analyze(
        samples: &[f32],
        window: &[f32],
        spectrum: &mut [Complex32],
        fft: &Arc<dyn Fft<f32>>,
        scratch: &mut [Complex32],
    ) {
        for ((bin, &sample), &window) in spectrum.iter_mut().zip(samples).zip(window) {
            *bin = Complex32::new(sample * window, 0.0);
        }
        fft.process_with_scratch(spectrum, scratch);
    }

    fn smooth_envelope(spectrum: &[Complex32], envelope: &mut [f32]) {
        let bin_count = envelope.len();
        for (bin, envelope) in envelope.iter_mut().enumerate() {
            let from = bin.saturating_sub(FORMANT_ENVIRONMENT_RADIUS);
            let to = (bin + FORMANT_ENVIRONMENT_RADIUS + 1).min(bin_count);
            let sum = spectrum[from..to]
                .iter()
                .map(|value| value.norm().max(1.0e-8).ln())
                .sum::<f32>();
            *envelope = sum / (to - from) as f32;
        }
    }

    fn preserve(&mut self, original: &[f32], shifted: &mut [f32]) {
        Self::analyze(
            original,
            &self.window,
            &mut self.original_spectrum,
            &self.fft,
            &mut self.fft_scratch,
        );
        Self::analyze(
            shifted,
            &self.window,
            &mut self.shifted_spectrum,
            &self.fft,
            &mut self.fft_scratch,
        );
        Self::smooth_envelope(&self.original_spectrum, &mut self.original_envelope);
        Self::smooth_envelope(&self.shifted_spectrum, &mut self.shifted_envelope);
        for ((gain, &original), &shifted) in self
            .gains
            .iter_mut()
            .zip(&self.original_envelope)
            .zip(&self.shifted_envelope)
        {
            *gain = (original - shifted).exp().clamp(0.1, 10.0);
        }
        self.gains[0] = 1.0;

        for (bin, &sample) in self.filtered_spectrum.iter_mut().zip(shifted.iter()) {
            *bin = Complex32::new(sample, 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.filtered_spectrum, &mut self.fft_scratch);
        for bin in 0..BLOCK_SIZE {
            let envelope_bin = bin.min(BLOCK_SIZE - bin);
            self.filtered_spectrum[bin] *= self.gains[envelope_bin];
        }
        self.ifft
            .process_with_scratch(&mut self.filtered_spectrum, &mut self.ifft_scratch);
        for (sample, bin) in shifted.iter_mut().zip(&self.filtered_spectrum) {
            *sample = bin.re / BLOCK_SIZE as f32;
        }
    }
}

pub struct Correct {
    sample_rate: f64,
    detector: McLeodDetector<f64>,
    input: [Vec<f32>; 2],
    output: [VecDeque<f32>; 2],
    original: [Vec<f32>; 2],
    shifted: [Vec<f32>; 2],
    detection_window: Vec<f64>,
    interleaved: Vec<f32>,
    formant_preserver: FormantPreserver,
    active_channels: usize,
    current_shift: f32,
    result: CorrectionResult,
}

impl Correct {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            sample_rate,
            detector: McLeodDetector::new(BLOCK_SIZE, BLOCK_SIZE / 2),
            input: [
                Vec::with_capacity(BLOCK_SIZE * 2),
                Vec::with_capacity(BLOCK_SIZE * 2),
            ],
            output: [
                VecDeque::with_capacity(BLOCK_SIZE * 2),
                VecDeque::with_capacity(BLOCK_SIZE * 2),
            ],
            original: [
                Vec::with_capacity(BLOCK_SIZE),
                Vec::with_capacity(BLOCK_SIZE),
            ],
            shifted: [
                Vec::with_capacity(BLOCK_SIZE),
                Vec::with_capacity(BLOCK_SIZE),
            ],
            detection_window: vec![0.0; BLOCK_SIZE],
            interleaved: vec![0.0; BLOCK_SIZE * 2],
            formant_preserver: FormantPreserver::new(),
            active_channels: 0,
            current_shift: 0.0,
            result: CorrectionResult::default(),
        }
    }

    pub fn reset(&mut self) {
        for channel in &mut self.input {
            channel.clear();
        }
        for channel in &mut self.output {
            channel.clear();
        }
        self.active_channels = 0;
        self.current_shift = 0.0;
        self.result = CorrectionResult::default();
    }

    pub fn result(&self) -> CorrectionResult {
        self.result
    }

    fn detect(&mut self, channels: usize, params: CorrectParams) {
        for (index, sample) in self.detection_window.iter_mut().enumerate() {
            let mono = self.original[..channels]
                .iter()
                .map(|channel| channel[index])
                .sum::<f32>()
                / channels as f32;
            *sample = f64::from(mono);
        }
        let pitch = self.detector.get_pitch(
            &self.detection_window,
            self.sample_rate as usize,
            5.0,
            f64::from(params.clarity_threshold),
        );
        if let Some(pitch) = pitch
            && pitch.frequency.is_finite()
            && pitch.frequency > 0.0
        {
            let detected_note =
                69.0 + 12.0 * (pitch.frequency as f32 / params.reference_hz.max(1.0)).log2();
            let target_note = nearest_scale_note(detected_note, params.root, params.scale);
            self.result = CorrectionResult {
                detected: detected_note.is_finite(),
                detected_note,
                target_note,
                cents: (detected_note - target_note) * 100.0,
                shift_semitones: self.current_shift,
                clarity: pitch.clarity as f32,
            };
        } else {
            self.result = CorrectionResult {
                shift_semitones: self.current_shift,
                ..CorrectionResult::default()
            };
        }
    }

    fn shift_block(&mut self, channels: usize, ratio: f64, preserve_formants: bool) {
        if (ratio - 1.0).abs() < 1.0e-5 {
            for channel in 0..channels {
                self.shifted[channel].copy_from_slice(&self.original[channel]);
            }
            return;
        }

        let interleaved_len = BLOCK_SIZE * channels;
        self.interleaved.resize(interleaved_len, 0.0);
        for frame in 0..BLOCK_SIZE {
            for channel in 0..channels {
                self.interleaved[frame * channels + channel] = self.original[channel][frame];
            }
        }
        let config = timestretch::SessionConfig {
            source_sample_rate: self.sample_rate as u32,
            output_sample_rate: self.sample_rate as u32,
            channels,
            parameters: timestretch::Parameters {
                pitch: timestretch::PitchRatio::new(ratio).unwrap_or_default(),
                ..timestretch::Parameters::default()
            },
            ..timestretch::SessionConfig::default()
        };
        match timestretch::render(&self.interleaved[..interleaved_len], config) {
            Ok(rendered) if !rendered.samples.is_empty() => {
                for frame in 0..BLOCK_SIZE {
                    for channel in 0..channels {
                        let index = frame * channels + channel;
                        self.shifted[channel][frame] = rendered
                            .samples
                            .get(index)
                            .copied()
                            .unwrap_or(self.original[channel][frame]);
                    }
                }
            }
            Ok(_) => {
                for channel in 0..channels {
                    self.shifted[channel].copy_from_slice(&self.original[channel]);
                }
            }
            Err(error) => {
                tracing::warn!("Maolan Correct pitch shift failed: {error}");
                for channel in 0..channels {
                    self.shifted[channel].copy_from_slice(&self.original[channel]);
                }
            }
        }
        if preserve_formants {
            for channel in 0..channels {
                self.formant_preserver
                    .preserve(&self.original[channel], &mut self.shifted[channel]);
            }
        }
    }

    fn process_block(&mut self, channels: usize, params: CorrectParams) {
        self.detect(channels, params);
        let target_shift = if self.result.detected {
            (self.result.target_note - self.result.detected_note) * params.strength.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let response_seconds = (params.response_ms.max(1.0) * 0.001) as f64;
        let smoothing = (-(BLOCK_SIZE as f64) / (self.sample_rate * response_seconds)).exp() as f32;
        self.current_shift = target_shift + smoothing * (self.current_shift - target_shift);
        self.result.shift_semitones = self.current_shift;
        let ratio = 2.0_f64.powf(f64::from(self.current_shift) / 12.0);
        self.shift_block(channels, ratio, params.formant_correction);
        for channel in 0..channels {
            self.output[channel].extend(&self.shifted[channel]);
        }
    }

    pub fn process(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        channels: usize,
        params: CorrectParams,
    ) {
        let channels = channels.clamp(1, 2);
        if self.active_channels != channels {
            self.reset();
            self.active_channels = channels;
        }
        self.input[0].extend_from_slice(left);
        if channels == 2 {
            self.input[1].extend_from_slice(right);
        }
        for sample in left {
            *sample = self.output[0].pop_front().unwrap_or(0.0);
        }
        if channels == 2 {
            for sample in right {
                *sample = self.output[1].pop_front().unwrap_or(0.0);
            }
        }
        while self.input[0].len() >= BLOCK_SIZE {
            for channel in 0..channels {
                self.original[channel].clear();
                self.original[channel].extend(self.input[channel].drain(..BLOCK_SIZE));
                self.shifted[channel].clear();
                self.shifted[channel].resize(BLOCK_SIZE, 0.0);
            }
            self.process_block(channels, params);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maolan_widgets::app::options::PianoScaleRoot;

    fn params(scale: PianoScale) -> CorrectParams {
        CorrectParams {
            scale,
            root: PianoScaleRoot::C.semitone(),
            strength: 1.0,
            response_ms: 1.0,
            formant_correction: true,
            reference_hz: 440.0,
            clarity_threshold: 0.7,
        }
    }

    #[test]
    fn snaps_to_the_selected_scale() {
        assert_eq!(nearest_scale_note(60.4, 0, PianoScale::Major), 60.0);
        assert_eq!(nearest_scale_note(61.6, 0, PianoScale::Major), 62.0);
        assert_eq!(nearest_scale_note(61.4, 0, PianoScale::NaturalMinor), 62.0);
        assert_eq!(nearest_scale_note(61.4, 0, PianoScale::Chromatic), 61.0);
        assert_eq!(nearest_scale_note(60.4, 2, PianoScale::Major), 61.0);
    }

    #[test]
    fn reports_scale_target_and_applies_initial_latency() {
        let mut correct = Correct::new(48_000.0);
        let mut left = (0..BLOCK_SIZE)
            .map(|index| 0.5 * (2.0 * std::f32::consts::PI * 450.0 * index as f32 / 48_000.0).sin())
            .collect::<Vec<_>>();
        let mut right = Vec::new();
        correct.process(&mut left, &mut right, 1, params(PianoScale::Major));
        assert!(left.iter().all(|sample| *sample == 0.0));
        let result = correct.result();
        assert!(result.detected);
        assert!((result.detected_note - 69.4).abs() < 0.2);
        assert_eq!(result.target_note, 69.0);
        assert!(result.shift_semitones < 0.0);
    }

    #[test]
    fn pitch_shifted_output_is_finite() {
        let mut correct = Correct::new(48_000.0);
        let input = (0..BLOCK_SIZE * 2)
            .map(|index| 0.5 * (2.0 * std::f32::consts::PI * 450.0 * index as f32 / 48_000.0).sin())
            .collect::<Vec<_>>();
        let (first, second) = input.split_at(BLOCK_SIZE);
        let mut first = first.to_vec();
        let mut second = second.to_vec();
        let mut right = Vec::new();
        correct.process(&mut first, &mut right, 1, params(PianoScale::Major));
        correct.process(&mut second, &mut right, 1, params(PianoScale::Major));
        assert!(second.iter().all(|sample| sample.is_finite()));
        assert!(second.iter().any(|sample| sample.abs() > 1.0e-5));
    }

    #[test]
    fn formant_preservation_changes_shifted_audio() {
        let original = (0..BLOCK_SIZE)
            .map(|index| {
                let phase = 2.0 * std::f32::consts::PI * index as f32 / 48_000.0;
                0.4 * (220.0 * phase).sin() + 0.2 * (880.0 * phase).sin()
            })
            .collect::<Vec<_>>();
        let mut shifted = original
            .iter()
            .enumerate()
            .map(|(index, _)| {
                let phase = 2.0 * std::f32::consts::PI * index as f32 / 48_000.0;
                0.4 * (247.0 * phase).sin() + 0.2 * (988.0 * phase).sin()
            })
            .collect::<Vec<_>>();
        let unprocessed = shifted.clone();
        FormantPreserver::new().preserve(&original, &mut shifted);
        assert!(shifted.iter().all(|sample| sample.is_finite()));
        assert!(
            shifted
                .iter()
                .zip(unprocessed)
                .any(|(a, b)| (a - b).abs() > 1.0e-5)
        );
    }
}
