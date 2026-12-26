use crate::{gif, image_view::fitted_handle};
use anyhow::{Context, Result, bail};
use iced::{Size, widget::image::Handle};
use radar_core::media;
use std::{
    ffi::{OsStr, OsString},
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const TEXT_BYTES: usize = 64 * 1024;
const TABLE_ROWS: usize = 100;
const TABLE_COLUMNS: usize = 24;
const IMAGE_SIDE: u32 = 1600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Problem {
    File,
    Missing,
    Permission,
    Pdf,
    Poppler,
    Audio,
    Ffmpeg,
    Image,
    Svg,
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub(super) problem: Problem,
    pub(super) details: String,
}

impl Failure {
    pub(super) fn new(problem: Problem, error: anyhow::Error) -> Self {
        use std::io::ErrorKind;
        let cause = error
            .downcast_ref::<std::io::Error>()
            .map(std::io::Error::kind);
        let problem = match (problem, cause) {
            (Problem::File, Some(ErrorKind::NotFound)) => Problem::Missing,
            (Problem::File, Some(ErrorKind::PermissionDenied)) => Problem::Permission,
            (Problem::Pdf, Some(ErrorKind::NotFound)) => Problem::Poppler,
            (Problem::Audio, Some(ErrorKind::NotFound)) => Problem::Ffmpeg,
            _ => problem,
        };
        Self {
            problem,
            details: format!("{error:#}"),
        }
    }
}

#[derive(Debug)]
pub struct File {
    pub bytes: u64,
    pub content: Content,
}
#[derive(Debug)]
pub enum Content {
    Pdf {
        pages: u32,
    },
    Picture(Handle),
    Animation(Arc<gif::Frames>),
    Audio {
        duration: f32,
    },
    Document {
        source: Arc<str>,
        partial: bool,
        view: View,
    },
    Unsupported,
}
#[derive(Debug)]
pub enum View {
    Text(Option<String>),
    Markdown,
    Table {
        rows: Vec<Vec<String>>,
        partial: bool,
    },
    Svg(Result<(Handle, Size), String>),
}

enum Prepared {
    Pdf(PathBuf, u64),
    Audio(PathBuf, u64),
    Ready(File),
    Image {
        reader: BufReader<std::fs::File>,
        bytes: u64,
        svg: bool,
    },
}

async fn prepare(path: PathBuf, name: Option<OsString>) -> Result<Prepared> {
    tokio::task::spawn_blocking(move || {
        let file = radar_core::open_regular(&path)?;
        let bytes = file.metadata()?.len();
        let mut reader = BufReader::new(file);
        let filename = name.as_deref().map(Path::new).unwrap_or(&path);
        let ext = filename
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let head = reader.fill_buf()?;
        let raster = raster_signature(head)
            || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif");
        if head.starts_with(b"%PDF-") || ext == "pdf" {
            return Ok(Prepared::Pdf(path, bytes));
        }
        if raster || ext == "svg" {
            return Ok::<_, anyhow::Error>(Prepared::Image {
                reader,
                bytes,
                svg: !raster,
            });
        }
        if crate::ui::audio::supported(filename) {
            return Ok(Prepared::Audio(path, bytes));
        }
        let mut data = Vec::new();
        reader.take(TEXT_BYTES as u64 + 1).read_to_end(&mut data)?;
        let content = document(&data, &ext, TEXT_BYTES)?;
        Ok(Prepared::Ready(File { bytes, content }))
    })
    .await?
}

pub async fn load(path: PathBuf, name: Option<OsString>) -> Result<File, Failure> {
    let prepared = prepare(path, name)
        .await
        .map_err(|e| Failure::new(Problem::File, e))?;
    match prepared {
        Prepared::Audio(path, bytes) => Ok(File {
            bytes,
            content: Content::Audio {
                duration: crate::ui::audio::duration(path)
                    .await
                    .map_err(|e| Failure::new(Problem::Audio, e))?,
            },
        }),
        Prepared::Pdf(path, bytes) => Ok(File {
            bytes,
            content: Content::Pdf {
                pages: super::pdf::pages(&path)
                    .await
                    .map_err(|e| Failure::new(Problem::Pdf, e))?,
            },
        }),
        Prepared::Ready(file) => Ok(file),
        Prepared::Image {
            reader,
            bytes,
            svg: vector,
        } => {
            let guard = CancelDecode::default();
            let cancel = guard.0.clone();
            decode(move || {
                let content = if vector {
                    svg_document(reader, bytes)?
                } else {
                    raster_preview(image_bytes(reader, bytes)?, &cancel)?
                };
                Ok(File { bytes, content })
            })
            .await
            .map_err(|e| Failure::new(Problem::Image, e))
        }
    }
}

#[derive(Default)]
struct CancelDecode(Arc<AtomicBool>);
impl Drop for CancelDecode {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn raster_preview(data: Vec<u8>, cancel: &AtomicBool) -> Result<Content> {
    if image::guess_format(&data).ok() != Some(image::ImageFormat::Gif) {
        return Ok(Content::Picture(raster_image(&data, IMAGE_SIDE)?));
    }
    let frames = gif::Frames::decode(Arc::new(data), cancel, Some(IMAGE_SIDE))?;
    Ok(Content::Animation(Arc::new(frames)))
}

fn raster_signature(data: &[u8]) -> bool {
    use image::ImageFormat::{Gif, Jpeg, Png, WebP};
    matches!(image::guess_format(data), Ok(Png | Jpeg | WebP | Gif))
}

fn svg_document(mut reader: impl Read, bytes: u64) -> Result<Content> {
    let mut prefix = Vec::new();
    reader
        .by_ref()
        .take(TEXT_BYTES as u64 + 1)
        .read_to_end(&mut prefix)?;
    let Some(source) = text_sample(&prefix, TEXT_BYTES) else {
        return Ok(Content::Unsupported);
    };
    let image = image_bytes(prefix.as_slice().chain(reader), bytes)
        .and_then(|data| svg(&data, IMAGE_SIDE, 2.))
        .map_err(|e| format!("{e:#}"));
    Ok(Content::Document {
        source: source.into(),
        partial: prefix.len() > TEXT_BYTES,
        view: View::Svg(image),
    })
}

async fn decode<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    let permit = crate::image_view::DECODERS
        .clone()
        .acquire_owned()
        .await
        .expect("decoder semaphore");
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        f()
    })
    .await?
}

pub async fn thumbnail(path: PathBuf) -> Result<Handle> {
    const SIDE: u32 = 640;
    decode(move || {
        let file = radar_core::open_regular(&path)?;
        let bytes = file.metadata()?.len();
        let data = image_bytes(file, bytes)?;
        if !raster_signature(&data)
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
        {
            svg(&data, SIDE, 1.).map(|(image, _)| image)
        } else {
            raster_image(&data, SIDE)
        }
    })
    .await
}

fn raster_image(data: &[u8], side: u32) -> Result<Handle> {
    let (image, _) = media::decode_image(data)?;
    Ok(fitted_handle(image, side))
}

pub(super) async fn is_snapshot(path: &Path, root: &Path) -> bool {
    let stored = |path: &Path, root: &Path| {
        path.starts_with(root.join("attachments")) || path.starts_with(root.join("media"))
    };
    if stored(path, root) {
        return true;
    }
    match (
        tokio::fs::canonicalize(path).await,
        tokio::fs::canonicalize(root).await,
    ) {
        (Ok(path), Ok(root)) => stored(&path, &root),
        _ => false,
    }
}

pub fn external_copy(path: &Path, name: &OsStr, parent: &Path) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut source = radar_core::open_regular(path)?;
    let dir = tempfile::Builder::new()
        .prefix("radar-preview-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let filename = Path::new(name)
        .file_name()
        .context("Missing attachment filename")?;
    let copy = dir.path().join(filename);
    let mut output = std::fs::File::create_new(&copy)?;
    std::io::copy(&mut source, &mut output)?;
    Ok(dir.keep().join(filename))
}

fn image_bytes(reader: impl Read, bytes: u64) -> Result<Vec<u8>> {
    let max = media::MAX_BYTES;
    if bytes > max as u64 {
        bail!("Image is too large to preview");
    }
    let mut data = Vec::new();
    reader.take(max as u64 + 1).read_to_end(&mut data)?;
    if data.len() > max {
        bail!("Image is too large to preview");
    }
    Ok(data)
}

fn text_sample(data: &[u8], limit: usize) -> Option<&str> {
    let partial = data.len() > limit;
    let end = limit.min(data.len());
    let end = if partial && data[..end].ends_with(b"\r") && data[end] == b'\n' {
        end - 1
    } else {
        end
    };
    let sample = &data[..end];
    let source = match std::str::from_utf8(sample) {
        Ok(s) => s,
        Err(e) if partial && e.error_len().is_none() => {
            std::str::from_utf8(&sample[..e.valid_up_to()]).expect("valid UTF-8 prefix")
        }
        Err(_) => return None,
    }
    .trim_start_matches('\u{feff}');
    (!source.contains('\0')).then_some(source)
}

fn document(data: &[u8], ext: &str, limit: usize) -> Result<Content> {
    let Some(source) = text_sample(data, limit) else {
        return Ok(Content::Unsupported);
    };
    let partial = data.len() > limit;
    let view = match ext {
        "md" | "markdown" | "mdown" => View::Markdown,
        "csv" | "tsv" => {
            let mut reader = csv::ReaderBuilder::new()
                .delimiter(if ext == "tsv" { b'\t' } else { b',' })
                .has_headers(false)
                .flexible(true)
                .from_reader(source.as_bytes());
            let mut record = csv::StringRecord::new();
            let mut rows = Vec::new();
            let mut sampled = partial;
            while reader.read_record(&mut record)? {
                if rows.len() == TABLE_ROWS
                    || (partial && reader.position().byte() == source.len() as u64)
                {
                    sampled = true;
                    break;
                }
                sampled |= record.len() > TABLE_COLUMNS;
                rows.push(
                    record
                        .iter()
                        .take(TABLE_COLUMNS)
                        .map(str::to_owned)
                        .collect(),
                );
            }
            View::Table {
                rows,
                partial: sampled,
            }
        }
        _ => View::Text(
            (!source.is_empty()
                && !ext.is_empty()
                && !matches!(ext, "txt" | "log")
                && source.lines().all(|l| !l.contains('\r') && l.len() <= 4096))
            .then(|| ext.to_owned()),
        ),
    };
    Ok(Content::Document {
        source: source.into(),
        partial,
        view,
    })
}

fn svg(data: &[u8], side: u32, max_scale: f32) -> Result<(Handle, Size)> {
    let tree = crate::svg::parse(data)?;
    let size = tree.size();
    let image = crate::svg::render(&tree, Size::UNIT * side as f32, max_scale)?;
    Ok((
        Handle::from_rgba(image.width(), image.height(), image.into_raw()),
        Size::new(size.width(), size.height()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn text_and_csv_samples_do_not_invent_characters_or_partial_records() {
        let sample = document("abcλz".as_bytes(), "txt", 4).unwrap();
        assert!(
            matches!(sample, Content::Document { source, partial: true, .. } if &*source == "abc")
        );
        let csv = "name,note\na,\"x,y\"\nb,\"unfinished\nmore\"\n";
        let Content::Document {
            view: View::Table {
                rows,
                partial: true,
            },
            ..
        } = document(csv.as_bytes(), "csv", csv.find("more").unwrap()).unwrap()
        else {
            panic!("expected a sampled table")
        };
        assert_eq!(rows, [vec!["name", "note"], vec!["a", "x,y"]]);
    }
}
