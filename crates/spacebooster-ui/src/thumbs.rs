//! Photo thumbnails for the Duplicates and Large files screens: decoded with the `image` crate
//! on a worker thread, scaled down, and cached by path for the session.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};

/// Longest side of a thumbnail, in pixels (tiles are 180 logical pixels wide; twice that for
/// high-density screens).
pub const SIZE: u32 = 320;
/// Files bigger than this aren't decoded for a preview.
const MAX_FILE: u64 = 64 * 1024 * 1024;

/// A decoded thumbnail: RGBA8 pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decode `path` and scale it to fit `max`×`max`; `None` for anything that isn't a readable
/// picture (or is too big to be worth it).
pub fn decode(path: &Path, max: u32) -> Option<Decoded> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    let mut reader = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let img = reader.decode().ok()?;
    // Only ever scaled down: `thumbnail` would blow small pictures up.
    let img = if img.width() <= max && img.height() <= max { img } else { img.thumbnail(max, max) };
    let thumb = img.to_rgba8();
    Some(Decoded { width: thumb.width(), height: thumb.height(), rgba: thumb.into_raw() })
}

/// Hands a finished thumbnail from the worker to the UI thread.
type Deliver = Box<dyn Fn(PathBuf, Option<Decoded>) + Send + 'static>;

/// The cache, on the UI thread, and the worker it feeds.
pub struct Thumbs<T> {
    worker: Option<mpsc::Sender<PathBuf>>,
    deliver: Option<Deliver>,
    done: HashMap<PathBuf, Option<T>>,
    pending: HashSet<PathBuf>,
}

impl<T> std::fmt::Debug for Thumbs<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Thumbs")
            .field("done", &self.done.len())
            .field("pending", &self.pending.len())
            .finish_non_exhaustive()
    }
}

impl<T: Clone> Thumbs<T> {
    /// `deliver` runs on the worker thread with each result; it hands it to the UI thread,
    /// which calls [`Thumbs::store`].
    pub fn new(deliver: impl Fn(PathBuf, Option<Decoded>) + Send + 'static) -> Self {
        Self { worker: None, deliver: Some(Box::new(deliver)), done: HashMap::new(), pending: HashSet::new() }
    }

    /// The cached thumbnail, or `None` while it's being made (it is asked for once).
    pub fn get(&mut self, path: &Path) -> Option<T> {
        if let Some(done) = self.done.get(path) {
            return done.clone();
        }
        if self.pending.insert(path.to_path_buf()) {
            self.request(path.to_path_buf());
        }
        None
    }

    fn request(&mut self, path: PathBuf) {
        if self.worker.is_none()
            && let Some(deliver) = self.deliver.take()
        {
            let (tx, rx) = mpsc::channel::<PathBuf>();
            let spawned = thread::Builder::new().name("spacebooster-thumbs".into()).spawn(move || {
                for path in rx {
                    let decoded = decode(&path, SIZE);
                    deliver(path, decoded);
                }
            });
            if spawned.is_ok() {
                self.worker = Some(tx);
            }
        }
        if let Some(tx) = &self.worker {
            let _ = tx.send(path);
        }
    }

    /// A result arrived; `make` turns it into what the UI shows.
    pub fn store(&mut self, path: PathBuf, decoded: Option<Decoded>, make: impl FnOnce(Decoded) -> T) {
        self.pending.remove(&path);
        self.done.insert(path, decoded.map(make));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_scales_pictures_only() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let png = dir.path().join("wide.png");
        image::RgbaImage::from_pixel(640, 320, image::Rgba([10, 200, 90, 255]))
            .save(&png)
            .unwrap_or_else(|e| panic!("{e}"));
        let t = decode(&png, 160).unwrap_or_else(|| panic!("not decoded"));
        assert_eq!((t.width, t.height), (160, 80));
        assert_eq!(t.rgba.len(), 160 * 80 * 4);
        assert_eq!(&t.rgba[..4], &[10, 200, 90, 255]);
        let fake = dir.path().join("fake.jpg");
        std::fs::write(&fake, b"not a picture").unwrap_or_else(|e| panic!("{e}"));
        assert!(decode(&fake, 160).is_none());
        assert!(decode(&dir.path().join("missing.jpg"), 160).is_none());
    }

    #[test]
    fn caches_and_asks_once() {
        let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
        let png = dir.path().join("a.png");
        image::RgbaImage::from_pixel(8, 8, image::Rgba([1, 2, 3, 255]))
            .save(&png)
            .unwrap_or_else(|e| panic!("{e}"));
        let (tx, rx) = mpsc::channel();
        let mut thumbs: Thumbs<u32> = Thumbs::new(move |p, d| {
            let _ = tx.send((p, d));
        });
        assert_eq!(thumbs.get(&png), None);
        assert_eq!(thumbs.get(&png), None, "asked again while pending");
        let (path, decoded) =
            rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap_or_else(|e| panic!("{e}"));
        assert!(rx.recv_timeout(std::time::Duration::from_millis(200)).is_err(), "decoded twice");
        thumbs.store(path, decoded, |d| d.width);
        assert_eq!(thumbs.get(&png), Some(8));
    }
}
