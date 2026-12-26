use crate::history::item_type;
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageDecoder, ImageFormat, ImageReader};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub const MAX_BYTES: usize = 79 * 1024 * 1024;
pub const MAX_PIXELS: u64 = 10_240_000;
const MAX_ANIMATION_FRAMES: usize = 512;
pub const MAX_ANIMATION_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub path: PathBuf,
    pub mime: String,
    pub bytes: usize,
    pub width: u32,
    pub height: u32,
    pub prepared: Option<PathBuf>,
    pub thumbnail: Option<PathBuf>,
}
impl Media {
    pub(crate) fn audio(path: PathBuf, mime: String, bytes: usize) -> Self {
        Self {
            path,
            mime,
            bytes,
            width: 0,
            height: 0,
            prepared: None,
            thumbnail: None,
        }
    }
    pub fn data_url(&self) -> Result<String> {
        data_url(&self.path, &self.mime)
    }
    pub fn description(&self) -> String {
        format!(
            "{} · {} bytes{}",
            self.path.display(),
            self.bytes,
            if self.width == 0 {
                String::new()
            } else {
                format!(" · {} × {}", self.width, self.height)
            }
        )
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Part {
    InputText { text: String },
    RadarMedia { media: Media },
}
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub failed: bool,
    pub cell_id: Option<String>,
    pub parts: Vec<Part>,
}
impl Output {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            parts: vec![Part::InputText { text: text.into() }],
            failed: false,
            cell_id: None,
        }
    }
    pub fn summary(&self) -> String {
        self.parts
            .iter()
            .map(|p| match p {
                Part::InputText { text } => text.clone(),
                Part::RadarMedia { media } => media.description(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn media(&self) -> Vec<Media> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::RadarMedia { media } => Some(media.clone()),
                _ => None,
            })
            .collect()
    }
    pub fn history(&self) -> Value {
        if self
            .parts
            .iter()
            .all(|p| matches!(p, Part::InputText { .. }))
        {
            json!(self.summary())
        } else {
            json!(self.parts)
        }
    }
}

pub struct MediaStore {
    root: PathBuf,
    live: Mutex<bool>,
}
impl MediaStore {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            live: Mutex::new(true),
        }
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub(crate) fn lifecycle(&self) -> std::sync::MutexGuard<'_, bool> {
        self.live.lock().expect("media lifecycle")
    }
    pub(crate) fn while_live<T>(&self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        let live = self.lifecycle();
        if !*live {
            bail!("Session deleted before publication");
        }
        operation()
    }
    pub fn remove(&self) -> Result<()> {
        let mut live = self.live.lock().expect("media lock");
        *live = false;
        remove(&self.root)
    }
    pub(crate) fn save(&self, bytes: &[u8], extension: &str) -> Result<PathBuf> {
        let live = self.live.lock().expect("media lock");
        if !*live {
            bail!("Session deleted; media will not be recreated");
        }
        fs::create_dir_all(&self.root)?;
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700))?;
        let path = self
            .root
            .join(format!("{:x}.{extension}", Sha256::digest(bytes)));
        if !path.exists() {
            crate::store::atomic_write(&path, bytes)?;
        }
        Ok(path)
    }
    pub fn image(&self, bytes: &[u8]) -> Result<Media> {
        let (decoded, format, dimensions) = prepare_image(bytes)?;
        let path = self.save(bytes, extension(format))?;
        let prepared = {
            let (encoded, suffix) = encode_prepared(bytes, &decoded, dimensions)?;
            self.save(&encoded, suffix)?
        };
        let thumbnail = self.save(&encode_png(&decoded.thumbnail(320, 220))?, "png")?;
        Ok(Media {
            path,
            mime: format.to_mime_type().into(),
            bytes: bytes.len(),
            width: dimensions.0,
            height: dimensions.1,
            prepared: Some(prepared),
            thumbnail: Some(thumbnail),
        })
    }
    pub(crate) fn audio(&self, bytes: &[u8], declared: Option<&str>) -> Result<Media> {
        let path = self.save(bytes, "audio")?;
        let mime = crate::recording::probe_audio(&path, bytes.len() as u64)
            .with_context(|| format!("Cannot emit audio. Original saved at {}", path.display()))?;
        if let Some(declared) = declared
            && declared != mime
        {
            bail!(
                "Expected {mime}, not {declared}. Original saved at {}",
                path.display()
            );
        }
        Ok(Media::audio(path, mime.into(), bytes.len()))
    }

    pub fn from_url(&self, url: &str, audio: bool) -> Result<Media> {
        let (mime, bytes) = parse_data_url(url)?;
        if audio {
            self.audio(&bytes, Some(&mime))
        } else {
            self.image(&bytes)
        }
    }
}
pub fn remove(root: &Path) -> Result<()> {
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    crate::open_regular(path)
        .with_context(|| format!("Cannot read {}", path.display()))?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    if bytes.len() > MAX_BYTES {
        bail!(
            "{} exceeds the {MAX_BYTES} byte limit; use a smaller file",
            path.display()
        );
    }
    Ok(bytes)
}
pub fn data_url(path: &Path, mime: &str) -> Result<String> {
    Ok(format!(
        "data:{mime};base64,{}",
        STANDARD.encode(read(path)?)
    ))
}
pub fn parse_data_url(url: &str) -> Result<(String, Vec<u8>)> {
    let (header, payload) = url
        .split_once(',')
        .context("Expected a base64 data URL, not a local path or HTTP(S) URL")?;
    let mime = header
        .strip_prefix("data:")
        .and_then(|s| s.strip_suffix(";base64"))
        .context("Expected data:<mime>;base64,...; remote URLs are not supported")?;
    if payload.len() > MAX_BYTES.div_ceil(3) * 4 {
        bail!("Media data URL exceeds the {MAX_BYTES} byte limit");
    }
    let bytes = STANDARD
        .decode(payload)
        .context("Invalid base64 media data")?;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        bail!("Media must contain 1–{MAX_BYTES} bytes");
    }
    Ok((mime.into(), bytes))
}
fn image_decoder(bytes: &[u8]) -> Result<(impl ImageDecoder + '_, ImageFormat)> {
    if bytes.len() > MAX_BYTES {
        bail!("Image exceeds {MAX_BYTES} bytes");
    }
    let format =
        image::guess_format(bytes).context("Invalid image: expected PNG, JPEG, WebP or GIF")?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        bail!("Unsupported image format; use PNG, JPEG, WebP or GIF");
    }
    let bytes = if format == ImageFormat::WebP {
        let size = u32::from_le_bytes(bytes[4..8].try_into().expect("WebP signature"));
        let end = u64::from(size) + 8;
        if end > bytes.len() as u64 {
            bail!("Incomplete WebP RIFF data");
        }
        let input = &bytes[..end as usize];
        let mut chunks = input.get(12..).context("Invalid WebP RIFF size")?;
        while !chunks.is_empty() {
            let header = chunks.get(..8).context("Incomplete WebP chunk header")?;
            let size = u64::from(u32::from_le_bytes(
                header[4..8].try_into().expect("chunk header"),
            ));
            let end = 8 + size + size % 2;
            if end > chunks.len() as u64 {
                bail!("WebP chunk exceeds available RIFF data");
            }
            chunks = &chunks[end as usize..];
        }
        input
    } else {
        bytes
    };
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_ANIMATION_BYTES as u64);
    reader.limits(limits);
    let decoder = reader.into_decoder().context("Unable to decode image")?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        bail!("Image dimensions must be nonzero");
    }
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        bail!("Image exceeds {MAX_PIXELS} decoded pixels; resize it first");
    }
    Ok((decoder, format))
}
pub fn image_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    use image::metadata::Orientation;
    let (mut decoder, _) = image_decoder(bytes)?;
    let (width, height) = decoder.dimensions();
    Ok(match decoder.orientation()? {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    })
}
#[derive(Debug)]
pub(crate) struct InvalidImage;
impl std::fmt::Display for InvalidImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid image data")
    }
}
pub fn decode_image(bytes: &[u8]) -> Result<(image::DynamicImage, ImageFormat)> {
    let (mut decoder, format) = image_decoder(bytes)?;
    let orientation = decoder.orientation()?;
    let mut img = image::DynamicImage::from_decoder(decoder)?;
    img.apply_orientation(orientation);
    Ok((img, format))
}
pub(crate) static DECODER: Mutex<()> = Mutex::new(());

pub(crate) fn validated_image(bytes: &[u8]) -> Result<(image::DynamicImage, ImageFormat)> {
    if bytes.len() <= MAX_BYTES && image::guess_format(bytes).ok() == Some(ImageFormat::Gif) {
        return validate_gif_first_frame(bytes)
            .context(InvalidImage)
            .map(|first| (first, ImageFormat::Gif));
    }
    decode_image(bytes).context(InvalidImage)
}

fn prepare_image(bytes: &[u8]) -> Result<(image::DynamicImage, ImageFormat, (u32, u32))> {
    let _decoder = DECODER.lock().expect("image decoder lock");
    let (mut decoded, format) = validated_image(bytes)?;
    let (width, height) = (decoded.width(), decoded.height());
    let scale = (6000. / width.max(height) as f64)
        .min((MAX_PIXELS as f64 / (width as f64 * height as f64)).sqrt())
        .min(1.);
    let (mut w, mut h) = (
        (width as f64 * scale).floor().max(1.) as u32,
        (height as f64 * scale).floor().max(1.) as u32,
    );
    while u64::from(w.div_ceil(32)) * u64::from(h.div_ceil(32)) > 10_000 {
        if w >= h { w -= 1 } else { h -= 1 }
    }
    if (w, h) != (width, height) {
        decoded = decoded.resize_exact(w, h, image::imageops::FilterType::Triangle);
    }
    Ok((decoded, format, (width, height)))
}

fn encode_prepared(
    source: &[u8],
    decoded: &image::DynamicImage,
    dimensions: (u32, u32),
) -> Result<(Vec<u8>, &'static str)> {
    if (decoded.width(), decoded.height()) == dimensions
        && let Some(jpeg) = jpeg_without_metadata(source)
    {
        return Ok((jpeg, "prepared.jpg"));
    }
    Ok((encode_png(decoded)?, "png"))
}

fn jpeg_without_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::metadata::Orientation;

    let mut rest = bytes.strip_prefix(b"\xff\xd8")?;
    let mut jpeg = Vec::with_capacity(bytes.len());
    jpeg.extend_from_slice(b"\xff\xd8");
    while let [0xff, marker, data @ ..] = rest {
        if *marker == 0xd9 {
            jpeg.extend_from_slice(&rest[..2]);
            return Some(jpeg);
        }
        let len = usize::from(u16::from_be_bytes(*data.first_chunk()?));
        let payload = data.get(2..len)?;
        let mut end = 2 + len;
        match marker {
            0xe1 if payload
                .strip_prefix(b"Exif\0\0")
                .and_then(Orientation::from_exif_chunk)
                .is_some_and(|o| o != Orientation::NoTransforms) =>
            {
                return None;
            }
            0xee if payload.starts_with(b"Adobe") => return None,
            0xe0..=0xef | 0xfe => {
                rest = &rest[end..];
                continue;
            }
            0xda => {
                let scan = &rest[end..];
                end += memchr::memchr_iter(0xff, scan)
                    .find(|&i| !matches!(scan.get(i + 1), Some(0 | 0xd0..=0xd7)))?;
            }
            0xc0..=0xc2 | 0xc4 | 0xdb | 0xdd => {}
            _ => return None,
        }
        jpeg.extend_from_slice(&rest[..end]);
        rest = &rest[end..];
    }
    None
}

fn encode_png(image: &image::DynamicImage) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
}

fn extension(format: ImageFormat) -> &'static str {
    match format {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        ImageFormat::WebP => "webp",
        ImageFormat::Gif => "gif",
        _ => unreachable!("validated format"),
    }
}

fn project_image(prepared: &Path, original: &Path) -> Result<Value> {
    let bytes = match read(prepared) {
        Ok(bytes) => bytes,
        Err(error) if crate::is_missing(&error) => {
            let source = match read(original) {
                Ok(source) => source,
                Err(error) if crate::is_missing(&error) => {
                    return Ok(json!({
                        "type": "input_text",
                        "text": format!("Image snapshot missing: {}. Ask the user to reattach the image.", original.display())
                    }));
                }
                Err(error) => return Err(error),
            };
            let (decoded, _, dimensions) = prepare_image(&source)?;
            encode_prepared(&source, &decoded, dimensions)?.0
        }
        Err(error) => return Err(error),
    };
    let mime = image::guess_format(&bytes)?.to_mime_type();
    Ok(json!({
        "type": "input_image",
        "image_url": format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
        "detail": "original"
    }))
}

pub fn project(value: &mut Value, audio_supported: bool) -> Result<()> {
    match value {
        part if item_type(part) == Some("radar_skill") => {
            part["type"] = Value::String("input_text".into());
        }
        part if item_type(part) == Some("radar_file") => {
            let file: crate::file_tags::Attachment = serde_json::from_value(part["file"].clone())?;
            *part = json!({"type":"input_text", "text":file.project()?});
        }
        part if item_type(part) == Some("radar_media") => {
            let media: Media = serde_json::from_value(part["media"].clone())?;
            *part = if let Some(prepared) = &media.prepared {
                project_image(prepared, &media.path)?
            } else if audio_supported {
                match media.data_url() {
                    Ok(url) => json!({"type":"input_audio", "audio_url":url}),
                    Err(error) => {
                        json!({"type":"input_text", "text":format!("Audio snapshot unavailable: {error:#}. Ask the user to reattach the recording.")})
                    }
                }
            } else {
                json!({"type":"input_text", "text":format!("Audio ({}); not sent to this model: {}", media.mime, media.description())})
            };
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                project(v, audio_supported)?;
            }
        }
        Value::Array(items) => {
            for v in items {
                project(v, audio_supported)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn recent(history: impl DoubleEndedIterator<Item = Value>, count: usize) -> Result<Vec<Media>> {
    let mut images = Vec::new();
    for item in history.rev() {
        let content = match item["type"].as_str() {
            Some("custom_tool_call_output" | "function_call_output") => &item["output"],
            Some("message") => &item["content"],
            _ => continue,
        };
        if let Some(parts) = content.as_array() {
            for part in parts.iter().rev() {
                if item_type(part) == Some("radar_media") {
                    let m: Media = serde_json::from_value(part["media"].clone())?;
                    if m.prepared.is_some() {
                        images.push(m);
                        if images.len() == count {
                            images.reverse();
                            return Ok(images);
                        }
                    }
                }
            }
        }
    }
    bail!(
        "Requested the last {count} conversation images, but only {} are available. Complete or yield the cell that emits the images first, or supply absolute referenced_image_paths instead.",
        images.len()
    )
}

#[derive(Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub delay: std::time::Duration,
}
pub fn frames(path: &Path) -> Result<Vec<Frame>> {
    frames_cancellable(path, &std::sync::atomic::AtomicBool::new(false))
}
pub fn frames_cancellable(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<Frame>> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("Image decoding cancelled");
    }
    frames_from_bytes(&read(path)?, cancel)
}
pub fn frames_from_bytes(
    bytes: &[u8],
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<Vec<Frame>> {
    use image::AnimationDecoder;
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        bail!("Image decoding cancelled");
    }
    if bytes.len() <= MAX_BYTES && image::guess_format(bytes).ok() == Some(ImageFormat::Gif) {
        let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(MAX_ANIMATION_BYTES as u64);
        decoder.set_limits(limits)?;
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 {
            bail!("Image dimensions must be nonzero");
        }
        if u64::from(w) * u64::from(h) > MAX_PIXELS {
            bail!("Image exceeds {MAX_PIXELS} decoded pixels; resize it first");
        }
        let mut frames = Vec::new();
        let mut allocated = 0;
        for frame in decoder.into_frames() {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                bail!("Image decoding cancelled");
            }
            let frame = frame?;
            let (n, d) = frame.delay().numer_denom_ms();
            let delay =
                std::time::Duration::from_secs_f64((f64::from(n) / f64::from(d) / 1000.).max(0.02));
            let rgba = frame.into_buffer();
            allocated += rgba.len();
            if allocated > MAX_ANIMATION_BYTES || frames.len() >= MAX_ANIMATION_FRAMES {
                bail!(
                    "Animation exceeds {MAX_ANIMATION_FRAMES} frames or 256 MiB decoded memory; use a smaller animation"
                );
            }
            frames.push(Frame {
                width: rgba.width(),
                height: rgba.height(),
                rgba: rgba.into_raw(),
                delay,
            });
        }
        if frames.is_empty() {
            bail!("GIF contains no frames");
        }
        return Ok(frames);
    }
    let (first, _) = decode_image(bytes)?;
    let rgba = first.to_rgba8();
    Ok(vec![Frame {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
        delay: std::time::Duration::ZERO,
    }])
}

fn validate_gif_first_frame(bytes: &[u8]) -> Result<image::DynamicImage> {
    use image::AnimationDecoder;
    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_ANIMATION_BYTES as u64);
    decoder.set_limits(limits)?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 {
        bail!("Image dimensions must be nonzero");
    }
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        bail!("Image exceeds {MAX_PIXELS} decoded pixels; resize it first");
    }
    let mut total = 0usize;
    let mut first = None;
    for (index, frame) in decoder.into_frames().enumerate() {
        let frame = frame?;
        let buffer = frame.into_buffer();
        total += buffer.len();
        if index >= MAX_ANIMATION_FRAMES || total > MAX_ANIMATION_BYTES {
            bail!("Animation exceeds {MAX_ANIMATION_FRAMES} frames or 256 MiB decoded memory");
        }
        if first.is_none() {
            first = Some(image::DynamicImage::ImageRgba8(buffer));
        }
    }
    first.context("GIF contains no frames")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    pub(crate) fn wav_url() -> String {
        format!(
            "data:audio/wav;base64,{}",
            STANDARD.encode(include_bytes!("../tests/fixtures/tone.wav"))
        )
    }

    pub(crate) fn png() -> Vec<u8> {
        let image = image::RgbaImage::from_fn(7, 3, |x, y| {
            image::Rgba([
                (x * 31) as u8,
                (y * 83) as u8,
                47,
                if x == 2 { 0 } else { 255 },
            ])
        });
        let mut bytes = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image)
            .write_to(&mut bytes, ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }
    pub(crate) fn gif() -> Vec<u8> {
        let mut bytes = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
            encoder
                .set_repeat(image::codecs::gif::Repeat::Infinite)
                .unwrap();
            for (rgba, delay) in [([180, 40, 15, 255], 70), ([10, 120, 220, 255], 230)] {
                encoder
                    .encode_frame(image::Frame::from_parts(
                        image::RgbaImage::from_pixel(7, 3, image::Rgba(rgba)),
                        0,
                        0,
                        image::Delay::from_numer_denom_ms(delay, 1),
                    ))
                    .unwrap();
            }
        }
        bytes
    }
    #[test]
    fn metadata_dimensions_do_not_require_pixels_and_respect_exif_rotation() {
        let png = png();
        let header_end = png.windows(4).position(|bytes| bytes == b"IDAT").unwrap() + 4;
        assert_eq!(image_dimensions(&png[..header_end]).unwrap(), (7, 3));
        assert!(
            decode_image(&png[..header_end]).is_err(),
            "header contains no complete pixel data"
        );
        assert_eq!(image_dimensions(&gif()).unwrap(), (7, 3));
        let rgb = image::RgbImage::from_pixel(11, 5, image::Rgb([30, 70, 110]));
        let mut webp = Cursor::new(Vec::new());
        rgb.write_to(&mut webp, ImageFormat::WebP).unwrap();
        assert_eq!(image_dimensions(webp.get_ref()).unwrap(), (11, 5));
        let mut jpeg = Cursor::new(Vec::new());
        rgb.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
        let exif = b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut oriented = vec![0xff, 0xd8, 0xff, 0xe1];
        oriented.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        oriented.extend_from_slice(exif);
        oriented.extend_from_slice(&jpeg.get_ref()[2..]);
        assert_eq!(image_dimensions(&oriented).unwrap(), (5, 11));
        let (decoded, _) = decode_image(&oriented).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (5, 11));
        let (_, prepared) = projected_jpeg(&oriented);
        assert_eq!(decode_image(&prepared).unwrap().0, decoded);
    }

    fn projected_jpeg(source: &[u8]) -> (String, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let media = MediaStore::new(dir.path().into()).image(source).unwrap();
        assert_eq!(fs::read(&media.path).unwrap(), source);
        let mut wire = json!({"type":"radar_media","media":media});
        let mut replay = wire.clone();
        project(&mut wire, false).unwrap();
        fs::remove_file(media.prepared.unwrap()).unwrap();
        project(&mut replay, false).unwrap();
        assert_eq!(replay, wire);
        parse_data_url(wire["image_url"].as_str().unwrap()).unwrap()
    }

    #[test]
    fn jpeg_projection_preserves_pixels_without_metadata_or_trailing_data() {
        let rgb = image::RgbImage::from_fn(29, 17, |x, y| {
            image::Rgb([(x * 7) as u8, (y * 13) as u8, (x * y) as u8])
        });
        let mut jpeg = Cursor::new(Vec::new());
        rgb.write_to(&mut jpeg, ImageFormat::Jpeg).unwrap();
        let jpeg = jpeg.into_inner();
        let scan = jpeg.windows(2).position(|m| m == b"\xff\xda").unwrap();
        let mut source = jpeg[..2].to_vec();
        source.extend_from_slice(b"\xff\xe1\x00\x10Exif\0\0private!");
        source.extend_from_slice(b"\xff\xed\x00\x0aprivate!");
        source.extend_from_slice(&jpeg[2..jpeg.len() - 2]);
        source.extend_from_slice(b"\xff\xfe\x00\x0aprivate!\xff\xd9private!");

        let (mime, prepared) = projected_jpeg(&source);
        assert_eq!(mime, "image/jpeg");
        assert!(!prepared.windows(8).any(|s| s == b"private!"));
        assert!(prepared.ends_with(&jpeg[scan..]));
        assert_eq!(
            decode_image(&prepared).unwrap(),
            decode_image(&jpeg).unwrap()
        );
        assert_eq!(projected_jpeg(&prepared).1, prepared);
    }

    #[test]
    fn incomplete_jpeg_segments_cannot_be_passed_through() {
        for bytes in [
            b"\xff\xd8\xff\xe1\x00\x01\xff\xd9".as_slice(),
            b"\xff\xd8\xff\xe1\x00\x10short",
            b"\xff\xd8\xff\xda\x00\x02data\xff\x00",
        ] {
            assert!(jpeg_without_metadata(bytes).is_none());
        }
    }

    #[test]
    fn jpeg_projection_respects_the_dimension_budget() {
        let mut jpeg = Cursor::new(Vec::new());
        image::GrayImage::new(6100, 3)
            .write_to(&mut jpeg, ImageFormat::Jpeg)
            .unwrap();
        let (_, prepared) = projected_jpeg(jpeg.get_ref());
        assert!(image_dimensions(&prepared).unwrap().0 < 6100);
    }

    #[test]
    fn webp_metadata_rejects_declared_chunk_sizes_before_decoder_allocation() {
        let mut body =
            b"WEBPVP8X\x0a\0\0\0\x08\0\0\0\0\0\0\0\0\0VP8L\x05\0\0\0\x2f\0\0\0\0\0EXIF".to_vec();
        body.extend_from_slice(&(1u32 << 31).to_le_bytes());
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&body);
        assert!(image_dimensions(&bytes).is_err());
        assert!(decode_image(&bytes).is_err());
    }

    fn png_with_text_chunk(keyword: &str, value: &str) -> Vec<u8> {
        let base = png();
        let iend = base.len() - 12;
        assert_eq!(&base[iend + 4..iend + 8], b"IEND");
        let mut data = Vec::with_capacity(keyword.len() + 1 + value.len());
        data.extend_from_slice(keyword.as_bytes());
        data.push(0);
        data.extend_from_slice(value.as_bytes());
        let mut crc: u32 = 0xffff_ffff;
        for &byte in b"tEXt".iter().chain(data.iter()) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        let mut out = Vec::with_capacity(base.len() + 12 + data.len());
        out.extend_from_slice(&base[..iend]);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(b"tEXt");
        out.extend_from_slice(&data);
        out.extend_from_slice(&(!crc).to_be_bytes());
        out.extend_from_slice(&base[iend..]);
        out
    }

    #[test]
    fn snapshots_survive_source_changes_and_project_without_private_markers() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.png");
        let original = png_with_text_chunk("Comment", "private-metadata");
        fs::write(&source, &original).unwrap();
        let store = MediaStore::new(dir.path().join("media"));
        let m = store.image(&read(&source).unwrap()).unwrap();
        fs::remove_file(source).unwrap();
        let serialized = serde_json::to_string(&m).unwrap();
        drop(store);
        let m: Media = serde_json::from_str(&serialized).unwrap();
        assert_eq!(fs::read(&m.path).unwrap(), original);
        assert_eq!((m.width, m.height), (7, 3));
        let mut wire = json!({"type":"custom_tool_call_output","call_id":"test","output":[{"type":"input_text","text":"before"},{"type":"radar_media","media":m}]});
        let history = wire.clone();
        project(&mut wire, false).unwrap();
        assert_eq!(wire["output"][1]["type"], "input_image");
        assert_eq!(wire["output"][1]["detail"], "original");
        let (_, bytes) = parse_data_url(wire["output"][1]["image_url"].as_str().unwrap()).unwrap();
        assert!(
            !bytes
                .windows(b"private-metadata".len())
                .any(|w| w == b"private-metadata"),
            "provider payload must not transmit private PNG metadata chunks"
        );
        assert_eq!(
            decode_image(&bytes).unwrap().0.to_rgba8().get_pixel(2, 1).0,
            [62, 83, 47, 0]
        );
        assert!(!wire.to_string().contains("radar_media"));
        fs::remove_file(m.prepared.as_ref().unwrap()).unwrap();
        let mut rebuilt = history.clone();
        project(&mut rebuilt, false).unwrap();
        assert_eq!(rebuilt, wire);
        fs::remove_file(&m.path).unwrap();
        let mut missing = history;
        project(&mut missing, false).unwrap();
        assert_eq!(missing["output"][0]["text"], "before");
        let notice = &missing["output"][1];
        assert_eq!(notice["type"], "input_text");
        assert!(
            notice["text"]
                .as_str()
                .unwrap()
                .contains(m.path.to_str().unwrap())
        );
    }
    #[test]
    fn raw_pcm_and_video_with_sound_are_preserved_but_not_emitted_as_audio() {
        for (mime, bytes) in [
            ("audio/pcm", &[1, 2, 3, 4][..]),
            (
                "audio/webm",
                include_bytes!("../tests/fixtures/tone-video.webm").as_slice(),
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = MediaStore::new(dir.path().into());
            let url = format!("data:{mime};base64,{}", STANDARD.encode(bytes));
            let err = store.from_url(&url, true).unwrap_err();
            let original = fs::read_dir(dir.path())
                .unwrap()
                .next()
                .unwrap()
                .unwrap()
                .path();
            assert_eq!(fs::read(&original).unwrap(), bytes);
            assert!(err.to_string().contains(original.to_str().unwrap()));
        }
    }
    #[test]
    fn recent_images_are_separate_from_previews() {
        let dir = tempfile::tempdir().unwrap();
        let store = MediaStore::new(dir.path().into());
        let audio = store.from_url(&wav_url(), true).unwrap();
        let first = store.image(&png()).unwrap();
        let last = store.image(&gif()).unwrap();
        let history = vec![
            json!({"type":"custom_tool_call_output","output":[{"type":"radar_media","media":first}]}),
            json!({"type":"custom_tool_call_output","output":[{"type":"radar_media","media":audio}]}),
            json!({"type":"notice","output":[{"type":"radar_media","media":last}]}),
            json!({"type":"custom_tool_call_output","output":[{"type":"radar_media","media":last}]}),
        ];
        assert_eq!(
            recent(history.clone().into_iter(), 2).unwrap(),
            [first, last]
        );
        assert!(recent(history.into_iter(), 3).is_err());
    }
    #[test]
    fn gif_frames_retain_timing_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test.gif");
        fs::write(&path, gif()).unwrap();
        let frames = frames(&path).unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].delay, std::time::Duration::from_millis(70));
        assert_eq!(frames[1].delay, std::time::Duration::from_millis(230));
        assert_ne!(frames[0].rgba, frames[1].rgba);
        assert!(frames_cancellable(&path, &std::sync::atomic::AtomicBool::new(true)).is_err());
    }
}
