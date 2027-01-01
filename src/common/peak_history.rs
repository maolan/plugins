use std::{
    fmt,
    sync::{Arc, atomic::Ordering},
};

use maolan_baseview::iced::{
    Color, Element, Length, Point, Rectangle, Renderer, Theme, mouse,
    widget::{
        canvas,
        canvas::{Frame, Geometry, Path, Program, Stroke},
    },
};
use portable_atomic::{AtomicF32, AtomicU64};

use crate::common::bus;

pub const WAVEFORM_POINTS: usize = 2048;
pub const WAVEFORM_DECIMATION: usize = 256;
const DISPLAY_LATENCY_POINTS: f32 = 8.0;
const GRAPH_EDGE_INSET: f32 = 8.0;
const MIN_DB: f32 = -60.0;
const MAX_DB: f32 = 0.0;

pub trait PeakHistory: Send + Sync + 'static {
    fn input_peak_sample(&self, channel: usize, index: usize) -> f32;
    fn output_peak_sample(&self, channel: usize, index: usize) -> f32;
    fn reduction_sample(&self, channel: usize, index: usize) -> f32;
}

impl PeakHistory for bus::PeakHistoryData {
    fn input_peak_sample(&self, channel: usize, index: usize) -> f32 {
        self.input_peaks[channel.min(1)][index]
    }

    fn output_peak_sample(&self, channel: usize, index: usize) -> f32 {
        self.output_peaks[channel.min(1)][index]
    }

    fn reduction_sample(&self, channel: usize, index: usize) -> f32 {
        self.reduction[channel.min(1)][index]
    }
}

pub struct SharedPeakHistory {
    peak_write_index: AtomicU64,
    peak_write_position: AtomicF32,
    input_peak_samples_left: [AtomicF32; WAVEFORM_POINTS],
    input_peak_samples_right: [AtomicF32; WAVEFORM_POINTS],
    output_peak_samples_left: [AtomicF32; WAVEFORM_POINTS],
    output_peak_samples_right: [AtomicF32; WAVEFORM_POINTS],
    reduction_samples_left: [AtomicF32; WAVEFORM_POINTS],
    reduction_samples_right: [AtomicF32; WAVEFORM_POINTS],
    input_level_left_db: AtomicF32,
    input_level_right_db: AtomicF32,
    output_level_left_db: AtomicF32,
    output_level_right_db: AtomicF32,
}

impl Default for SharedPeakHistory {
    fn default() -> Self {
        Self {
            peak_write_index: AtomicU64::new(0),
            peak_write_position: AtomicF32::new(0.0),
            input_peak_samples_left: std::array::from_fn(|_| AtomicF32::new(0.0)),
            input_peak_samples_right: std::array::from_fn(|_| AtomicF32::new(0.0)),
            output_peak_samples_left: std::array::from_fn(|_| AtomicF32::new(0.0)),
            output_peak_samples_right: std::array::from_fn(|_| AtomicF32::new(0.0)),
            reduction_samples_left: std::array::from_fn(|_| AtomicF32::new(0.0)),
            reduction_samples_right: std::array::from_fn(|_| AtomicF32::new(0.0)),
            input_level_left_db: AtomicF32::new(-90.0),
            input_level_right_db: AtomicF32::new(-90.0),
            output_level_left_db: AtomicF32::new(-90.0),
            output_level_right_db: AtomicF32::new(-90.0),
        }
    }
}

impl fmt::Debug for SharedPeakHistory {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SharedPeakHistory")
            .finish_non_exhaustive()
    }
}

impl SharedPeakHistory {
    pub fn display_timing(&self, sample_rate: f64) -> (f32, f32) {
        (
            self.peak_write_position.load(Ordering::Acquire),
            (sample_rate as f32 / WAVEFORM_DECIMATION as f32).max(1.0),
        )
    }

    pub fn input_levels_db(&self) -> [f32; 2] {
        [
            self.input_level_left_db.load(Ordering::Relaxed),
            self.input_level_right_db.load(Ordering::Relaxed),
        ]
    }

    pub fn output_levels_db(&self) -> [f32; 2] {
        [
            self.output_level_left_db.load(Ordering::Relaxed),
            self.output_level_right_db.load(Ordering::Relaxed),
        ]
    }

    pub fn set_input_levels_db(&self, left: f32, right: f32) {
        self.input_level_left_db
            .store(left.clamp(-90.0, 20.0), Ordering::Relaxed);
        self.input_level_right_db
            .store(right.clamp(-90.0, 20.0), Ordering::Relaxed);
    }

    pub fn set_output_levels_db(&self, left: f32, right: f32) {
        self.output_level_left_db
            .store(left.clamp(-90.0, 20.0), Ordering::Relaxed);
        self.output_level_right_db
            .store(right.clamp(-90.0, 20.0), Ordering::Relaxed);
    }

    pub fn push_display_sample(
        &self,
        input_left: f32,
        input_right: f32,
        output_left: f32,
        output_right: f32,
        reduction_left: f32,
        reduction_right: f32,
    ) {
        let index = self.peak_write_index.fetch_add(1, Ordering::AcqRel) as usize;
        let index = index % WAVEFORM_POINTS;
        self.input_peak_samples_left[index].store(input_left.clamp(0.0, 1.2), Ordering::Release);
        self.input_peak_samples_right[index].store(input_right.clamp(0.0, 1.2), Ordering::Release);
        self.output_peak_samples_left[index].store(output_left.clamp(0.0, 1.2), Ordering::Release);
        self.output_peak_samples_right[index]
            .store(output_right.clamp(0.0, 1.2), Ordering::Release);
        self.reduction_samples_left[index]
            .store(reduction_left.clamp(0.0, 60.0), Ordering::Release);
        self.reduction_samples_right[index]
            .store(reduction_right.clamp(0.0, 60.0), Ordering::Release);
    }

    pub fn update_write_position(&self, peak_counter: usize) {
        let written = peak_counter as f32 / WAVEFORM_DECIMATION as f32;
        let write_count = self.peak_write_index.load(Ordering::Acquire);
        let latest_written = write_count.saturating_sub(1) as f32;
        self.peak_write_position
            .store(latest_written + written, Ordering::Release);
    }

    pub fn snapshot(&self) -> bus::PeakHistoryData {
        bus::PeakHistoryData {
            write_index: self.peak_write_index.load(Ordering::Acquire),
            write_position: self.peak_write_position.load(Ordering::Acquire),
            _padding: 0,
            input_peaks: std::array::from_fn(|channel| {
                std::array::from_fn(|index| self.input_peak_sample(channel, index))
            }),
            output_peaks: std::array::from_fn(|channel| {
                std::array::from_fn(|index| self.output_peak_sample(channel, index))
            }),
            reduction: std::array::from_fn(|channel| {
                std::array::from_fn(|index| self.reduction_sample(channel, index))
            }),
            input_levels: self.input_levels_db(),
            output_levels: self.output_levels_db(),
        }
    }
}

impl PeakHistory for SharedPeakHistory {
    fn input_peak_sample(&self, channel: usize, index: usize) -> f32 {
        match channel {
            0 => self.input_peak_samples_left[index].load(Ordering::Acquire),
            _ => self.input_peak_samples_right[index].load(Ordering::Acquire),
        }
    }

    fn output_peak_sample(&self, channel: usize, index: usize) -> f32 {
        match channel {
            0 => self.output_peak_samples_left[index].load(Ordering::Acquire),
            _ => self.output_peak_samples_right[index].load(Ordering::Acquire),
        }
    }

    fn reduction_sample(&self, channel: usize, index: usize) -> f32 {
        match channel {
            0 => self.reduction_samples_left[index].load(Ordering::Acquire),
            _ => self.reduction_samples_right[index].load(Ordering::Acquire),
        }
    }
}

#[derive(Clone)]
pub struct PeakHistoryWidget {
    shared: Arc<dyn PeakHistory>,
    visual_write_position: f32,
    show_original: bool,
    show_processed: bool,
    stereo: bool,
}

impl PeakHistoryWidget {
    pub fn new(
        shared: Arc<dyn PeakHistory>,
        visual_write_position: f32,
        show_original: bool,
        show_processed: bool,
        stereo: bool,
    ) -> Self {
        Self {
            shared,
            visual_write_position,
            show_original,
            show_processed,
            stereo,
        }
    }

    pub fn view<Message: 'static>(self) -> Element<'static, Message> {
        canvas(self).width(Length::Fill).height(Length::Fill).into()
    }

    fn peak_to_y(peak: f32, bounds: Rectangle) -> f32 {
        let db = if peak > 0.0 {
            20.0 * peak.log10()
        } else {
            MIN_DB
        }
        .clamp(MIN_DB, MAX_DB);
        let t = (db - MIN_DB) / (MAX_DB - MIN_DB);
        bounds.y + (1.0 - t) * bounds.height
    }

    fn reduction_to_y(reduction_db: f32, bounds: Rectangle) -> f32 {
        let t = (reduction_db / -MIN_DB).clamp(0.0, 1.0);
        bounds.y + t * bounds.height
    }

    fn ring_index(sample_index: i64) -> usize {
        sample_index.rem_euclid(WAVEFORM_POINTS as i64) as usize
    }

    fn point_spacing(bounds: Rectangle) -> f32 {
        bounds.width / WAVEFORM_POINTS.saturating_sub(1).max(1) as f32
    }

    fn background_color() -> Color {
        Color::from_rgb(0.098, 0.098, 0.106)
    }

    fn bucket_to_x(bucket_index: f32, visual_write_position: f32, bounds: Rectangle) -> f32 {
        let spacing = Self::point_spacing(bounds);
        let distance_from_playhead = visual_write_position - bucket_index;
        bounds.x + bounds.width - distance_from_playhead * spacing
    }

    fn bucket_range(visual_write_position: f32) -> (i64, i64) {
        let newest_bucket = visual_write_position.floor() as i64 + 1;
        let oldest_bucket = (newest_bucket - WAVEFORM_POINTS as i64 - 1).max(0);
        (oldest_bucket, newest_bucket)
    }

    fn bucket_stride(visual_write_position: f32, bounds: Rectangle) -> i64 {
        let (oldest_bucket, newest_bucket) = Self::bucket_range(visual_write_position);
        let bucket_count = (newest_bucket - oldest_bucket + 1).max(1) as usize;
        let point_budget = (bounds.width.ceil() as usize).max(2);
        bucket_count.div_ceil(point_budget).max(1) as i64
    }

    fn peak_points(
        load_peak: &impl Fn(usize) -> f32,
        visual_write_position: f32,
        bounds: Rectangle,
    ) -> Vec<Point> {
        let (oldest_bucket, newest_bucket) = Self::bucket_range(visual_write_position);
        let stride = Self::bucket_stride(visual_write_position, bounds);
        let capacity = ((newest_bucket - oldest_bucket + stride) / stride).max(1) as usize;
        let mut points = Vec::with_capacity(capacity);
        let mut bucket = oldest_bucket;
        while bucket <= newest_bucket {
            let end_bucket = (bucket + stride - 1).min(newest_bucket);
            let mut peak = 0.0_f32;
            for i in bucket..=end_bucket {
                peak = peak.max(load_peak(Self::ring_index(i)));
            }
            let center_bucket = (bucket + end_bucket) as f32 * 0.5;
            points.push(Point::new(
                Self::bucket_to_x(center_bucket, visual_write_position, bounds),
                Self::peak_to_y(peak, bounds),
            ));
            bucket = end_bucket + 1;
        }
        points
    }

    fn reduction_points(
        load_reduction: &impl Fn(usize) -> f32,
        visual_write_position: f32,
        bounds: Rectangle,
    ) -> Vec<Point> {
        let (oldest_bucket, newest_bucket) = Self::bucket_range(visual_write_position);
        let stride = Self::bucket_stride(visual_write_position, bounds);
        let capacity = ((newest_bucket - oldest_bucket + stride) / stride).max(1) as usize;
        let mut points = Vec::with_capacity(capacity);
        let mut bucket = oldest_bucket;
        while bucket <= newest_bucket {
            let end_bucket = (bucket + stride - 1).min(newest_bucket);
            let mut reduction_db = 0.0_f32;
            for i in bucket..=end_bucket {
                reduction_db = reduction_db.max(load_reduction(Self::ring_index(i)));
            }
            let center_bucket = (bucket + end_bucket) as f32 * 0.5;
            points.push(Point::new(
                Self::bucket_to_x(center_bucket, visual_write_position, bounds),
                Self::reduction_to_y(reduction_db, bounds),
            ));
            bucket = end_bucket + 1;
        }
        points
    }

    fn draw_peak_points(points: &[Point], builder: &mut canvas::path::Builder) {
        let Some(&first) = points.first() else {
            return;
        };
        builder.move_to(first);
        for &point in &points[1..] {
            builder.line_to(point);
        }
    }

    fn draw_step_points(points: &[Point], builder: &mut canvas::path::Builder) {
        let Some(&first) = points.first() else {
            return;
        };
        builder.move_to(first);
        for pair in points.windows(2) {
            let previous = pair[0];
            let next = pair[1];
            builder.line_to(Point::new(next.x, previous.y));
            builder.line_to(next);
        }
    }

    fn peak_path_from_points(points: &[Point]) -> Path {
        Path::new(|builder| Self::draw_peak_points(points, builder))
    }

    fn peak_fill_path_from_points(points: &[Point], bounds: Rectangle) -> Path {
        Path::new(|builder| {
            Self::draw_peak_points(points, builder);
            let Some(first) = points.first() else {
                return;
            };
            let Some(last) = points.last() else {
                return;
            };
            let baseline = bounds.y + bounds.height;
            builder.line_to(Point::new(last.x, baseline));
            builder.line_to(Point::new(first.x, baseline));
            builder.close();
        })
    }

    fn reduction_path_from_points(points: &[Point]) -> Path {
        Path::new(|builder| Self::draw_step_points(points, builder))
    }

    fn reduction_fill_path_from_points(points: &[Point], bounds: Rectangle) -> Path {
        Path::new(|builder| {
            Self::draw_step_points(points, builder);
            let Some(first) = points.first() else {
                return;
            };
            let Some(last) = points.last() else {
                return;
            };
            builder.line_to(Point::new(last.x, bounds.y));
            builder.line_to(Point::new(first.x, bounds.y));
            builder.close();
        })
    }

    fn draw_overlay(&self, frame: &mut Frame, bounds: Rectangle, graph_inset: f32) {
        let right_mask_x = (bounds.width - graph_inset).max(0.0);
        for mask in [
            Path::rectangle(
                Point::new(0.0, 0.0),
                maolan_baseview::iced::Size::new(graph_inset, bounds.height),
            ),
            Path::rectangle(
                Point::new(right_mask_x, 0.0),
                maolan_baseview::iced::Size::new(graph_inset, bounds.height),
            ),
        ] {
            frame.fill(&mask, Self::background_color());
        }

        for db in [MIN_DB, -45.0, -30.0, -15.0, MAX_DB] {
            let y = Self::peak_to_y(10.0_f32.powf(db / 20.0), bounds);
            let line = Path::line(Point::new(0.0, y), Point::new(bounds.width, y));
            let color = if db == MAX_DB {
                Color::from_rgba(0.85, 0.87, 0.90, 0.28)
            } else {
                Color::from_rgba(0.72, 0.76, 0.82, 0.12)
            };
            frame.stroke(&line, Stroke::default().with_color(color).with_width(1.0));
        }

        for i in 1..8 {
            let x = bounds.width * i as f32 / 8.0;
            let line = Path::line(Point::new(x, 0.0), Point::new(x, bounds.height));
            frame.stroke(
                &line,
                Stroke::default()
                    .with_color(Color::from_rgba(0.72, 0.76, 0.82, 0.10))
                    .with_width(1.0),
            );
        }
    }
}

impl<Message> Program<Message> for PeakHistoryWidget {
    type State = ();

    fn draw(
        &self,
        _state: &Self::State,
        renderer: &Renderer,
        _theme: &Theme,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Vec<Geometry> {
        let local_bounds = Rectangle {
            x: 0.0,
            y: 0.0,
            width: bounds.width,
            height: bounds.height,
        };
        let graph_inset = GRAPH_EDGE_INSET.min(bounds.width * 0.25);
        let graph_bounds = Rectangle {
            x: graph_inset,
            y: 0.0,
            width: (bounds.width - graph_inset * 2.0).max(1.0),
            height: bounds.height,
        };
        let mut frame = Frame::new(renderer, bounds.size());
        frame.fill(
            &Path::rectangle(Point::new(0.0, 0.0), bounds.size()),
            Self::background_color(),
        );

        let channels = if self.stereo { 2 } else { 1 };
        for channel in 0..channels {
            let load_reduction = |index| self.shared.reduction_sample(channel, index);
            let points = Self::reduction_points(
                &load_reduction,
                self.visual_write_position - DISPLAY_LATENCY_POINTS,
                graph_bounds,
            );
            let fill = Self::reduction_fill_path_from_points(&points, graph_bounds);
            frame.fill(&fill, Color::from_rgba(1.0, 0.16, 0.12, 0.08));
            let line = Self::reduction_path_from_points(&points);
            frame.stroke(
                &line,
                Stroke::default()
                    .with_color(Color::from_rgba(1.0, 0.18, 0.14, 0.46))
                    .with_width(1.2),
            );
        }

        if self.show_original {
            for channel in 0..channels {
                let load_peak = |index| self.shared.input_peak_sample(channel, index);
                let points = Self::peak_points(
                    &load_peak,
                    self.visual_write_position - DISPLAY_LATENCY_POINTS,
                    graph_bounds,
                );
                let fill = Self::peak_fill_path_from_points(&points, graph_bounds);
                frame.fill(&fill, Color::from_rgba(0.72, 0.74, 0.78, 0.05));
                let line = Self::peak_path_from_points(&points);
                frame.stroke(
                    &line,
                    Stroke::default()
                        .with_color(Color::from_rgba(0.78, 0.80, 0.84, 0.34))
                        .with_width(1.2),
                );
            }
        }

        if self.show_processed {
            for channel in 0..channels {
                let load_peak = |index| self.shared.output_peak_sample(channel, index);
                let points = Self::peak_points(
                    &load_peak,
                    self.visual_write_position - DISPLAY_LATENCY_POINTS,
                    graph_bounds,
                );
                let fill = Self::peak_fill_path_from_points(&points, graph_bounds);
                frame.fill(&fill, Color::from_rgba(0.48, 0.50, 0.55, 0.05));
                let line = Self::peak_path_from_points(&points);
                frame.stroke(
                    &line,
                    Stroke::default()
                        .with_color(Color::from_rgba(0.56, 0.58, 0.64, 0.30))
                        .with_width(1.2),
                );
            }
        }
        self.draw_overlay(&mut frame, local_bounds, graph_inset);
        vec![frame.into_geometry()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_history_records_peaks_reduction_and_levels() {
        let history = SharedPeakHistory::default();
        history.push_display_sample(0.25, 0.5, 0.125, 0.25, 6.0, 3.0);
        history.set_input_levels_db(-12.0, -18.0);
        history.set_output_levels_db(-6.0, -9.0);

        assert_eq!(history.input_peak_sample(0, 0), 0.25);
        assert_eq!(history.input_peak_sample(1, 0), 0.5);
        assert_eq!(history.output_peak_sample(0, 0), 0.125);
        assert_eq!(history.output_peak_sample(1, 0), 0.25);
        assert_eq!(history.reduction_sample(0, 0), 6.0);
        assert_eq!(history.reduction_sample(1, 0), 3.0);
        assert_eq!(history.input_levels_db(), [-12.0, -18.0]);
        assert_eq!(history.output_levels_db(), [-6.0, -9.0]);

        let snapshot = history.snapshot();
        assert_eq!(snapshot.input_peak_sample(0, 0), 0.25);
        assert_eq!(snapshot.input_peak_sample(1, 0), 0.5);
        assert_eq!(snapshot.output_peak_sample(0, 0), 0.125);
        assert_eq!(snapshot.output_peak_sample(1, 0), 0.25);
        assert_eq!(snapshot.reduction_sample(0, 0), 6.0);
        assert_eq!(snapshot.reduction_sample(1, 0), 3.0);
        assert_eq!(snapshot.input_levels, [-12.0, -18.0]);
        assert_eq!(snapshot.output_levels, [-6.0, -9.0]);
    }
}
