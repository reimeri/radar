pub use anyhow::Error;
pub use tokio_util::sync::CancellationToken;
pub mod agent;
pub mod auth;
pub mod browser;
pub mod chat_attachment;
pub mod code_mode;
pub mod file_index;
pub mod file_tags;
pub mod history;
pub mod image_tools;
pub mod markdown_image;
pub mod media;
pub mod models;
mod output;
pub(crate) mod priority_mutex;
mod project_guidance;
pub mod provider;
pub mod questionnaire;
pub mod recording;
pub mod send_trace;
pub mod shell;
pub mod skills;
mod sound;
pub mod store;
pub mod stream_trace;
pub mod web_search;

use std::path::{Path, PathBuf};

fn is_missing(error: &Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

pub fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    use std::{fs, io, os::unix::fs::OpenOptionsExt};
    let file = fs::File::options()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(file)
}

pub const APP_ID: &str = "radar";
pub const APP_ICON: &[u8] = include_bytes!("../../../assets/icon/radar.svg");

pub fn config_dir(xdg_config_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    xdg_config_home
        .filter(|path| path.is_absolute())
        .map(Path::to_path_buf)
        .or_else(|| {
            home.filter(|path| path.is_absolute())
                .map(|path| path.join(".config"))
        })
        .map(|path| path.join(APP_ID))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_dir_prefers_absolute_xdg_then_home() {
        assert_eq!(
            config_dir(Some(Path::new("/config")), Some(Path::new("/home/user"))),
            Some(PathBuf::from("/config/radar"))
        );
        for xdg in [None, Some(Path::new("relative")), Some(Path::new(""))] {
            assert_eq!(
                config_dir(xdg, Some(Path::new("/home/user"))),
                Some(PathBuf::from("/home/user/.config/radar"))
            );
        }
        assert_eq!(config_dir(None, None), None);
        assert_eq!(config_dir(None, Some(Path::new("relative"))), None);
        assert_eq!(
            config_dir(Some(Path::new("/config")), None),
            Some(PathBuf::from("/config/radar"))
        );
    }

    #[test]
    fn open_regular_rejects_fifos() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        test_support::fifo(&fifo);
        assert!(open_regular(&fifo).is_err());
    }
}

#[cfg(test)]
mod test_support;
