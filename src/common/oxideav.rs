use oxideav_core::{
    AudioFrame, CodecId, CodecParameters, Decoder, Demuxer, Frame, MediaType, Packet,
    RuntimeContext, SampleFormat, StreamInfo, TimeBase,
};
use std::{fs::File, io, path::Path};

const MP3_DECODER_DELAY_SAMPLES: u64 = 529;

type OpenedDemuxer = (Box<dyn Demuxer>, Option<(u32, i64)>);
type OxideavStreamParts = (
    Box<dyn Demuxer>,
    Box<dyn Decoder>,
    u32,
    CodecParameters,
    Option<GaplessTrim>,
);

#[derive(Default)]
struct GaplessTrim {
    skip_samples: u64,
    remaining_samples: Option<u64>,
}

impl GaplessTrim {
    fn append(&mut self, samples: Vec<f32>, out: &mut Vec<f32>) {
        let skip = self.skip_samples.min(samples.len() as u64) as usize;
        self.skip_samples -= skip as u64;
        let samples = &samples[skip..];
        let count = self.remaining_samples.map_or(samples.len(), |remaining| {
            remaining.min(samples.len() as u64) as usize
        });
        out.extend_from_slice(&samples[..count]);
        if let Some(remaining) = &mut self.remaining_samples {
            *remaining -= count as u64;
        }
    }
}

fn oxideav_err_to_io(error: oxideav_core::Error) -> io::Error {
    io::Error::other(format!("OxideAV error: {error}"))
}

fn runtime() -> RuntimeContext {
    let mut ctx = RuntimeContext::new();
    oxideav_basic::register(&mut ctx);
    oxideav_flac::register(&mut ctx);
    oxideav_mp3::register(&mut ctx);
    oxideav_ogg::register(&mut ctx);
    oxideav_vorbis::register(&mut ctx);
    oxideav_aac::register(&mut ctx);
    oxideav_mp4::register(&mut ctx);
    ctx
}

fn open_demuxer(path: &Path) -> io::Result<OpenedDemuxer> {
    let ctx = runtime();
    let mut input: Box<dyn oxideav_core::ReadSeek> = Box::new(File::open(path)?);
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    if extension.as_deref() == Some("aac") {
        return Ok((Box::new(AdtsDemuxer::open(input)?), None));
    }
    let container = ctx
        .containers
        .probe_input(&mut *input, extension.as_deref())
        .map_err(oxideav_err_to_io)?;
    if container == "mp3" {
        let demuxer = oxideav_mp3::demuxer::Mp3Demuxer::open(input).map_err(oxideav_err_to_io)?;
        let gapless = demuxer.encoder_delay_samples().and_then(|delay| {
            demuxer
                .trimmed_duration_samples()
                .map(|frames| (delay, frames))
        });
        return Ok((Box::new(demuxer), gapless));
    }
    let demuxer = ctx
        .containers
        .open_demuxer(&container, input, &ctx.codecs)
        .map_err(oxideav_err_to_io)?;
    Ok((demuxer, None))
}

fn first_audio_stream(demuxer: &dyn Demuxer) -> io::Result<(u32, StreamInfo)> {
    demuxer
        .streams()
        .iter()
        .find(|stream| stream.params.media_type == MediaType::Audio)
        .map(|stream| (stream.index, stream.clone()))
        .ok_or_else(|| io::Error::other("no usable audio track"))
}

fn open_decoder(path: &Path) -> io::Result<OxideavStreamParts> {
    let ctx = runtime();
    let (mut demuxer, mp3_gapless) = open_demuxer(path)?;
    let (stream_index, stream) = first_audio_stream(&*demuxer)?;
    let decoder = ctx
        .codecs
        .first_decoder(&stream.params)
        .map_err(oxideav_err_to_io)?;
    let decoder = if stream.params.codec_id.as_str() == "aac" && !stream.params.extradata.is_empty()
    {
        let (config, _) = oxideav_aac::asc::AudioSpecificConfig::parse(&stream.params.extradata)
            .map_err(|error| io::Error::other(format!("invalid AAC configuration: {error}")))?;
        Box::new(RawAacDecoder::new(decoder, config)) as Box<dyn Decoder>
    } else {
        decoder
    };
    let channels = u64::from(stream.params.channels.unwrap_or(1).max(1));
    let trim = mp3_gapless.map(|(encoder_delay, trimmed_frames)| GaplessTrim {
        skip_samples: (u64::from(encoder_delay) + MP3_DECODER_DELAY_SAMPLES) * channels,
        remaining_samples: Some(trimmed_frames.max(0) as u64 * channels),
    });
    demuxer.set_active_streams(std::slice::from_ref(&stream_index));
    Ok((demuxer, decoder, stream_index, stream.params, trim))
}

pub(crate) fn probe(path: &Path) -> io::Result<(usize, u32)> {
    let (demuxer, _) = open_demuxer(path)?;
    let (_, stream) = first_audio_stream(&*demuxer)?;
    let channels = stream.params.channels.unwrap_or(0) as usize;
    let sample_rate = stream
        .params
        .sample_rate
        .ok_or_else(|| io::Error::other("audio stream has no sample rate"))?;
    if channels == 0 {
        return Err(io::Error::other("audio stream has no channels"));
    }
    Ok((channels, sample_rate))
}

pub(crate) fn decode(path: &Path) -> io::Result<(Vec<f32>, usize, u32)> {
    let (mut demuxer, mut decoder, stream_index, params, trim) = open_decoder(path)?;
    let channels = params.channels.unwrap_or(1).max(1) as usize;
    let sample_rate = params.sample_rate.unwrap_or(48_000);
    let mut trim = trim.unwrap_or_default();
    let mut samples = Vec::new();
    loop {
        match demuxer.next_packet() {
            Ok(packet) => {
                if packet.stream_index != stream_index {
                    continue;
                }
                decoder.send_packet(&packet).map_err(oxideav_err_to_io)?;
                drain_decoder_frames(&mut *decoder, &params, &mut trim, &mut samples)?;
            }
            Err(oxideav_core::Error::Eof) => break,
            Err(error) => return Err(oxideav_err_to_io(error)),
        }
    }
    decoder.flush().map_err(oxideav_err_to_io)?;
    drain_decoder_frames(&mut *decoder, &params, &mut trim, &mut samples)?;
    if samples.is_empty() {
        return Err(io::Error::other("no samples decoded"));
    }
    Ok((samples, channels, sample_rate))
}

fn drain_decoder_frames(
    decoder: &mut dyn Decoder,
    stream_params: &CodecParameters,
    trim: &mut GaplessTrim,
    out: &mut Vec<f32>,
) -> io::Result<()> {
    loop {
        let output = decoder.output_params();
        let params = output.as_ref().unwrap_or(stream_params);
        let format = params
            .sample_format
            .unwrap_or(match decoder.codec_id().as_str() {
                "vorbis" => oxideav_vorbis::decoder::OUTPUT_SAMPLE_FORMAT,
                _ => SampleFormat::S16,
            });
        let channels = params.channels.unwrap_or(1).max(1) as usize;
        match decoder.receive_frame() {
            Ok(Frame::Audio(frame)) => {
                trim.append(unpack_audio_frame(&frame, format, channels)?, out);
            }
            Ok(_) => {}
            Err(oxideav_core::Error::NeedMore) | Err(oxideav_core::Error::Eof) => return Ok(()),
            Err(error) => return Err(oxideav_err_to_io(error)),
        }
    }
}

fn unpack_audio_frame(
    frame: &AudioFrame,
    format: SampleFormat,
    channels: usize,
) -> io::Result<Vec<f32>> {
    let bytes_per_sample = format.bytes_per_sample();
    if channels == 0 || frame.samples == 0 {
        return Ok(Vec::new());
    }
    let total = frame
        .samples
        .checked_mul(channels as u32)
        .ok_or_else(|| io::Error::other("OxideAV frame sample count overflow"))?
        as usize;
    let mut out = Vec::with_capacity(total);
    let planar = frame.data.len() >= channels && frame.data.len() > 1;
    if planar {
        for i in 0..frame.samples as usize {
            for plane in frame.data.iter().take(channels) {
                let start = i * bytes_per_sample;
                let end = start + bytes_per_sample;
                if end > plane.len() {
                    return Err(io::Error::other("OxideAV frame plane is truncated"));
                }
                out.push(sample_bytes_to_f32(&plane[start..end], format)?);
            }
        }
    } else {
        let plane = frame
            .data
            .first()
            .ok_or_else(|| io::Error::other("OxideAV packed frame has no plane"))?;
        if plane.len() < total * bytes_per_sample {
            return Err(io::Error::other("OxideAV frame plane is truncated"));
        }
        for chunk in plane[..total * bytes_per_sample].chunks_exact(bytes_per_sample) {
            out.push(sample_bytes_to_f32(chunk, format)?);
        }
    }
    Ok(out)
}

fn sample_bytes_to_f32(bytes: &[u8], format: SampleFormat) -> io::Result<f32> {
    let sample =
        match format {
            SampleFormat::U8 | SampleFormat::U8P => (bytes[0] as f32 - 128.0) / 128.0,
            SampleFormat::S8 => bytes[0] as i8 as f32 / i8::MAX as f32,
            SampleFormat::S16 | SampleFormat::S16P => {
                f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / f32::from(i16::MAX)
            }
            SampleFormat::S24 => {
                let value = i32::from_le_bytes([
                    bytes[0],
                    bytes[1],
                    bytes[2],
                    if bytes[2] & 0x80 != 0 { 0xff } else { 0 },
                ]);
                value as f32 / 8_388_607.0
            }
            SampleFormat::S32 | SampleFormat::S32P => {
                i32::from_le_bytes(bytes.try_into().map_err(|_| {
                    io::Error::other("OxideAV frame contains a truncated S32 sample")
                })?) as f32
                    / i32::MAX as f32
            }
            SampleFormat::F32 | SampleFormat::F32P => {
                f32::from_le_bytes(bytes.try_into().map_err(|_| {
                    io::Error::other("OxideAV frame contains a truncated F32 sample")
                })?)
            }
            SampleFormat::F64 | SampleFormat::F64P => {
                f64::from_le_bytes(bytes.try_into().map_err(|_| {
                    io::Error::other("OxideAV frame contains a truncated F64 sample")
                })?) as f32
            }
            _ => {
                return Err(io::Error::other(format!(
                    "unsupported OxideAV sample format {format:?}"
                )));
            }
        };
    Ok(sample)
}

struct AdtsDemuxer {
    input: Box<dyn oxideav_core::ReadSeek>,
    streams: Vec<StreamInfo>,
    next: Option<Packet>,
    next_pts: i64,
}

impl AdtsDemuxer {
    fn open(mut input: Box<dyn oxideav_core::ReadSeek>) -> io::Result<Self> {
        let (packet, params) = Self::read_packet(&mut input, 0)?;
        let stream = StreamInfo {
            index: 0,
            time_base: TimeBase::new(1, params.sample_rate.unwrap_or(44_100) as i64),
            duration: None,
            start_time: Some(0),
            params,
        };
        Ok(Self {
            input,
            streams: vec![stream],
            next: Some(packet),
            next_pts: 1_024,
        })
    }

    fn read_packet(
        input: &mut dyn oxideav_core::ReadSeek,
        pts: i64,
    ) -> io::Result<(Packet, CodecParameters)> {
        let mut header = [0_u8; 7];
        input.read_exact(&mut header)?;
        let (adts, _) = oxideav_aac::adts::AdtsHeader::parse(&header)
            .map_err(|error| io::Error::other(format!("invalid ADTS header: {error}")))?;
        let mut data = vec![0_u8; adts.aac_frame_length as usize];
        data[..7].copy_from_slice(&header);
        input.read_exact(&mut data[7..])?;
        let mut params = CodecParameters::audio(CodecId::new("aac"));
        params.media_type = MediaType::Audio;
        params.channels = Some(u16::from(adts.channel_configuration.max(1)));
        params.sample_rate = Some(adts.sample_rate());
        params.sample_format = Some(SampleFormat::S16);
        let mut packet = Packet::new(0, TimeBase::new(1, adts.sample_rate() as i64), data);
        packet.pts = Some(pts);
        packet.dts = Some(pts);
        packet.duration = Some(1_024 * i64::from(adts.number_of_raw_data_blocks_in_frame));
        packet.flags.keyframe = true;
        Ok((packet, params))
    }
}

impl Demuxer for AdtsDemuxer {
    fn format_name(&self) -> &str {
        "adts"
    }

    fn streams(&self) -> &[StreamInfo] {
        &self.streams
    }

    fn next_packet(&mut self) -> oxideav_core::Result<Packet> {
        if let Some(packet) = self.next.take() {
            return Ok(packet);
        }
        match Self::read_packet(&mut *self.input, self.next_pts) {
            Ok((packet, _)) => {
                self.next_pts += packet.duration.unwrap_or(1_024);
                Ok(packet)
            }
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                Err(oxideav_core::Error::Eof)
            }
            Err(error) => Err(oxideav_core::Error::other(error.to_string())),
        }
    }
}

struct RawAacDecoder {
    inner: Box<dyn Decoder>,
    config: oxideav_aac::asc::AudioSpecificConfig,
}

impl RawAacDecoder {
    fn new(inner: Box<dyn Decoder>, config: oxideav_aac::asc::AudioSpecificConfig) -> Self {
        Self { inner, config }
    }
}

impl Decoder for RawAacDecoder {
    fn codec_id(&self) -> &CodecId {
        self.inner.codec_id()
    }

    fn send_packet(&mut self, packet: &Packet) -> oxideav_core::Result<()> {
        if !(1..=4).contains(&self.config.aot) {
            return Err(oxideav_core::Error::unsupported(format!(
                "AAC object type {} cannot be carried in ADTS",
                self.config.aot
            )));
        }
        let frame_length = packet.data.len().saturating_add(7);
        let header = oxideav_aac::adts::AdtsHeader {
            mpeg_version_mpeg2: false,
            protection_absent: true,
            profile: self.config.aot - 1,
            sampling_frequency_index: self.config.sampling_frequency_index,
            channel_configuration: self.config.channel_configuration,
            aac_frame_length: u16::try_from(frame_length)
                .map_err(|_| oxideav_core::Error::invalid("AAC access unit is too large"))?,
            adts_buffer_fullness: 0x7ff,
            number_of_raw_data_blocks_in_frame: 1,
        };
        let mut framed = Vec::with_capacity(frame_length);
        framed.extend_from_slice(
            &header
                .write()
                .map_err(|error| oxideav_core::Error::other(error.to_string()))?,
        );
        framed.extend_from_slice(&packet.data);
        let mut packet = packet.clone();
        packet.data = framed;
        self.inner.send_packet(&packet)
    }

    fn receive_frame(&mut self) -> oxideav_core::Result<Frame> {
        self.inner.receive_frame()
    }

    fn flush(&mut self) -> oxideav_core::Result<()> {
        self.inner.flush()
    }

    fn reset(&mut self) -> oxideav_core::Result<()> {
        self.inner.reset()
    }

    fn output_params(&self) -> Option<CodecParameters> {
        self.inner.output_params()
    }

    fn output_params_generation(&self) -> u64 {
        self.inner.output_params_generation()
    }
}
