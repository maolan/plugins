pub const MAX_BANDS: usize = 32;
const MAX_SPLITS: usize = MAX_BANDS - 1;

#[derive(Debug, Clone, Copy)]
pub struct BandParams {
    pub on: bool,
    pub range_db: f32,
    pub sensitivity: f32,
}

impl Default for BandParams {
    fn default() -> Self {
        Self {
            on: true,
            range_db: -6.0,
            sensitivity: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TransientParams {
    pub band_count: usize,
    pub split_hz: [f32; MAX_SPLITS],
    pub bands: [BandParams; MAX_BANDS],
    pub master_range_db: f32,
    pub master_sensitivity: f32,
    pub duration_ms: f32,
    pub release_ms: f32,
    pub output_gain_db: f32,
}

impl Default for TransientParams {
    fn default() -> Self {
        Self {
            band_count: 1,
            split_hz: std::array::from_fn(|split| {
                const DEFAULTS: [f32; 3] = [120.0, 1000.0, 6000.0];
                DEFAULTS.get(split).copied().unwrap_or_else(|| {
                    let fraction = (split - 2) as f32 / 28.0;
                    6000.0 * (20_000.0_f32 / 6000.0).powf(fraction)
                })
            }),
            bands: [BandParams::default(); MAX_BANDS],
            master_range_db: 0.0,
            master_sensitivity: 0.0,
            duration_ms: 5.0,
            release_ms: 20.0,
            output_gain_db: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    x1: f32,
    x2: f32,
    y1: f32,
    y2: f32,
}

impl Biquad {
    fn set_lowpass(&mut self, cutoff_hz: f32, sample_rate: f32, q: f32) {
        let (b0, b1, b2, a0, a1, a2) = lowpass_coefficients(cutoff_hz, sample_rate, q);
        self.set_coefficients(b0, b1, b2, a0, a1, a2);
    }

    fn set_highpass(&mut self, cutoff_hz: f32, sample_rate: f32, q: f32) {
        let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
        let cw = w0.cos();
        let alpha = w0.sin() / (2.0 * q.max(1.0e-6));
        self.set_coefficients(
            (1.0 + cw) * 0.5,
            -(1.0 + cw),
            (1.0 + cw) * 0.5,
            1.0 + alpha,
            -2.0 * cw,
            1.0 - alpha,
        );
    }

    fn set_coefficients(&mut self, b0: f32, b1: f32, b2: f32, a0: f32, a1: f32, a2: f32) {
        self.b0 = b0 / a0;
        self.b1 = b1 / a0;
        self.b2 = b2 / a0;
        self.a1 = a1 / a0;
        self.a2 = a2 / a0;
    }

    fn process(&mut self, input: f32) -> f32 {
        let output = self.b0 * input + self.b1 * self.x1 + self.b2 * self.x2
            - self.a1 * self.y1
            - self.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = input;
        self.y2 = self.y1;
        self.y1 = output;
        output
    }

    fn reset(&mut self) {
        *self = Self {
            b0: self.b0,
            b1: self.b1,
            b2: self.b2,
            a1: self.a1,
            a2: self.a2,
            ..Self::default()
        };
    }
}

fn lowpass_coefficients(
    cutoff_hz: f32,
    sample_rate: f32,
    q: f32,
) -> (f32, f32, f32, f32, f32, f32) {
    let w0 = 2.0 * std::f32::consts::PI * cutoff_hz / sample_rate;
    let cw = w0.cos();
    let alpha = w0.sin() / (2.0 * q.max(1.0e-6));
    (
        (1.0 - cw) * 0.5,
        1.0 - cw,
        (1.0 - cw) * 0.5,
        1.0 + alpha,
        -2.0 * cw,
        1.0 - alpha,
    )
}

#[derive(Debug, Clone, Copy, Default)]
struct LR4Split {
    low1: Biquad,
    low2: Biquad,
    high1: Biquad,
    high2: Biquad,
}

impl LR4Split {
    fn set_cutoff(&mut self, cutoff_hz: f32, sample_rate: f32) {
        let q = 1.0 / 2.0_f32.sqrt();
        self.low1.set_lowpass(cutoff_hz, sample_rate, q);
        self.low2.set_lowpass(cutoff_hz, sample_rate, q);
        self.high1.set_highpass(cutoff_hz, sample_rate, q);
        self.high2.set_highpass(cutoff_hz, sample_rate, q);
    }

    fn process(&mut self, input: f32) -> (f32, f32) {
        let low = self.low2.process(self.low1.process(input));
        let high = self.high2.process(self.high1.process(input));
        (low, high)
    }

    fn reset(&mut self) {
        self.low1.reset();
        self.low2.reset();
        self.high1.reset();
        self.high2.reset();
    }
}

#[derive(Debug, Clone, Default)]
struct StereoSplitBank {
    left: [LR4Split; MAX_SPLITS],
    right: [LR4Split; MAX_SPLITS],
}

impl StereoSplitBank {
    fn set_cutoffs(&mut self, split_hz: [f32; MAX_SPLITS], sample_rate: f32) {
        for (index, cutoff) in split_hz.iter().copied().enumerate() {
            self.left[index].set_cutoff(cutoff, sample_rate);
            self.right[index].set_cutoff(cutoff, sample_rate);
        }
    }

    fn split(
        &mut self,
        left: f32,
        right: f32,
        bands: usize,
    ) -> ([f32; MAX_BANDS], [f32; MAX_BANDS]) {
        let mut out_left = [0.0; MAX_BANDS];
        let mut out_right = [0.0; MAX_BANDS];
        let mut remaining_left = left;
        let mut remaining_right = right;
        for split in 0..bands.saturating_sub(1) {
            let (low_left, high_left) = self.left[split].process(remaining_left);
            let (low_right, high_right) = self.right[split].process(remaining_right);
            out_left[split] = low_left;
            out_right[split] = low_right;
            remaining_left = high_left;
            remaining_right = high_right;
        }
        out_left[bands - 1] = remaining_left;
        out_right[bands - 1] = remaining_right;
        (out_left, out_right)
    }

    fn reset(&mut self) {
        for split in self.left.iter_mut().chain(self.right.iter_mut()) {
            split.reset();
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct DetectorCoefficients {
    fast: f32,
    slow: f32,
    release: f32,
}

#[derive(Debug, Clone, Copy, Default)]
struct BandTransient {
    fast_envelope: f32,
    slow_envelope: f32,
    gain_db: f32,
}

impl BandTransient {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn process(
        &mut self,
        level: f32,
        band: BandParams,
        master_range_db: f32,
        master_sensitivity: f32,
        coefficients: DetectorCoefficients,
    ) -> f32 {
        self.fast_envelope += coefficients.fast * (level - self.fast_envelope);
        self.slow_envelope += coefficients.slow * (level - self.slow_envelope);
        let velocity_db =
            gain_to_db(self.fast_envelope.max(1.0e-8)) - gain_to_db(self.slow_envelope.max(1.0e-8));
        let sensitivity = (band.sensitivity + master_sensitivity).clamp(-90.0, 20.0);
        let threshold_db = 10.0 - sensitivity;
        let strength = ((velocity_db - threshold_db) / (24.0 - threshold_db)).clamp(0.0, 1.0);
        let range_db = (band.range_db + master_range_db).clamp(-90.0, 20.0);
        let target_db = if band.on { range_db * strength } else { 0.0 };
        let coefficient = if target_db == 0.0 {
            coefficients.release
        } else {
            coefficients.fast
        };
        self.gain_db += coefficient * (target_db - self.gain_db);
        self.gain_db
    }
}

#[derive(Debug, Clone)]
pub struct MultibandTransient {
    sample_rate: f32,
    splitters: StereoSplitBank,
    bands: [BandTransient; MAX_BANDS],
}

impl MultibandTransient {
    pub fn new(sample_rate: f32) -> Self {
        Self {
            sample_rate: sample_rate.max(1.0),
            splitters: StereoSplitBank::default(),
            bands: [BandTransient::default(); MAX_BANDS],
        }
    }

    pub fn reset(&mut self) {
        self.splitters.reset();
        for band in &mut self.bands {
            band.reset();
        }
    }

    pub fn band_gain_db(&self, band: usize) -> f32 {
        self.bands.get(band).map_or(0.0, |band| band.gain_db)
    }

    pub fn process_stereo(
        &mut self,
        left: &mut [f32],
        right: &mut [f32],
        params: &TransientParams,
    ) {
        let mut split_hz = params.split_hz;
        split_hz.sort_by(|a, b| a.total_cmp(b));
        for cutoff in &mut split_hz {
            *cutoff = cutoff.clamp(20.0, self.sample_rate * 0.45);
        }
        self.splitters.set_cutoffs(split_hz, self.sample_rate);
        let band_count = params.band_count.clamp(1, MAX_BANDS);
        let coefficients = DetectorCoefficients {
            fast: time_coefficient(params.duration_ms, self.sample_rate),
            slow: time_coefficient((params.duration_ms * 4.0).min(500.0), self.sample_rate),
            release: time_coefficient(params.release_ms, self.sample_rate),
        };
        let output_gain = db_to_gain(params.output_gain_db);

        for (left, right) in left.iter_mut().zip(right.iter_mut()) {
            let (band_left, band_right) = self.splitters.split(*left, *right, band_count);
            let mut output_left = 0.0;
            let mut output_right = 0.0;
            for band in 0..band_count {
                let level = band_left[band].abs().max(band_right[band].abs());
                let gain_db = self.bands[band].process(
                    level,
                    params.bands[band],
                    params.master_range_db,
                    params.master_sensitivity,
                    coefficients,
                );
                let gain = db_to_gain(gain_db);
                output_left += band_left[band] * gain;
                output_right += band_right[band] * gain;
            }
            *left = output_left * output_gain;
            *right = output_right * output_gain;
        }
        for band in self.bands.iter_mut().skip(band_count) {
            band.reset();
        }
    }

    pub fn process_mono(&mut self, buffer: &mut [f32], params: &TransientParams) {
        let mut split_hz = params.split_hz;
        split_hz.sort_by(|a, b| a.total_cmp(b));
        for cutoff in &mut split_hz {
            *cutoff = cutoff.clamp(20.0, self.sample_rate * 0.45);
        }
        self.splitters.set_cutoffs(split_hz, self.sample_rate);
        let band_count = params.band_count.clamp(1, MAX_BANDS);
        let coefficients = DetectorCoefficients {
            fast: time_coefficient(params.duration_ms, self.sample_rate),
            slow: time_coefficient((params.duration_ms * 4.0).min(500.0), self.sample_rate),
            release: time_coefficient(params.release_ms, self.sample_rate),
        };
        let output_gain = db_to_gain(params.output_gain_db);

        for sample in buffer {
            let (band_left, _) = self.splitters.split(*sample, 0.0, band_count);
            let mut output = 0.0;
            for ((band_sample, band), band_params) in band_left
                .iter()
                .zip(self.bands.iter_mut())
                .zip(params.bands.iter())
                .take(band_count)
            {
                let gain_db = band.process(
                    band_sample.abs(),
                    *band_params,
                    params.master_range_db,
                    params.master_sensitivity,
                    coefficients,
                );
                output += band_sample * db_to_gain(gain_db);
            }
            *sample = output * output_gain;
        }
        for band in self.bands.iter_mut().skip(band_count) {
            band.reset();
        }
    }
}

fn time_coefficient(time_ms: f32, sample_rate: f32) -> f32 {
    1.0 - (-1.0 / (time_ms.max(0.01) * 0.001 * sample_rate)).exp()
}

fn db_to_gain(db: f32) -> f32 {
    10.0_f32.powf(db * 0.05)
}

fn gain_to_db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

#[cfg(test)]
mod tests {
    use super::{MAX_BANDS, MultibandTransient, TransientParams};

    #[test]
    fn neutral_settings_preserve_audio() {
        let original = [0.0, 0.5, -0.25, 0.1];
        let mut left = original;
        let mut right = original;
        let mut params = TransientParams::default();
        params.bands[0].range_db = 0.0;
        MultibandTransient::new(48_000.0).process_stereo(&mut left, &mut right, &params);
        assert_eq!(left, original);
        assert_eq!(right, original);
    }

    #[test]
    fn positive_range_boosts_detected_attack() {
        let mut params = TransientParams::default();
        params.bands[0].range_db = 12.0;
        params.duration_ms = 0.1;
        let mut left = [1.0; 32];
        let mut right = [1.0; 32];
        let mut shaper = MultibandTransient::new(48_000.0);
        shaper.process_stereo(&mut left, &mut right, &params);
        assert!(left[0] > 1.0);
        assert!(right[0] > 1.0);
    }

    #[test]
    fn negative_range_attenuates_detected_attack() {
        let mut params = TransientParams::default();
        params.bands[0].range_db = -12.0;
        params.duration_ms = 0.1;
        let mut buffer = [1.0; 32];
        MultibandTransient::new(48_000.0).process_mono(&mut buffer, &params);
        assert!(buffer[0] < 1.0);
        assert!(buffer[0] > 0.0);
    }

    #[test]
    fn disabled_band_keeps_its_audio() {
        let mut params = TransientParams::default();
        params.bands[0].range_db = 12.0;
        params.bands[0].on = false;
        let original = [1.0; 16];
        let mut buffer = original;
        MultibandTransient::new(48_000.0).process_mono(&mut buffer, &params);
        assert_eq!(buffer, original);
    }

    #[test]
    fn master_range_adjusts_every_band() {
        let params = TransientParams {
            master_range_db: 12.0,
            duration_ms: 0.1,
            ..TransientParams::default()
        };
        let mut buffer = [1.0; 16];
        MultibandTransient::new(48_000.0).process_mono(&mut buffer, &params);
        assert!(buffer[0] > 1.0);
    }

    #[test]
    fn four_band_neutral_processing_reconstructs_dc() {
        let mut params = TransientParams {
            band_count: MAX_BANDS,
            ..TransientParams::default()
        };
        for band in &mut params.bands {
            band.range_db = 0.0;
        }
        let mut buffer = vec![1.0; 2048];
        MultibandTransient::new(48_000.0).process_mono(&mut buffer, &params);
        assert!(
            (buffer[2047] - 1.0).abs() < 2.0e-4,
            "reconstructed DC: {}",
            buffer[2047]
        );
    }

    #[test]
    fn reset_clears_detector_and_gain_state() {
        let mut params = TransientParams::default();
        params.bands[0].range_db = 12.0;
        let mut shaper = MultibandTransient::new(48_000.0);
        shaper.process_mono(&mut [1.0; 16], &params);
        assert_ne!(shaper.band_gain_db(0), 0.0);
        shaper.reset();
        assert_eq!(shaper.band_gain_db(0), 0.0);
    }
}
