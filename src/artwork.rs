//! Load remote artwork only when a tile enters the viewport.
mod gradient;

use std::{
    cell::{OnceCell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::Cursor,
    num::NonZeroUsize,
    os::unix::fs::DirBuilderExt,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, SystemTime},
};

use image::{ImageReader, Limits};
use include_dir::{Dir, include_dir};
use lru::LruCache;
use rune::{El, ImageCache, Pixels, SurfaceFit, Waker, el};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    State,
    engine::{GET, IO, bounded},
};

static ICONS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/icons");
static IMAGES: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets/images");
const CACHE_LIMIT: u64 = 256 * 1024 * 1024;
const PIXEL_LIMIT: usize = 128 * 1024 * 1024;
const CONCURRENCY: usize = 8;
const TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

struct Picture {
    pixels: Pixels,
    logo: OnceCell<Option<Logo>>,
}

#[derive(Clone, Copy)]
pub(crate) struct Logo {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
    pub source: (u32, u32),
}

impl Logo {
    // Match the reference client's threshold for the visible ink in transparent logos.
    fn measure(w: u32, h: u32, rgba: &[u8]) -> Option<Self> {
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for (y, row) in rgba.chunks_exact(w as usize * 4).enumerate() {
            let pixels = row.as_chunks::<4>().0;
            if let Some(x) = pixels.iter().position(|p| p[3] > 16) {
                left = left.min(x as u32);
                right = right.max(pixels.iter().rposition(|p| p[3] > 16).unwrap_or(x) as u32 + 1);
                top = top.min(y as u32);
                bottom = y as u32 + 1;
            }
        }
        if right <= left {
            return None;
        }
        Some(Self {
            left,
            top,
            width: right - left,
            height: bottom - top,
            source: (w, h),
        })
    }
}

pub(crate) struct Artwork {
    bundled: RefCell<HashMap<&'static str, Pixels>>,
    login: RefCell<Option<(LoginBackdrop, Pixels)>>,
    background: RefCell<Option<(gradient::Background, Pixels)>>,
    local: ImageCache,
    remote: RefCell<LruCache<Url, Option<Picture>>>,
    pending: HashSet<Url>,
    waiting: VecDeque<Url>,
    pixel_bytes: usize,
    send: mpsc::Sender<(Url, Option<Pixels>)>,
    receive: mpsc::Receiver<(Url, Option<Pixels>)>,
    cache: Option<PathBuf>,
    wake: Waker,
}

impl Artwork {
    pub(crate) fn for_profile(
        wake: Waker,
        ephemeral: bool,
        profile: &stremio_core::types::profile::Profile,
    ) -> Self {
        let cache = if ephemeral || profile.auth.is_some() {
            None
        } else {
            dirs::cache_dir().map(|p| p.join("stremio-rune/artwork/guest"))
        };
        Self::new(wake, cache)
    }

    fn new(wake: Waker, cache: Option<PathBuf>) -> Self {
        let (send, receive) = mpsc::channel();
        if let Some(dir) = cache.clone() {
            IO.spawn_blocking(move || prune(dir));
        }
        Self {
            bundled: Default::default(),
            login: Default::default(),
            background: Default::default(),
            local: ImageCache::new(wake.clone()),
            remote: RefCell::new(LruCache::new(
                NonZeroUsize::new(160).expect("positive artwork cache capacity"),
            )),
            pending: HashSet::new(),
            waiting: VecDeque::new(),
            pixel_bytes: 0,
            send,
            receive,
            cache,
            wake,
        }
    }

    pub(crate) fn login_backdrop(&self, w: f32, h: f32, u: f32, bg: rune::Color) -> Pixels {
        let key = LoginBackdrop {
            width: (w * 2. / u).round().clamp(1., 640.) as u32,
            height: (h * 2. / u).round().clamp(1., 640.) as u32,
            bg,
        };
        let mut cache = self.login.borrow_mut();
        if let Some((old, pixels)) = cache.as_ref()
            && *old == key
        {
            return pixels.clone();
        }
        let pixels = key.render().unwrap_or_default();
        *cache = Some((key, pixels.clone()));
        pixels
    }

    pub(crate) fn asset(&self, name: &'static str) -> Pixels {
        self.bundled
            .borrow_mut()
            .entry(name)
            .or_insert_with(|| {
                let image = if let Some(file) = IMAGES.get_file(name) {
                    if name.ends_with(".svg") {
                        self.local.svg(file.contents(), 840., 1.)
                    } else {
                        self.local.load(file.contents())
                    }
                } else if let Some(icon) = ICONS.get_file(format!("{name}.svg")) {
                    self.local.svg(
                        icon.contents_utf8()
                            .unwrap_or_default()
                            .replace("currentcolor", "#fff")
                            .into_bytes(),
                        64.,
                        1.,
                    )
                } else {
                    debug_assert!(false, "Missing bundled image {name}");
                    return Pixels::new();
                };
                image.pixels().clone()
            })
            .clone()
    }

    pub(crate) fn logo(&self, url: &Url) -> Option<Logo> {
        let assets = self.remote.borrow();
        let image = assets.peek(url)?.as_ref()?;
        *image
            .logo
            .get_or_init(|| image.pixels.with_rgba(Logo::measure).flatten())
    }

    pub(crate) fn dimensions(&self, url: &Url) -> Option<(u32, u32)> {
        self.logo(url).map(|bounds| (bounds.width, bounds.height))
    }

    pub(crate) fn loaded(&self, url: Option<&Url>) -> bool {
        url.is_some_and(|url| self.remote.borrow().peek(url).is_some_and(Option::is_some))
    }
    pub(crate) fn missing(&self, url: Option<&Url>) -> bool {
        url.is_none_or(|url| {
            !crate::playback::web(url)
                || self.remote.borrow().peek(url).is_some_and(Option::is_none)
        })
    }

    pub(crate) fn picture(&self, url: Option<&Url>, fit: SurfaceFit) -> El {
        let Some(url) = url.filter(|u| crate::playback::web(u)) else {
            return el();
        };
        let mut image = el().key(format!("art-{:x}", &Sha256::digest(url.as_str())));
        if let Some(entry) = self.remote.borrow_mut().get(url) {
            if let Some(pixels) = entry {
                image = image.pixels_fit(&pixels.pixels, fit);
            }
        } else {
            let url = url.clone();
            image = image.on_visible(move |s: &mut State, visible, tx| {
                s.art.visibility(&url, visible);
                tx.live_only();
            });
        }
        image
    }

    fn visibility(&mut self, url: &Url, visible: bool) {
        if self.remote.borrow().contains(url) || self.pending.contains(url) {
            return;
        }
        if visible {
            self.waiting.push_back(url.clone());
            self.pump();
        } else if let Some(index) = self.waiting.iter().position(|u| u == url) {
            self.waiting.remove(index);
        }
    }

    // Prioritize newly exposed rows after fast scrolling. Limit the number of
    // decoded images awaiting consumption as well as the number of transfers.
    fn pump(&mut self) {
        while self.pending.len() < CONCURRENCY {
            let Some(url) = self.waiting.pop_back() else {
                break;
            };
            if self.remote.borrow().contains(&url) || !self.pending.insert(url.clone()) {
                continue;
            }
            let (cache, send, wake) = (self.cache.clone(), self.send.clone(), self.wake.clone());
            IO.spawn(async move {
                let image = fetch(&url, cache).await;
                if send.send((url, image)).is_ok() {
                    wake();
                }
            });
        }
    }

    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok((url, pixels)) = self.receive.try_recv() {
            self.pending.remove(&url);
            self.waiting.retain(|u| *u != url);
            let mut cache = self.remote.borrow_mut();
            let pixels = pixels.map(|pixels| Picture {
                pixels,
                logo: OnceCell::new(),
            });
            self.pixel_bytes += pixel_bytes(&pixels);
            if let Some((_, evicted)) = cache.push(url, pixels) {
                self.pixel_bytes -= pixel_bytes(&evicted);
            }
            while self.pixel_bytes > PIXEL_LIMIT {
                let Some((_, evicted)) = cache.pop_lru() else {
                    break;
                };
                self.pixel_bytes -= pixel_bytes(&evicted);
            }
            changed = true;
        }
        if changed {
            self.pump();
        }
        changed
    }

    pub(crate) fn retry(&mut self) {
        let mut remote = self.remote.borrow_mut();
        let failed = remote
            .iter()
            .filter(|(_, p)| p.is_none())
            .map(|(url, _)| url.clone())
            .collect::<Vec<_>>();
        for url in failed {
            remote.pop(&url);
        }
    }
}

fn pixel_bytes(image: &Option<Picture>) -> usize {
    image.as_ref().map_or(0, |p| {
        let (w, h) = p.pixels.size();
        w as usize * h as usize * 4
    })
}

async fn fetch(url: &Url, cache: Option<PathBuf>) -> Option<Pixels> {
    #[cfg(test)]
    if cache.is_none() {
        let bytes = crate::engine::visual::read(url).await?;
        return tokio::task::spawn_blocking(move || decode(&bytes))
            .await
            .ok()?;
    }
    let path = cache.map(|dir| dir.join(format!("{:x}", Sha256::digest(url.as_str()))));
    if let Some(ref path) = path
        && let Ok(bytes) = tokio::fs::read(path).await
        && let Ok(Some(image)) = tokio::task::spawn_blocking(move || decode(bytes)).await
    {
        return Some(image);
    }
    let response = GET
        .get(url.clone())
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let bytes = bounded(response, 12 * 1024 * 1024).await.ok()?;
    tokio::task::spawn_blocking(move || {
        let image = decode(&bytes)?;
        if let Some(path) = path
            && let Some(dir) = path.parent()
            && let Ok(mut file) = tempfile::NamedTempFile::new_in(dir)
            && std::io::Write::write_all(&mut file, &bytes).is_ok()
        {
            let _ = file.persist(path);
        }
        Some(image)
    })
    .await
    .ok()
    .flatten()
}

fn decode(bytes: impl AsRef<[u8]>) -> Option<Pixels> {
    let bytes = bytes.as_ref();
    if bytes.len() <= 512 * 1024
        && let Ok(text) = std::str::from_utf8(bytes)
        && text.trim_start().starts_with('<')
    {
        return svg(text);
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode().ok()?;
    let (max_w, max_h) = if image.width() > image.height() {
        (1920, 1080)
    } else {
        (540, 810)
    };
    if image.width() > max_w || image.height() > max_h {
        image = image.thumbnail(max_w, max_h);
    }
    Some(Pixels::from_rgba(
        image.width(),
        image.height(),
        image.into_rgba8().into_vec(),
    ))
}

/// Render the two soft corner lights at two pixels per rem. A transparent
/// border keeps the blur from repeating the last row at the window edges.
/// This also avoids a full-window blur pass on every keystroke.
#[derive(PartialEq)]
struct LoginBackdrop {
    width: u32,
    height: u32,
    bg: rune::Color,
}

impl LoginBackdrop {
    fn render(&self) -> Option<Pixels> {
        use resvg::{tiny_skia, usvg};
        const SIGMA: u32 = 12;
        const PAD: u32 = 3 * SIGMA;
        let (w, h) = (self.width + 4, self.height + 4);
        let mut layer = tiny_skia::Pixmap::new(w, h)?;
        let [r, g, b, a] = self.bg.premul_srgb(1.);
        layer.fill(tiny_skia::Color::from_rgba(r, g, b, a)?);
        for (file, fraction, lower) in [
            ("background_2.svg", 0.54, false),
            ("background_1.svg", 0.53, true),
        ] {
            let source = IMAGES.get_file(file)?.contents_utf8()?;
            let tree = usvg::Tree::from_str(source, &usvg::Options::default()).ok()?;
            let width = w as f32 * fraction;
            let scale = width / tree.size().width();
            let (x, y) = if lower {
                (0., h as f32 - tree.size().height() * scale)
            } else {
                (w as f32 - width, 0.)
            };
            let transform = tiny_skia::Transform::from_scale(scale, scale).post_translate(x, y);
            resvg::render(&tree, transform, &mut layer.as_mut());
        }
        let mut padded = image::RgbaImage::new(w + 2 * PAD, h + 2 * PAD);
        let source = image::RgbaImage::from_raw(w, h, layer.take())?;
        image::imageops::replace(&mut padded, &source, PAD.into(), PAD.into());
        let blurred = image::imageops::fast_blur(&padded, SIGMA as f32);
        let cropped =
            image::imageops::crop_imm(&blurred, PAD + 2, PAD + 2, self.width, self.height);
        let size = tiny_skia::IntSize::from_wh(self.width, self.height)?;
        let pixels = tiny_skia::Pixmap::from_vec(cropped.to_image().into_raw(), size)?;
        Some(Pixels::from_rgba(
            self.width,
            self.height,
            pixels.take_demultiplied(),
        ))
    }
}

// Remote logos may be vector images. Ignore nested images and external references.
fn svg(source: &str) -> Option<Pixels> {
    use resvg::{tiny_skia, usvg};
    if source.contains("<!DOCTYPE")
        || source.contains("<filter")
        || source.contains("<image")
        || source.matches('<').count() > 8192
    {
        return None;
    }
    let options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(|_, _, _| None),
            resolve_string: Box::new(|_, _| None),
        },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(source, &options).ok()?;
    let size = tree.size();
    let scale = 512. / size.width().max(size.height());
    if !scale.is_finite() || tree.root().children().is_empty() {
        return None;
    }
    let (w, h) = (
        (size.width() * scale).round() as u32,
        (size.height() * scale).round() as u32,
    );
    let mut pixels = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixels.as_mut(),
    );
    Some(Pixels::from_rgba(w, h, pixels.take_demultiplied()))
}

fn prune(dir: PathBuf) {
    if fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .is_err()
    {
        return;
    }
    let Ok(files) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = files
        .flatten()
        .filter_map(|file| {
            let name = file.file_name();
            if name.len() != 64 || !name.as_encoded_bytes().iter().all(u8::is_ascii_hexdigit) {
                return None;
            }
            let info = file.metadata().ok()?;
            Some((info.modified().ok()?, info.len(), file.path()))
        })
        .collect();
    entries.sort_unstable_by_key(|entry| std::cmp::Reverse(entry.0));
    let now = SystemTime::now();
    let mut total = 0;
    for (modified, len, path) in entries {
        total += len;
        if total > CACHE_LIMIT || now.duration_since(modified).unwrap_or_default() > TTL {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logo_bounds_ignore_transparent_padding_and_faint_edges() {
        let mut rgba = [0; 5 * 4 * 4];
        rgba[3] = 16;
        rgba[(5 + 1) * 4 + 3] = 17;
        rgba[(10 + 3) * 4 + 3] = 255;
        let logo = Logo::measure(5, 4, &rgba).unwrap();
        assert_eq!((logo.left, logo.top, logo.width, logo.height), (1, 1, 3, 2));
        assert!(Logo::measure(5, 4, &[0; 80]).is_none());
    }

    #[test]
    fn vector_logos_keep_aspect_and_never_resolve_nested_images() {
        let icon=decode(br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 2 1"><rect width="2" height="1" fill="red" opacity=".5"/></svg>"#).unwrap();
        assert_eq!(icon.size(), (512, 256));
        icon.with_rgba(|_, _, data| assert_eq!(&data[0..4], &[255, 0, 0, 128]))
            .unwrap();
        assert!(
            decode(br#"<svg xmlns="http://www.w3.org/2000/svg"><image href="other.svg"/></svg>"#)
                .is_none()
        );
    }

    #[test]
    fn rejects_non_image_responses_and_reads_bundled_png() {
        assert!(decode(b"<!doctype html>").is_none());
        let image = decode(include_bytes!("../assets/images/stremio_symbol.png")).unwrap();
        assert_eq!(image.with_rgba(|w, h, _| (w, h)), Some((256, 256)));
    }
}
