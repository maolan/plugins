pub const MAX_DELAY_SAMPLES: usize = 65_536;

#[derive(Debug, Clone)]
struct DelayLine {
    buffer: Vec<f32>,
    write_index: usize,
}

impl DelayLine {
    fn new() -> Self {
        Self {
            buffer: vec![0.0; MAX_DELAY_SAMPLES + 1],
            write_index: 0,
        }
    }

    fn reset(&mut self) {
        self.buffer.fill(0.0);
        self.write_index = 0;
    }

    fn process(&mut self, input: f32, delay: usize) -> f32 {
        let delay = delay.min(MAX_DELAY_SAMPLES);
        self.buffer[self.write_index] = input;
        let output = if delay == 0 {
            input
        } else {
            let read_index = (self.write_index + self.buffer.len() - delay) % self.buffer.len();
            self.buffer[read_index]
        };
        self.write_index = (self.write_index + 1) % self.buffer.len();
        output
    }
}

#[derive(Debug, Clone)]
pub struct Lag {
    left: DelayLine,
    right: DelayLine,
}

impl Default for Lag {
    fn default() -> Self {
        Self {
            left: DelayLine::new(),
            right: DelayLine::new(),
        }
    }
}

impl Lag {
    pub fn reset(&mut self) {
        self.left.reset();
        self.right.reset();
    }

    pub fn process_mono(&mut self, buffer: &mut [f32], delay: usize) {
        for sample in buffer {
            *sample = self.left.process(*sample, delay);
        }
    }

    pub fn process_stereo(&mut self, left: &mut [f32], right: &mut [f32], delays: [usize; 2]) {
        for (left, right) in left.iter_mut().zip(right.iter_mut()) {
            *left = self.left.process(*left, delays[0]);
            *right = self.right.process(*right, delays[1]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Lag, MAX_DELAY_SAMPLES};

    #[test]
    fn zero_delay_passes_input_through() {
        let original = [0.25, -0.5, 0.75, -1.0];
        let mut buffer = original;
        Lag::default().process_mono(&mut buffer, 0);
        assert_eq!(buffer, original);
    }

    #[test]
    fn delays_an_impulse_by_the_selected_sample_count() {
        let mut buffer = [1.0, 0.0, 0.0, 0.0, 0.0];
        Lag::default().process_mono(&mut buffer, 3);
        assert_eq!(buffer, [0.0, 0.0, 0.0, 1.0, 0.0]);
    }

    #[test]
    fn stereo_channels_have_independent_delays() {
        let mut left = [1.0, 0.0, 0.0, 0.0];
        let mut right = [1.0, 0.0, 0.0, 0.0];
        Lag::default().process_stereo(&mut left, &mut right, [1, 3]);
        assert_eq!(left, [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(right, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn history_is_available_when_delay_increases() {
        let mut lag = Lag::default();
        lag.process_mono(&mut [1.0, 2.0, 3.0], 0);
        let mut buffer = [4.0, 5.0, 6.0];
        lag.process_mono(&mut buffer, 3);
        assert_eq!(buffer, [1.0, 2.0, 3.0]);
    }

    #[test]
    fn reset_clears_delay_history() {
        let mut lag = Lag::default();
        lag.process_mono(&mut [1.0, 2.0, 3.0], 0);
        lag.reset();
        let mut buffer = [4.0, 5.0];
        lag.process_mono(&mut buffer, 2);
        assert_eq!(buffer, [0.0, 0.0]);
    }

    #[test]
    fn delay_is_limited_to_allocated_capacity() {
        let mut buffer = vec![0.0; MAX_DELAY_SAMPLES + 2];
        buffer[0] = 1.0;
        Lag::default().process_mono(&mut buffer, usize::MAX);
        assert_eq!(buffer[MAX_DELAY_SAMPLES], 1.0);
    }
}
