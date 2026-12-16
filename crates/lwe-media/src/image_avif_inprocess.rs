// Included by `image.rs` when the `video-ffmpeg` feature is enabled.
//
// AVIF stills are ordinary AV1 images in an ISO-BMFF container. FFmpeg parses
// both the colour and alpha streams, so the still decodes in-process with no
// child process and no `ffmpeg.exe` on PATH. When an alpha stream is present
// its luminance becomes the alpha channel, matching the subprocess path's
// `alphamerge` filter.

use ffmpeg_next as ffmpeg;

/// One decoder kept while demuxing an AVIF container.
struct AvifDecoderState {
    index: usize,
    decoder: ffmpeg::decoder::Video,
    frame: Option<ffmpeg::util::frame::video::Video>,
}

impl AvifDecoderState {
    fn new(index: usize, parameters: ffmpeg::codec::Parameters) -> Result<Self, MediaError> {
        let context = ffmpeg::codec::context::Context::from_parameters(parameters)
            .map_err(|error| MediaError::Decode(format!("avif context: {error}")))?;
        let decoder = context
            .decoder()
            .video()
            .map_err(|error| MediaError::Decode(format!("avif decoder: {error}")))?;
        Ok(Self {
            index,
            decoder,
            frame: None,
        })
    }

    fn drain_first_frame(&mut self) -> Result<(), MediaError> {
        while self.frame.is_none() {
            let mut frame = ffmpeg::util::frame::video::Video::empty();
            match self.decoder.receive_frame(&mut frame) {
                Ok(()) => self.frame = Some(frame),
                Err(ffmpeg::Error::Eof) => break,
                Err(ffmpeg::Error::Other { errno }) if errno == ffmpeg::ffi::EAGAIN => break,
                Err(error) => {
                    return Err(MediaError::Decode(format!("decoding avif frame: {error}")));
                }
            }
        }
        Ok(())
    }
}

/// Decode a still AVIF into tightly packed RGBA8 in-process.
fn decode_avif(path: &Path) -> Result<(u32, u32, Vec<u8>), MediaError> {
    ffmpeg::init().map_err(|error| MediaError::Decode(format!("ffmpeg init: {error}")))?;
    let mut input = ffmpeg::format::input(path)
        .map_err(|error| MediaError::Decode(format!("opening {}: {error}", path.display())))?;

    let mut streams = Vec::new();
    for stream in input.streams() {
        if stream.parameters().medium() != ffmpeg::media::Type::Video {
            continue;
        }
        let title = stream.metadata().get("title").map(str::to_owned);
        streams.push((stream.index(), title, stream.parameters()));
    }
    let Some((primary_index, _, primary_parameters)) = streams.first().cloned() else {
        return Err(MediaError::Unsupported(format!(
            "no image stream in {}",
            path.display()
        )));
    };
    let alpha = streams
        .iter()
        .skip(1)
        .find(|(_, title, _)| {
            title
                .as_deref()
                .is_some_and(|title| title.eq_ignore_ascii_case("alpha"))
        })
        .or_else(|| streams.get(1))
        .cloned();

    let mut states = vec![AvifDecoderState::new(primary_index, primary_parameters)?];
    if let Some((alpha_index, _, alpha_parameters)) = alpha {
        states.push(AvifDecoderState::new(alpha_index, alpha_parameters)?);
    }

    for (stream, packet) in input.packets() {
        let index = stream.index();
        if let Some(state) = states.iter_mut().find(|state| state.index == index) {
            if state.frame.is_some() {
                continue;
            }
            // A failed send on a still image is not fatal by itself: draining
            // in the next step reports whether a frame was produced.
            let _ = state.decoder.send_packet(&packet);
            state.drain_first_frame()?;
        }
        if states.iter().all(|state| state.frame.is_some()) {
            break;
        }
    }
    for state in &mut states {
        if state.frame.is_none() {
            let _ = state.decoder.send_eof();
            state.drain_first_frame()?;
        }
    }

    let primary = states[0].frame.as_ref().ok_or_else(|| {
        MediaError::Decode(format!("decoding {} produced no image", path.display()))
    })?;
    let (width, height, mut rgba) = avif_frame_to_rgba(primary)?;

    if let Some(alpha) = states.get(1).and_then(|state| state.frame.as_ref()) {
        let (alpha_width, alpha_height, alpha_rgba) = avif_frame_to_rgba(alpha)?;
        if alpha_width == width && alpha_height == height {
            for (pixel, alpha) in rgba.chunks_exact_mut(4).zip(alpha_rgba.chunks_exact(4)) {
                pixel[3] = alpha[0];
            }
        } else {
            let alpha_image =
                ::image::RgbaImage::from_raw(alpha_width, alpha_height, alpha_rgba).ok_or_else(
                    || MediaError::Decode("avif alpha buffer does not match its size".to_owned()),
                )?;
            let resized = ::image::imageops::resize(
                &alpha_image,
                width,
                height,
                ::image::imageops::FilterType::Triangle,
            );
            for (pixel, alpha) in rgba.chunks_exact_mut(4).zip(resized.as_raw().chunks_exact(4)) {
                pixel[3] = alpha[0];
            }
        }
    }

    Ok((width, height, rgba))
}

/// Convert one FFmpeg frame (typically YUV) into tightly packed RGBA8.
///
/// Uses a tiny filter graph rather than `swscale` directly so FFmpeg honours
/// the frame's own colour range and matrix (AVIF stills are often full-range
/// BT.601); the default swscale context assumes limited-range video and shifts
/// colours.
fn avif_frame_to_rgba(
    frame: &ffmpeg::util::frame::video::Video,
) -> Result<(u32, u32, Vec<u8>), MediaError> {
    let width = frame.width();
    let height = frame.height();
    if width == 0 || height == 0 {
        return Err(MediaError::Decode(
            "avif frame has zero dimensions".to_owned(),
        ));
    }
    let format_name = frame
        .format()
        .descriptor()
        .map(|descriptor| descriptor.name())
        .ok_or_else(|| MediaError::Decode("avif frame has an unknown pixel format".to_owned()))?;
    let mut args = format!(
        "video_size={width}x{height}:pix_fmt={format_name}:time_base=1/1:pixel_aspect=1/1"
    );
    if let Some(space) = frame.color_space().name() {
        args.push_str(&format!(":colorspace={space}"));
    }
    if let Some(range) = frame.color_range().name() {
        args.push_str(&format!(":range={range}"));
    }
    let buffer = ffmpeg::filter::find("buffer")
        .ok_or_else(|| MediaError::Decode("ffmpeg filter `buffer` is unavailable".to_owned()))?;
    let buffersink = ffmpeg::filter::find("buffersink")
        .ok_or_else(|| MediaError::Decode("ffmpeg filter `buffersink` is unavailable".to_owned()))?;
    let mut graph = ffmpeg::filter::Graph::new();
    graph
        .add(&buffer, "in", &args)
        .map_err(|error| MediaError::Decode(format!("avif format graph input: {error}")))?;
    graph
        .add(&buffersink, "out", "")
        .map_err(|error| MediaError::Decode(format!("avif format graph output: {error}")))?;
    graph
        .output("in", 0)
        .and_then(|parser| parser.input("out", 0))
        .and_then(|parser| parser.parse("format=rgba"))
        .map_err(|error| MediaError::Decode(format!("avif format graph: {error}")))?;
    graph
        .validate()
        .map_err(|error| MediaError::Decode(format!("avif format graph validation: {error}")))?;
    {
        let mut input = graph
            .get("in")
            .ok_or_else(|| MediaError::Decode("avif format graph has no input".to_owned()))?;
        let mut source = input.source();
        source
            .add(frame)
            .map_err(|error| MediaError::Decode(format!("avif frame feed: {error}")))?;
        source
            .flush()
            .map_err(|error| MediaError::Decode(format!("avif frame flush: {error}")))?;
    }
    let mut output = ffmpeg::util::frame::video::Video::empty();
    let mut sink = graph
        .get("out")
        .ok_or_else(|| MediaError::Decode("avif format graph has no output".to_owned()))?;
    sink.sink()
        .frame(&mut output)
        .map_err(|error| MediaError::Decode(format!("avif colour convert: {error}")))?;
    if output.format() != ffmpeg::util::format::Pixel::RGBA {
        return Err(MediaError::Decode(
            "avif colour conversion did not produce RGBA".to_owned(),
        ));
    }

    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|width| width.checked_mul(4))
        .ok_or_else(|| MediaError::Decode("avif frame is too wide".to_owned()))?;
    let height = usize::try_from(height)
        .map_err(|_| MediaError::Decode("avif frame is too tall".to_owned()))?;
    let capacity = row_bytes
        .checked_mul(height)
        .ok_or_else(|| MediaError::Decode("avif frame is too large".to_owned()))?;
    let stride = output.stride(0);
    let data = output.data(0);
    let mut rgba = Vec::with_capacity(capacity);
    for y in 0..height {
        let start = y
            .checked_mul(stride)
            .ok_or_else(|| MediaError::Decode("avif frame stride overflow".to_owned()))?;
        let end = start
            .checked_add(row_bytes)
            .ok_or_else(|| MediaError::Decode("avif frame row overflow".to_owned()))?;
        let row = data
            .get(start..end)
            .ok_or_else(|| MediaError::Decode("avif frame row outside buffer".to_owned()))?;
        rgba.extend_from_slice(row);
    }
    let height = u32::try_from(height)
        .map_err(|_| MediaError::Decode("avif frame height overflow".to_owned()))?;
    Ok((width, height, rgba))
}