pub fn process(buffer: &mut [f32], invert: bool) {
    if invert {
        for sample in buffer {
            *sample = -*sample;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::process;

    #[test]
    fn leaves_signal_unchanged_when_disabled() {
        let original = [0.25, -0.5, 0.75, -1.0];
        let mut buffer = original;
        process(&mut buffer, false);
        assert_eq!(buffer, original);
    }

    #[test]
    fn inverts_signal_polarity_when_enabled() {
        let mut buffer = [0.25, -0.5, 0.75, -1.0];
        process(&mut buffer, true);
        assert_eq!(buffer, [-0.25, 0.5, -0.75, 1.0]);
    }
}
